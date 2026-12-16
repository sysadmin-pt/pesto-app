//! AWS API calls made by the app itself, without the AWS CLI (docs/design/native-aws.md).
//! Requests are signed with SigV4 over CommonCrypto and sent with the system curl, which
//! reads the URL and headers from stdin: no credential ever reaches a command line.
use crate::backend::{now_secs, run_config_with_timeout, AwsEnv};
use serde_json::Value;
use std::sync::atomic::AtomicBool;
use zeroize::Zeroizing;

/// The system curl, never a user-installed one: it is part of macOS, like CommonCrypto.
const CURL: &str = "/usr/bin/curl";
/// Seconds one HTTPS request may take, including the connection.
const REQUEST_SECONDS: u64 = 30;
/// Clusters per ListClusters page (the API maximum).
const PAGE: &str = "100";
/// Pages followed before a region is reported as failed rather than looping forever.
const MAX_PAGES: usize = 100;

// CommonCrypto lives in libSystem, which every macOS binary links.
extern "C" {
    fn CCHmac(alg: u32, key: *const u8, key_len: usize, data: *const u8, len: usize, out: *mut u8);
    fn CC_SHA256(data: *const u8, len: u32, md: *mut u8) -> *mut u8;
}
const HMAC_SHA256: u32 = 2; // kCCHmacAlgSHA256

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    // CC_SHA256 takes a u32 length; nothing signed here comes near 4 GiB.
    let len = u32::try_from(data.len()).expect("input under 4 GiB");
    unsafe { CC_SHA256(data.as_ptr(), len, out.as_mut_ptr()) };
    out
}
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    unsafe {
        CCHmac(
            HMAC_SHA256,
            key.as_ptr(),
            key.len(),
            data.as_ptr(),
            data.len(),
            out.as_mut_ptr(),
        )
    };
    out
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
/// RFC 3986 encoding as SigV4 wants it: only unreserved characters stay as they are.
pub(crate) fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The host of an AWS service (`oidc`, `portal.sso`, `sts`, `eks`) in `region`'s partition.
pub(crate) fn host(service: &str, region: &str) -> String {
    let suffix = if region.starts_with("cn-") {
        "amazonaws.com.cn"
    } else {
        "amazonaws.com"
    };
    format!("{service}.{region}.{suffix}")
}
/// Base64url without padding (RFC 4648 §5), as PKCE and EKS tokens want it.
pub(crate) fn base64url(bytes: &[u8]) -> String {
    base64(bytes, true)
}
/// RFC 4648 base64: the URL alphabet without padding, or the standard one with it.
pub(crate) fn base64(bytes: &[u8], url: bool) -> String {
    let alphabet: &[u8; 64] = if url {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    } else {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    };
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(alphabet[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
        if !url {
            out.push_str(&"=="[..3 - chunk.len()]);
        }
    }
    out
}

/// Session credentials for signing. Wiped when dropped.
pub struct Credentials {
    access_key: Zeroizing<String>,
    secret: Zeroizing<String>,
    token: Option<Zeroizing<String>>,
}
impl Credentials {
    /// The credentials in a session picked for a command; `None` when it has none, which
    /// means the user's own AWS configuration, which only the AWS CLI can resolve today.
    pub fn from_env(aws: &AwsEnv) -> Option<Self> {
        Self::from_vars(|key| aws.var(key).map(str::to_owned))
    }
    /// Whether there is a session token (temporary credentials).
    pub(crate) fn has_token(&self) -> bool {
        self.token.is_some()
    }
    /// The credentials in `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and
    /// `AWS_SESSION_TOKEN` as `var` reads them.
    pub(crate) fn from_vars(var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let get = |key: &str| var(key).map(Zeroizing::new).filter(|v| !v.is_empty());
        Some(Self {
            access_key: get("AWS_ACCESS_KEY_ID")?,
            secret: get("AWS_SECRET_ACCESS_KEY")?,
            token: get("AWS_SESSION_TOKEN"),
        })
    }
}

/// `KEY=value` lines for [`crate::backend::set_aws_session`]: the credentials, their expiry
/// when known, and `region` as `AWS_REGION` and `AWS_DEFAULT_REGION`.
pub(crate) fn session_lines(
    credentials: &Credentials,
    expires: Option<u64>,
    region: Option<&str>,
) -> Zeroizing<String> {
    let mut lines = Zeroizing::new(format!(
        "AWS_ACCESS_KEY_ID={}\nAWS_SECRET_ACCESS_KEY={}\n",
        credentials.access_key.as_str(),
        credentials.secret.as_str()
    ));
    if let Some(token) = &credentials.token {
        lines.push_str(&format!("AWS_SESSION_TOKEN={}\n", token.as_str()));
    }
    if let Some(expires) = expires {
        lines.push_str(&format!("AWS_CREDENTIAL_EXPIRATION={}\n", iso_utc(expires)));
    }
    if let Some(region) = region {
        lines.push_str(&format!(
            "AWS_REGION={region}\nAWS_DEFAULT_REGION={region}\n"
        ));
    }
    lines
}

/// A GET request to one AWS endpoint.
struct Request<'a> {
    host: String,
    path: &'a str,
    query: Vec<(&'a str, String)>,
    region: &'a str,
    service: &'a str,
}
impl Request<'_> {
    fn query_string(&self) -> String {
        let mut pairs: Vec<String> = self
            .query
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
            .collect();
        pairs.sort();
        pairs.join("&")
    }
    fn url(&self) -> String {
        match self.query_string() {
            q if q.is_empty() => format!("https://{}{}", self.host, self.path),
            q => format!("https://{}{}?{q}", self.host, self.path),
        }
    }
    /// Headers to send, `Authorization` included, for a request made at `time` (Unix seconds).
    fn signed_headers(&self, credentials: &Credentials, time: u64) -> Vec<(&'static str, String)> {
        let (stamp, day) = amz_date(time);
        let mut headers = vec![("host", self.host.clone()), ("x-amz-date", stamp.clone())];
        if let Some(token) = &credentials.token {
            headers.push(("x-amz-security-token", token.as_str().to_owned()));
        }
        // Already sorted by name: host < x-amz-date < x-amz-security-token.
        let names: Vec<&str> = headers.iter().map(|(name, _)| *name).collect();
        let names = names.join(";");
        let canonical_headers: String = headers
            .iter()
            .map(|(name, value)| format!("{name}:{}\n", value.trim()))
            .collect();
        // Services other than S3 encode each path segment twice; ours need no encoding at all.
        let canonical = format!(
            "GET\n{}\n{}\n{canonical_headers}\n{names}\n{}",
            self.path,
            self.query_string(),
            hex(&sha256(b""))
        );
        let scope = format!("{day}/{}/{}/aws4_request", self.region, self.service);
        let signature = signature(credentials, &stamp, &scope, &canonical);
        headers.push((
            "authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
                credentials.access_key.as_str()
            ),
        ));
        headers
    }
}
/// The SigV4 signature of `canonical` (the canonical request) for `scope`
/// (`day/region/service/aws4_request`) at `stamp`.
fn signature(credentials: &Credentials, stamp: &str, scope: &str, canonical: &str) -> String {
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex(&sha256(canonical.as_bytes()))
    );
    let secret = Zeroizing::new(format!("AWS4{}", credentials.secret.as_str()));
    let key = scope
        .split('/')
        .fold(Zeroizing::new(secret.as_bytes().to_vec()), |key, part| {
            Zeroizing::new(hmac_sha256(&key, part.as_bytes()).to_vec())
        });
    hex(&hmac_sha256(&key, to_sign.as_bytes()))
}
/// `20150830T123600Z` and `20150830` for a Unix time.
fn amz_date(time: u64) -> (String, String) {
    let days = (time / 86400) as i64;
    let secs = time % 86400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let date = format!("{year:04}{month:02}{day:02}");
    let stamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    );
    (stamp, date)
}
/// `2015-08-30T12:36:00Z` for a Unix time.
pub(crate) fn iso_utc(time: u64) -> String {
    let (stamp, _) = amz_date(time);
    let d = |range: std::ops::Range<usize>| &stamp[range];
    format!(
        "{}-{}-{}T{}:{}:{}Z",
        d(0..4),
        d(4..6),
        d(6..8),
        d(9..11),
        d(11..13),
        d(13..15)
    )
}
/// A value for curl's config syntax, which only treats `\` and `"` specially in quotes.
/// Line breaks would start a new option, so they are refused.
fn quoted(value: &str) -> Result<String, String> {
    if value.contains(['\n', '\r']) {
        return Err("Refusing to send a request value that contains a line break".into());
    }
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}
/// curl's command line: no URL, header or credential, those come on stdin. `-q` must be
/// first so the user's ~/.curlrc is not read.
fn curl_args() -> Vec<String> {
    [
        "-q",
        "--config",
        "-",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--max-time",
    ]
    .iter()
    .map(|a| a.to_string())
    .chain([REQUEST_SECONDS.to_string()])
    .collect()
}
/// What curl reads from stdin for `request`. The status and error type come after the body.
fn curl_config(request: &Request, headers: &[(&str, String)]) -> Result<Zeroizing<String>, String> {
    let mut config = Zeroizing::new(format!("url = {}\n", quoted(&request.url())?));
    for (name, value) in headers {
        // curl sets Host itself from the URL.
        if *name != "host" {
            config.push_str(&format!(
                "header = {}\n",
                quoted(&format!("{name}: {value}"))?
            ));
        }
    }
    config.push_str("write-out = \"\\n%{http_code} %header{x-amzn-errortype}\"\n");
    Ok(config)
}
/// Splits curl's output into the body, the HTTP status and the `x-amzn-ErrorType` header.
fn split_response(output: &str) -> Result<(&str, u16, &str), String> {
    let (body, tail) = output.rsplit_once('\n').unwrap_or(("", output));
    let (code, error_type) = tail.split_once(' ').unwrap_or((tail, ""));
    let status = code
        .trim()
        .parse()
        .map_err(|_| format!("Unexpected answer from curl: {}", tail.trim()))?;
    Ok((body, status, error_type.trim()))
}
/// The text between every `<tag>` and its `</tag>`, unescaped.
fn xml_values(text: &str, tag: &str) -> Vec<String> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut values = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        rest = &rest[start + open.len()..];
        let Some(end) = rest.find(&close) else { break };
        values.push(
            rest[..end]
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&amp;", "&"),
        );
        rest = &rest[end + close.len()..];
    }
    values
}
/// The message for an AWS error answer: `Code: message`, from a JSON or XML body.
fn error_message(status: u16, body: &str, error_type: &str) -> String {
    let first = |tag: &str| xml_values(body, tag).into_iter().next();
    let json: Option<Value> = serde_json::from_str(body).ok();
    let from_json = |key: &str| {
        json.as_ref()
            .and_then(|v| v[key].as_str().map(str::to_owned))
    };
    // `x-amzn-ErrorType` looks like `AccessDeniedException:http://internal.amazon.com/...`.
    let code = Some(error_type.split(':').next().unwrap_or("").to_owned())
        .filter(|c| !c.is_empty())
        .or_else(|| first("Code"))
        .or_else(|| from_json("__type"))
        // OAuth's form, used by the SSO OIDC API: `{"error": "...", "error_description": "..."}`.
        .or_else(|| from_json("error"))
        .unwrap_or_else(|| format!("HTTP {status}"));
    let message = first("Message")
        .or_else(|| from_json("message"))
        .or_else(|| from_json("Message"))
        .or_else(|| from_json("error_description"))
        .unwrap_or_else(|| body.trim().chars().take(300).collect());
    if message.is_empty() {
        code
    } else {
        format!("{code}: {message}")
    }
}
/// Signs and sends `request`, returning the body of a successful answer.
fn call(
    request: &Request,
    credentials: &Credentials,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let headers = request.signed_headers(credentials, now_secs());
    send(&request.host, &curl_config(request, &headers)?, cancel)
}
/// Runs curl with `config` on stdin, returning the body of a successful answer from `host`.
fn send(host: &str, config: &str, cancel: &AtomicBool) -> Result<String, String> {
    let (status, body, error_type) = exchange(host, config, cancel)?;
    if (200..300).contains(&status) {
        Ok(body.as_str().to_owned())
    } else {
        Err(error_message(status, &body, &error_type))
    }
}
/// Runs curl with `config` on stdin: the HTTP status, the body (which may hold tokens) and
/// the `x-amzn-ErrorType` header, whatever the status.
fn exchange(
    host: &str,
    config: &str,
    cancel: &AtomicBool,
) -> Result<(u16, Zeroizing<String>, String), String> {
    let output = Zeroizing::new(
        run_config_with_timeout(
            CURL,
            &curl_args(),
            Some(config.to_owned()),
            cancel,
            Some(REQUEST_SECONDS + 5),
            &AwsEnv::default(),
        )
        .map_err(|e| match e.as_str() {
            "cancelled" => e,
            _ => format!("Cannot reach {host}: {}", e.trim()),
        })?,
    );
    let (body, status, error_type) = split_response(&output)?;
    Ok((
        status,
        Zeroizing::new(body.to_owned()),
        error_type.to_owned(),
    ))
}
/// An unsigned JSON answer: `Ok` for a 2xx status, else the status with the parsed body
/// (`Value::Null` when it is not JSON) and the message to show.
pub(crate) type JsonAnswer = Result<Value, (u16, Value, String)>;
/// curl's stdin for an unsigned request to `https://{host}{path}`, with a JSON `body`
/// when given (then it is a POST). Values such as bearer tokens stay out of argv.
fn json_config(
    host: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Result<Zeroizing<String>, String> {
    let mut config = Zeroizing::new(format!(
        "url = {}\n",
        quoted(&format!("https://{host}{path}"))?
    ));
    let mut headers = headers.to_vec();
    if let Some(body) = body {
        headers.push(("content-type", "application/json"));
        // `data-raw`, unlike `data`, never reads a file named after an `@`.
        config.push_str(&format!(
            "data-raw = {}\n",
            Zeroizing::new(quoted(body)?).as_str()
        ));
    }
    for (name, value) in headers {
        config.push_str(&format!(
            "header = {}\n",
            Zeroizing::new(quoted(&format!("{name}: {value}"))?).as_str()
        ));
    }
    config.push_str("write-out = \"\\n%{http_code} %header{x-amzn-errortype}\"\n");
    Ok(config)
}
/// Sends an unsigned request (the SSO OIDC and portal APIs take no SigV4).
pub(crate) fn json_request(
    host: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    cancel: &AtomicBool,
) -> Result<JsonAnswer, String> {
    let config = json_config(host, path, headers, body)?;
    let (status, text, error_type) = exchange(host, &config, cancel)?;
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if (200..300).contains(&status) {
        Ok(Ok(value))
    } else {
        Ok(Err((
            status,
            value,
            error_message(status, &text, &error_type),
        )))
    }
}

/// Sign-in host and console host for the AWS partition `region` belongs to.
fn console_hosts(region: &str) -> (&'static str, String) {
    if region.starts_with("cn-") {
        ("signin.amazonaws.cn", "console.amazonaws.cn".into())
    } else if region.starts_with("us-gov-") {
        (
            "signin.amazonaws-us-gov.com",
            "console.amazonaws-us-gov.com".into(),
        )
    } else {
        (
            "signin.aws.amazon.com",
            format!("{region}.console.aws.amazon.com"),
        )
    }
}
/// The console page of one EKS cluster.
pub fn console_destination(region: &str, cluster: &str) -> String {
    let (_, console) = console_hosts(region);
    format!(
        "https://{console}/eks/home?region={}#/clusters/{}",
        encode(region),
        encode(cluster)
    )
}
/// curl's stdin for the federation `getSigninToken` call, which carries the session itself.
fn signin_token_config(
    signin: &str,
    credentials: &Credentials,
) -> Result<Zeroizing<String>, String> {
    let token = credentials.token.as_ref().ok_or(
        "The AWS console needs temporary credentials, and this session has long-term access keys.",
    )?;
    let session = Zeroizing::new(
        serde_json::json!({
            "sessionId": credentials.access_key.as_str(),
            "sessionKey": credentials.secret.as_str(),
            "sessionToken": token.as_str(),
        })
        .to_string(),
    );
    let url = Zeroizing::new(format!(
        "https://{signin}/federation?Action=getSigninToken&Session={}",
        Zeroizing::new(encode(&session)).as_str()
    ));
    Ok(Zeroizing::new(format!(
        "url = {}\nwrite-out = \"\\n%{{http_code}} \"\n",
        Zeroizing::new(quoted(&url)?).as_str()
    )))
}
/// The federation link that signs in to the console and opens `destination`. The sign-in
/// token in it is valid for 15 minutes.
fn login_url(signin: &str, destination: &str, signin_token: &str) -> Zeroizing<String> {
    Zeroizing::new(format!(
        "https://{signin}/federation?Action=login&Issuer=Pesto&Destination={}&SigninToken={}",
        encode(destination),
        encode(signin_token)
    ))
}
/// A one-time console sign-in link for the session, opening `destination` in `region`'s
/// partition. No `SessionDuration` is sent: AWS refuses it for role-chained sessions and
/// for federation tokens. Long-term access keys, which the federation endpoint refuses,
/// are first exchanged for a federation token named after `profile`.
pub fn console_login_url(
    credentials: &Credentials,
    profile: &str,
    region: &str,
    destination: &str,
    cancel: &AtomicBool,
) -> Result<Zeroizing<String>, String> {
    let (signin, _) = console_hosts(region);
    let federated;
    let credentials = if credentials.has_token() {
        credentials
    } else {
        federated = federation_token(credentials, profile, region, cancel)?;
        &federated
    };
    let body = Zeroizing::new(send(
        signin,
        &signin_token_config(signin, credentials)?,
        cancel,
    )?);
    let answer: Value = serde_json::from_str(&body)
        .map_err(|_| "AWS sign-in did not return a console sign-in token".to_owned())?;
    let token = answer["SigninToken"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or("AWS sign-in did not return a console sign-in token")?;
    Ok(login_url(signin, destination, token))
}

/// The inline session policy sent with GetFederationToken. Without one the federated
/// session has no permissions; with it, the session has exactly the IAM user's own
/// permissions, since a session policy can only narrow them.
const FEDERATION_POLICY: &str =
    r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"*","Resource":"*"}]}"#;
/// The federated user's name (2 to 32 of `[\w+=,.@-]`), shown in CloudTrail: `pesto-`
/// and the profile, with other characters replaced.
fn federation_name(profile: &str) -> String {
    let clean: String = profile
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '+' | '=' | ',' | '.' | '@' | '-' => c,
            _ => '-',
        })
        .collect();
    format!("pesto-{clean}").chars().take(32).collect()
}
fn federation_request<'a>(profile: &str, region: &'a str) -> Request<'a> {
    Request {
        host: host("sts", region),
        path: "/",
        query: vec![
            ("Action", "GetFederationToken".into()),
            ("Version", "2011-06-15".into()),
            ("Name", federation_name(profile)),
            ("Policy", FEDERATION_POLICY.into()),
        ],
        region,
        service: "sts",
    }
}
/// Temporary credentials for an IAM user's long-term access keys (STS GetFederationToken),
/// which the console federation endpoint accepts.
fn federation_token(
    credentials: &Credentials,
    profile: &str,
    region: &str,
    cancel: &AtomicBool,
) -> Result<Credentials, String> {
    let region = region_name(region)?;
    let body = call(&federation_request(profile, region), credentials, cancel).map_err(|e| {
        format!(
            "Cannot open the AWS console with this profile's access keys: {e}. \
             The IAM user needs permission for sts:GetFederationToken."
        )
    })?;
    assumed(&Zeroizing::new(body)).map(|(credentials, _)| credentials)
}

/// Regions enabled for the account (EC2 DescribeRegions), asked of us-east-1 as the AWS
/// CLI call did.
pub fn describe_regions(
    credentials: &Credentials,
    cancel: &AtomicBool,
) -> Result<Vec<String>, String> {
    let request = Request {
        host: "ec2.us-east-1.amazonaws.com".into(),
        path: "/",
        query: vec![
            ("Action", "DescribeRegions".into()),
            ("Version", "2016-11-15".into()),
        ],
        region: "us-east-1",
        service: "ec2",
    };
    let body = call(&request, credentials, cancel)?;
    let regions = xml_values(&body, "regionName");
    if regions.is_empty() {
        return Err("AWS returned no regions".into());
    }
    Ok(regions)
}
/// Who the credentials belong to (STS GetCallerIdentity).
pub struct Identity {
    pub account: String,
    pub arn: String,
    pub user_id: String,
}
pub fn caller_identity(credentials: &Credentials, cancel: &AtomicBool) -> Result<Identity, String> {
    let request = Request {
        host: "sts.amazonaws.com".into(),
        path: "/",
        query: vec![
            ("Action", "GetCallerIdentity".into()),
            ("Version", "2011-06-15".into()),
        ],
        region: "us-east-1",
        service: "sts",
    };
    let body = call(&request, credentials, cancel)?;
    let field = |tag| {
        xml_values(&body, tag)
            .into_iter()
            .next()
            .unwrap_or_default()
    };
    let identity = Identity {
        account: field("Account"),
        arn: field("Arn"),
        user_id: field("UserId"),
    };
    if identity.arn.is_empty() {
        return Err("AWS did not return an identity".into());
    }
    Ok(identity)
}
/// One `sts:AssumeRole` call, from a profile with `role_arn`.
pub struct AssumeRole<'a> {
    pub arn: &'a str,
    pub session_name: &'a str,
    pub external_id: Option<&'a str>,
    pub duration: Option<&'a str>,
    /// `mfa_serial` and the code the user typed.
    pub mfa: Option<(&'a str, &'a str)>,
    /// The regional STS endpoint to use; the global one without it.
    pub region: Option<&'a str>,
}
fn assume_role_request<'a>(role: &AssumeRole<'a>) -> Request<'a> {
    let (host, region) = match role.region {
        Some(region) => (host("sts", region), region),
        None => ("sts.amazonaws.com".to_owned(), "us-east-1"),
    };
    let mut query = vec![
        ("Action", "AssumeRole".to_owned()),
        ("Version", "2011-06-15".to_owned()),
        ("RoleArn", role.arn.to_owned()),
        ("RoleSessionName", role.session_name.to_owned()),
    ];
    let optional = [
        ("ExternalId", role.external_id),
        ("DurationSeconds", role.duration),
        ("SerialNumber", role.mfa.map(|(serial, _)| serial)),
        ("TokenCode", role.mfa.map(|(_, code)| code)),
    ];
    query.extend(
        optional
            .into_iter()
            .filter_map(|(k, v)| Some((k, v?.to_owned()))),
    );
    Request {
        host,
        path: "/",
        query,
        region,
        service: "sts",
    }
}
/// The role's credentials and their expiry, signed for with `credentials`.
pub fn assume_role(
    credentials: &Credentials,
    role: &AssumeRole,
    cancel: &AtomicBool,
) -> Result<(Credentials, u64), String> {
    if let Some(region) = role.region {
        region_name(region)?;
    }
    let body = Zeroizing::new(call(&assume_role_request(role), credentials, cancel)?);
    assumed(&body).map_err(|e| format!("{e} (role {})", role.arn))
}
fn assumed(body: &str) -> Result<(Credentials, u64), String> {
    let field = |tag| {
        xml_values(body, tag)
            .into_iter()
            .next()
            .map(Zeroizing::new)
            .filter(|v| !v.is_empty())
            .ok_or("AWS STS returned incomplete credentials")
    };
    let expires = crate::backend::parse_utc(&field("Expiration")?)
        .ok_or("AWS STS returned an unreadable expiry")?;
    Ok((
        Credentials {
            access_key: field("AccessKeyId")?,
            secret: field("SecretAccessKey")?,
            token: Some(field("SessionToken")?),
        },
        expires,
    ))
}
/// Every EKS cluster name in `region`, following `nextToken` across pages.
pub fn list_clusters(
    credentials: &Credentials,
    region: &str,
    cancel: &AtomicBool,
) -> Result<Vec<String>, String> {
    let region = region_name(region)?;
    list_pages(region, |token| {
        let mut query = vec![("maxResults", PAGE.to_owned())];
        if let Some(token) = token {
            query.push(("nextToken", token.to_owned()));
        }
        let request = Request {
            host: format!("eks.{region}.amazonaws.com"),
            path: "/clusters",
            query,
            region,
            service: "eks",
        };
        call(&request, credentials, cancel)
    })
}
/// Collects `clusters` from ListClusters pages fetched by `page` (given the previous
/// page's `nextToken`) until a page has no token.
fn list_pages(
    region: &str,
    mut page: impl FnMut(Option<&str>) -> Result<String, String>,
) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let body = page(token.as_deref())?;
        let v: Value = serde_json::from_str(&body)
            .map_err(|e| format!("Invalid cluster list from {region}: {e}"))?;
        names.extend(
            v["clusters"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        token = v["nextToken"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        if token.is_none() {
            return Ok(names);
        }
    }
    Err(format!("{region}: more than {MAX_PAGES} pages of clusters"))
}

/// Seconds an EKS token is valid for, as `aws eks get-token` presigns it.
const TOKEN_SECONDS: u64 = 60;
/// How long kubectl may reuse a token before asking again: 14 minutes, as the AWS CLI says.
const TOKEN_REUSE_SECONDS: u64 = 14 * 60;
/// Refuses a region or cluster name that could change the host or path a request goes to.
/// EKS cluster names are letters, digits, `-` and `_`; regions are lowercase and `-`.
fn checked<'a>(
    what: &str,
    value: &'a str,
    allowed: impl Fn(char) -> bool,
) -> Result<&'a str, String> {
    if value.is_empty() || !value.chars().all(allowed) {
        return Err(format!("Invalid {what}: {value:?}"));
    }
    Ok(value)
}
pub(crate) fn region_name(region: &str) -> Result<&str, String> {
    checked("AWS region", region, |c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
    })
}
fn cluster_name(name: &str) -> Result<&str, String> {
    checked("EKS cluster name", name, |c| {
        c.is_ascii_alphanumeric() || c == '-' || c == '_'
    })
}
/// The bearer token EKS accepts for `cluster`: a presigned STS GetCallerIdentity URL whose
/// signature also covers the header `x-k8s-aws-id: <cluster>`, made at `time` the way
/// `aws eks get-token` makes it. Nothing is sent; the API server makes the call.
fn eks_token(
    credentials: &Credentials,
    cluster: &str,
    region: &str,
    time: u64,
) -> Zeroizing<String> {
    let host = host("sts", region);
    let (stamp, day) = amz_date(time);
    let scope = format!("{day}/{region}/sts/aws4_request");
    let mut query = vec![
        ("Action", "GetCallerIdentity".to_owned()),
        ("Version", "2011-06-15".to_owned()),
        ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned()),
        (
            "X-Amz-Credential",
            format!("{}/{scope}", credentials.access_key.as_str()),
        ),
        ("X-Amz-Date", stamp.clone()),
        ("X-Amz-Expires", TOKEN_SECONDS.to_string()),
        ("X-Amz-SignedHeaders", "host;x-k8s-aws-id".to_owned()),
    ];
    if let Some(token) = &credentials.token {
        query.push(("X-Amz-Security-Token", token.as_str().to_owned()));
    }
    let pairs: Vec<String> = query
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect();
    let mut sorted = pairs.clone();
    sorted.sort();
    let canonical = format!(
        "GET\n/\n{}\nhost:{host}\nx-k8s-aws-id:{cluster}\n\nhost;x-k8s-aws-id\n{}",
        sorted.join("&"),
        hex(&sha256(b""))
    );
    let signature = signature(credentials, &stamp, &scope, &canonical);
    // The parameters keep the AWS CLI's order, so the token is the one it would print.
    let url = Zeroizing::new(format!(
        "https://{host}/?{}&X-Amz-Signature={signature}",
        pairs.join("&")
    ));
    Zeroizing::new(format!("k8s-aws-v1.{}", base64url(url.as_bytes())))
}
/// What `pesto eks get-token --cluster-name NAME --region REGION` prints: the
/// `ExecCredential` kubectl reads, built from the session in `var` (Pesto hands kubectl the
/// `AWS_*` variables of the profile the context was imported with). It never opens the
/// network or a window.
pub fn exec_credential(
    args: &[String],
    var: impl Fn(&str) -> Option<String>,
    time: u64,
) -> Result<Zeroizing<String>, String> {
    let usage = "Usage: pesto eks get-token --cluster-name NAME --region REGION";
    let flag = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    };
    if args.first().map(String::as_str) != Some("get-token") {
        return Err(usage.into());
    }
    let cluster = cluster_name(flag("--cluster-name").ok_or(usage)?)?;
    let region = region_name(flag("--region").ok_or(usage)?)?;
    let credentials = Credentials::from_vars(var).ok_or(
        "No AWS session. Open Pesto and sign in, or re-import this cluster with the AWS CLI.",
    )?;
    let token = eks_token(&credentials, cluster, region, time);
    Ok(Zeroizing::new(
        serde_json::json!({
            "kind": "ExecCredential",
            "apiVersion": "client.authentication.k8s.io/v1beta1",
            "spec": {},
            "status": {
                "expirationTimestamp": iso_utc(time + TOKEN_REUSE_SECONDS),
                "token": token.as_str(),
            },
        })
        .to_string(),
    ))
}
/// What kubeconfig needs to reach an EKS cluster (DescribeCluster).
#[derive(Debug)]
pub struct ClusterAccess {
    pub endpoint: String,
    /// Base64 PEM of the cluster's certificate authority, as kubeconfig stores it.
    pub ca_data: String,
}
pub fn describe_cluster(
    credentials: &Credentials,
    region: &str,
    name: &str,
    cancel: &AtomicBool,
) -> Result<ClusterAccess, String> {
    let region = region_name(region)?;
    let path = format!("/clusters/{}", cluster_name(name)?);
    let request = Request {
        host: host("eks", region),
        path: &path,
        query: Vec::new(),
        region,
        service: "eks",
    };
    cluster_access(&call(&request, credentials, cancel)?, name)
}
/// The endpoint and CA data in a DescribeCluster answer for `name`.
fn cluster_access(body: &str, name: &str) -> Result<ClusterAccess, String> {
    let v: Value = serde_json::from_str(body)
        .map_err(|e| format!("Invalid answer for cluster {name}: {e}"))?;
    let cluster = &v["cluster"];
    let field = |value: &Value| value.as_str().unwrap_or("").trim().to_owned();
    let access = ClusterAccess {
        endpoint: field(&cluster["endpoint"]),
        ca_data: field(&cluster["certificateAuthority"]["data"]),
    };
    if access.endpoint.is_empty() || access.ca_data.is_empty() {
        let status = field(&cluster["status"]);
        return Err(match status.as_str() {
            "" | "ACTIVE" => format!("AWS did not return an endpoint for cluster {name}."),
            status => format!("Cluster {name} is {status} and has no endpoint yet."),
        });
    }
    Ok(access)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn example() -> Credentials {
        Credentials {
            access_key: Zeroizing::new("AKIDEXAMPLE".into()),
            secret: Zeroizing::new("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into()),
            token: None,
        }
    }
    fn authorization(headers: &[(&str, String)]) -> String {
        headers
            .iter()
            .find(|(n, _)| *n == "authorization")
            .map(|(_, v)| v.clone())
            .unwrap()
    }
    /// 2015-08-30T12:36:00Z, the time of the AWS SigV4 test suite.
    const SUITE_TIME: u64 = 1_440_938_160;

    #[test]
    fn hashes_match_the_published_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // RFC 4231 test cases 1-3.
        assert_eq!(
            hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(&hmac_sha256(&[0xaa; 20], &[0xdd; 50])),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
    }
    #[test]
    fn the_signing_key_matches_the_aws_documentation() {
        let key = ["20120215", "us-east-1", "iam", "aws4_request"]
            .iter()
            .fold(
                b"AWS4wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_vec(),
                |k, p| hmac_sha256(&k, p.as_bytes()).to_vec(),
            );
        assert_eq!(
            hex(&key),
            "f4780e2d9f65fa895f9c67b32ce1baf0b0d8a43505a000a1a9e090d414db404d"
        );
    }
    #[test]
    fn eks_tokens_match_the_aws_cli() {
        // `aws eks get-token --cluster-name prod --region eu-west-1` (aws-cli 2.42.1) with the
        // AWS example key and session token `tok/en+with=chars`, at 2026-11-24T09:31:13Z.
        let vars = |key: &str| {
            match key {
                "AWS_ACCESS_KEY_ID" => Some("AKIDEXAMPLE"),
                "AWS_SECRET_ACCESS_KEY" => Some("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"),
                "AWS_SESSION_TOKEN" => Some("tok/en+with=chars"),
                _ => None,
            }
            .map(str::to_owned)
        };
        let args: Vec<String> = [
            "get-token",
            "--cluster-name",
            "prod",
            "--region",
            "eu-west-1",
        ]
        .map(String::from)
        .to_vec();
        let out = exec_credential(&args, vars, 1_795_512_673).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["kind"], "ExecCredential");
        assert_eq!(v["apiVersion"], "client.authentication.k8s.io/v1beta1");
        assert_eq!(v["status"]["expirationTimestamp"], "2026-11-24T09:45:13Z");
        assert_eq!(
            v["status"]["token"],
            "k8s-aws-v1.aHR0cHM6Ly9zdHMuZXUtd2VzdC0xLmFtYXpvbmF3cy5jb20vP0FjdGlvbj1HZXRDYWxsZXJJZGVudGl0eSZWZXJzaW9uPTIwMTEtMDYtMTUmWC1BbXotQWxnb3JpdGhtPUFXUzQtSE1BQy1TSEEyNTYmWC1BbXotQ3JlZGVudGlhbD1BS0lERVhBTVBMRSUyRjIwMjYxMTI0JTJGZXUtd2VzdC0xJTJGc3RzJTJGYXdzNF9yZXF1ZXN0JlgtQW16LURhdGU9MjAyNjExMjRUMDkzMTEzWiZYLUFtei1FeHBpcmVzPTYwJlgtQW16LVNpZ25lZEhlYWRlcnM9aG9zdCUzQngtazhzLWF3cy1pZCZYLUFtei1TZWN1cml0eS1Ub2tlbj10b2slMkZlbiUyQndpdGglM0RjaGFycyZYLUFtei1TaWduYXR1cmU9NDYwZTE2MTA0NWI4YjU4YTNjY2VmMmU4Yjg4MjE2ODI4YjA5ODc2ZGFjMzU5MTFhMzRiOGMzODVlMzVmNTlkNQ"
        );
    }
    #[test]
    fn get_token_refuses_missing_sessions_and_odd_names() {
        let none = |_: &str| None;
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let ok = args(&[
            "get-token",
            "--cluster-name",
            "prod",
            "--region",
            "eu-west-1",
        ]);
        assert!(exec_credential(&ok, none, 0)
            .unwrap_err()
            .starts_with("No AWS session."));
        for bad in [
            args(&["get-token", "--region", "eu-west-1"]),
            args(&["token", "--cluster-name", "prod", "--region", "eu-west-1"]),
            args(&[
                "get-token",
                "--cluster-name",
                "a/b",
                "--region",
                "eu-west-1",
            ]),
            args(&[
                "get-token",
                "--cluster-name",
                "prod",
                "--region",
                "evil.com/",
            ]),
        ] {
            assert!(
                exec_credential(&bad, |_| Some("x".into()), 0).is_err(),
                "{bad:?}"
            );
        }
    }
    #[test]
    fn describe_cluster_answers_give_endpoint_and_ca() {
        let body = r#"{"cluster":{"name":"prod","status":"ACTIVE","endpoint":"https://ABC.gr7.eu-west-1.eks.amazonaws.com","certificateAuthority":{"data":"LS0tLS1CRUdJTg=="}}}"#;
        let access = cluster_access(body, "prod").unwrap();
        assert_eq!(
            access.endpoint,
            "https://ABC.gr7.eu-west-1.eks.amazonaws.com"
        );
        assert_eq!(access.ca_data, "LS0tLS1CRUdJTg==");
        let creating =
            r#"{"cluster":{"name":"new","status":"CREATING","certificateAuthority":{}}}"#;
        assert_eq!(
            cluster_access(creating, "new").unwrap_err(),
            "Cluster new is CREATING and has no endpoint yet."
        );
        assert_eq!(host("eks", "cn-north-1"), "eks.cn-north-1.amazonaws.com.cn");
    }
    #[test]
    fn dates_are_formatted_for_aws() {
        assert_eq!(
            amz_date(SUITE_TIME),
            ("20150830T123600Z".into(), "20150830".into())
        );
        assert_eq!(amz_date(951_782_400).1, "20000229");
        assert_eq!(amz_date(1_767_225_599).0, "20251231T235959Z");
    }
    #[test]
    fn requests_are_signed_like_the_aws_test_suite() {
        // get-vanilla and get-vanilla-query-order-key-case.
        let mut request = Request {
            host: "example.amazonaws.com".into(),
            path: "/",
            query: vec![],
            region: "us-east-1",
            service: "service",
        };
        assert!(authorization(&request.signed_headers(&example(), SUITE_TIME)).ends_with(
            "Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        ));
        request.query = vec![("Param2", "value2".into()), ("Param1", "value1".into())];
        assert!(
            authorization(&request.signed_headers(&example(), SUITE_TIME)).ends_with(
                "Signature=b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
            )
        );
    }
    #[test]
    fn session_tokens_and_encoded_page_tokens_sign_like_the_aws_sdk() {
        // Expected value produced by the aws-sigv4 1.6.6 crate for the same request.
        let mut credentials = example();
        credentials.token = Some(Zeroizing::new(
            "IQoJb3JpZ2luX2VjEXAMPLE/token+with=chars".into(),
        ));
        let request = Request {
            host: "eks.eu-west-1.amazonaws.com".into(),
            path: "/clusters",
            query: vec![
                ("maxResults", "100".into()),
                ("nextToken", "abc+def/==".into()),
            ],
            region: "eu-west-1",
            service: "eks",
        };
        let headers = request.signed_headers(&credentials, 1_767_225_600);
        assert!(authorization(&headers).ends_with(
            "SignedHeaders=host;x-amz-date;x-amz-security-token, Signature=097f2c90b1db0a73f46ed063b2507c500c55a2a3442ddf3a65d26edf4a9e2a7b"
        ));
        assert_eq!(
            request.url(),
            "https://eks.eu-west-1.amazonaws.com/clusters?maxResults=100&nextToken=abc%2Bdef%2F%3D%3D"
        );
    }
    #[test]
    fn credentials_go_to_curl_on_stdin_and_never_on_its_command_line() {
        let mut credentials = example();
        credentials.token = Some(Zeroizing::new("SESSIONTOKEN".into()));
        let request = Request {
            host: "sts.amazonaws.com".into(),
            path: "/",
            query: vec![("Action", "GetCallerIdentity".into())],
            region: "us-east-1",
            service: "sts",
        };
        let headers = request.signed_headers(&credentials, SUITE_TIME);
        let args = curl_args().join(" ");
        for secret in ["AKIDEXAMPLE", "wJalrXUtnFEMI", "SESSIONTOKEN", "Signature"] {
            assert!(!args.contains(secret), "{secret} on argv");
        }
        assert_eq!(curl_args()[0], "-q", "~/.curlrc must be ignored");
        let config = curl_config(&request, &headers).unwrap();
        assert!(config.contains("header = \"x-amz-security-token: SESSIONTOKEN\""));
        assert!(config.contains("Credential=AKIDEXAMPLE/"));
        assert!(
            !config.contains("wJalrXUtnFEMI"),
            "the secret itself is never sent"
        );
        assert!(
            config.starts_with("url = \"https://sts.amazonaws.com/?Action=GetCallerIdentity\"\n")
        );
    }
    #[test]
    fn query_encoding_and_session_tokens_sign_like_the_aws_test_suite() {
        let unreserved = "-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        type Vector<'a> = (&'a str, Vec<(&'a str, String)>, bool, &'a str);
        let vectors: [Vector; 5] = [
            (
                "get-vanilla-query-unreserved",
                vec![(unreserved, unreserved.into())],
                false,
                "9c3e54bfcdf0b19771a7f523ee5669cdf59bc7cc0884027167c21bb143a40197",
            ),
            (
                "get-vanilla-utf8-query",
                vec![("ሴ", "bar".into())],
                false,
                "2cdec8eed098649ff3a119c94853b13c643bcf08f8b0a1d91e12c9027818dd04",
            ),
            (
                "get-vanilla-empty-query-key",
                vec![("Param1", "value1".into())],
                false,
                "a67d582fa61cc504c4bae71f336f98b97f1ea3c7a6bfe1b6e45aec72011b9aeb",
            ),
            (
                "get-vanilla-query-order-value",
                vec![("Param1", "value2".into()), ("Param1", "value1".into())],
                false,
                "5772eed61e12b33fae39ee5e7012498b51d56abc0abb7c60486157bd471c4694",
            ),
            (
                "get-vanilla-with-session-token",
                vec![],
                true,
                "07ec1639c89043aa0e3e2de82b96708f198cceab042d4a97044c66dd9f74e7f8",
            ),
        ];
        for (name, query, with_token, signature) in vectors {
            let mut credentials = example();
            if with_token {
                credentials.token = Some(Zeroizing::new(
                    "6e86291e8372ff2a2260956d9b8aae1d763fbf315fa00fa31553b73ebf194267".into(),
                ));
            }
            let request = Request {
                host: "example.amazonaws.com".into(),
                path: "/",
                query,
                region: "us-east-1",
                service: "service",
            };
            let header = authorization(&request.signed_headers(&credentials, SUITE_TIME));
            assert!(
                header.ends_with(&format!("Signature={signature}")),
                "{name}: {header}"
            );
        }
    }
    #[test]
    fn sso_bodies_and_bearer_tokens_go_to_curl_on_stdin() {
        let body = r#"{"clientSecret":"s3cret","code":"@/etc/passwd \"q\""}"#;
        let config = json_config(
            "oidc.eu-west-1.amazonaws.com",
            "/token",
            &[("x-amz-sso_bearer_token", "bearer")],
            Some(body),
        )
        .unwrap();
        assert_eq!(
            config.as_str(),
            concat!(
                "url = \"https://oidc.eu-west-1.amazonaws.com/token\"\n",
                "data-raw = \"{\\\"clientSecret\\\":\\\"s3cret\\\",\\\"code\\\":\\\"@/etc/passwd \\\\\\\"q\\\\\\\"\\\"}\"\n",
                "header = \"x-amz-sso_bearer_token: bearer\"\n",
                "header = \"content-type: application/json\"\n",
                "write-out = \"\\n%{http_code} %header{x-amzn-errortype}\"\n",
            )
        );
        let argv = curl_args().join(" ");
        assert!(!argv.contains("s3cret") && !argv.contains("bearer"));
        // A GET has no body and no content type.
        let get = json_config("portal.sso.eu-west-1.amazonaws.com", "/x?a=1", &[], None).unwrap();
        assert!(!get.contains("data-raw") && !get.contains("content-type"));
        assert!(json_config("h", "/", &[("a", "b\nc")], None).is_err());
    }
    #[test]
    fn the_console_session_goes_to_curl_on_stdin_and_the_link_opens_the_cluster() {
        let mut credentials = example();
        assert!(signin_token_config("signin.aws.amazon.com", &credentials).is_err());
        credentials.token = Some(Zeroizing::new("SESSION+TOKEN".into()));
        let config = signin_token_config("signin.aws.amazon.com", &credentials).unwrap();
        assert!(config.starts_with(
            "url = \"https://signin.aws.amazon.com/federation?Action=getSigninToken&Session=%7B%22sessionId%22%3A%22AKIDEXAMPLE%22%2C"
        ));
        assert!(config.contains("SESSION%2BTOKEN"));
        assert_eq!(config.lines().count(), 2, "{}", config.as_str());

        let destination = console_destination("eu-west-1", "prod");
        assert_eq!(
            destination,
            "https://eu-west-1.console.aws.amazon.com/eks/home?region=eu-west-1#/clusters/prod"
        );
        assert_eq!(
            login_url("signin.aws.amazon.com", &destination, "t/k+n").as_str(),
            "https://signin.aws.amazon.com/federation?Action=login&Issuer=Pesto&Destination=https%3A%2F%2Feu-west-1.console.aws.amazon.com%2Feks%2Fhome%3Fregion%3Deu-west-1%23%2Fclusters%2Fprod&SigninToken=t%2Fk%2Bn"
        );
        assert!(console_destination("cn-north-1", "x").starts_with("https://console.amazonaws.cn/"));
        assert_eq!(
            console_hosts("us-gov-west-1").0,
            "signin.amazonaws-us-gov.com"
        );
    }
    #[test]
    fn long_term_keys_ask_sts_for_a_federation_token_first() {
        assert_eq!(federation_name("dev"), "pesto-dev");
        assert_eq!(federation_name("team/admin role"), "pesto-team-admin-role");
        let long = federation_name(&"x".repeat(60));
        assert_eq!(long.len(), 32);
        assert!(long.starts_with("pesto-"));

        let request = federation_request("dev", "eu-west-1");
        assert_eq!(request.host, "sts.eu-west-1.amazonaws.com");
        assert_eq!((request.region, request.service), ("eu-west-1", "sts"));
        let url = request.url();
        assert!(url.contains("Action=GetFederationToken"), "{url}");
        assert!(url.contains("Name=pesto-dev"), "{url}");
        // Without a session policy the federated session could do nothing at all.
        let policy: Value = serde_json::from_str(FEDERATION_POLICY).unwrap();
        assert_eq!(policy["Statement"][0]["Effect"], "Allow");
        assert!(url.contains(&format!("Policy={}", encode(FEDERATION_POLICY))));
        assert!(!url.contains("DurationSeconds"));
        assert_eq!(
            federation_request("dev", "cn-north-1").host,
            "sts.cn-north-1.amazonaws.com.cn"
        );

        // The answer has the same Credentials shape as AssumeRole's.
        let (credentials, _) = assumed(
            "<GetFederationTokenResponse><GetFederationTokenResult><Credentials>\
             <SessionToken>FED+TOKEN</SessionToken><SecretAccessKey>s</SecretAccessKey>\
             <Expiration>2026-12-16T23:00:00Z</Expiration><AccessKeyId>ASIAFED</AccessKeyId>\
             </Credentials></GetFederationTokenResult></GetFederationTokenResponse>",
        )
        .unwrap();
        assert!(credentials.has_token());
        let config = signin_token_config("signin.aws.amazon.com", &credentials).unwrap();
        assert!(config.contains("ASIAFED") && config.contains("FED%2BTOKEN"));
    }
    #[test]
    fn config_values_cannot_break_out_of_their_line() {
        assert_eq!(quoted(r#"a"b\c"#).unwrap(), r#""a\"b\\c""#);
        assert!(quoted("a\nurl = \"https://evil\"").is_err());
        assert!(quoted("a\rb").is_err());
    }
    #[test]
    fn answers_are_split_into_body_status_and_error_type() {
        assert_eq!(
            split_response("{\"a\":1}\n200 ").unwrap(),
            ("{\"a\":1}", 200, "")
        );
        assert_eq!(
            split_response("{}\n403 AccessDeniedException:http://internal").unwrap(),
            ("{}", 403, "AccessDeniedException:http://internal")
        );
        assert_eq!(split_response("\n000 ").unwrap().1, 0);
        assert!(split_response("garbage").is_err());
    }
    #[test]
    fn xml_answers_are_read() {
        let regions = r#"<?xml version="1.0" encoding="UTF-8"?>
<DescribeRegionsResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
    <requestId>59dbff89-35bd-4eac-99ed-be587EXAMPLE</requestId>
    <regionInfo>
        <item><regionName>eu-west-1</regionName><regionEndpoint>ec2.eu-west-1.amazonaws.com</regionEndpoint><optInStatus>opt-in-not-required</optInStatus></item>
        <item><regionName>us-east-1</regionName><regionEndpoint>ec2.us-east-1.amazonaws.com</regionEndpoint><optInStatus>opt-in-not-required</optInStatus></item>
    </regionInfo>
</DescribeRegionsResponse>"#;
        assert_eq!(
            xml_values(regions, "regionName"),
            ["eu-west-1", "us-east-1"]
        );
        let identity = r#"<GetCallerIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">
  <GetCallerIdentityResult>
    <Arn>arn:aws:sts::123456789012:assumed-role/Admin&amp;Co/me</Arn>
    <UserId>AROAEXAMPLE:me</UserId>
    <Account>123456789012</Account>
  </GetCallerIdentityResult>
</GetCallerIdentityResponse>"#;
        assert_eq!(
            xml_values(identity, "Arn"),
            ["arn:aws:sts::123456789012:assumed-role/Admin&Co/me"]
        );
        assert_eq!(xml_values(identity, "Account"), ["123456789012"]);
        assert!(xml_values("<a>unclosed", "a").is_empty());
    }
    #[test]
    fn aws_errors_read_as_code_and_message() {
        let ec2 = "<?xml version=\"1.0\"?><Response><Errors><Error><Code>UnauthorizedOperation</Code><Message>You are not authorized to perform this operation.</Message></Error></Errors><RequestID>x</RequestID></Response>";
        assert_eq!(
            error_message(403, ec2, ""),
            "UnauthorizedOperation: You are not authorized to perform this operation."
        );
        let sts = "<ErrorResponse><Error><Type>Sender</Type><Code>ExpiredToken</Code><Message>The security token included in the request is expired</Message></Error></ErrorResponse>";
        assert_eq!(
            error_message(400, sts, ""),
            "ExpiredToken: The security token included in the request is expired"
        );
        let eks = r#"{"message":"User is not authorized to perform: eks:ListClusters"}"#;
        assert_eq!(
            error_message(
                403,
                eks,
                "AccessDeniedException:http://internal.amazon.com/coral/"
            ),
            "AccessDeniedException: User is not authorized to perform: eks:ListClusters"
        );
        assert_eq!(error_message(502, "", ""), "HTTP 502");
    }
    #[test]
    fn cluster_lists_follow_every_page() {
        let pages = [
            r#"{"clusters":["a","b"],"nextToken":"t/1+="}"#,
            r#"{"clusters":["c"],"nextToken":null}"#,
        ];
        let mut asked = Vec::new();
        let names = list_pages("eu-west-1", |token| {
            asked.push(token.map(str::to_owned));
            Ok(pages[asked.len() - 1].to_owned())
        })
        .unwrap();
        assert_eq!(names, ["a", "b", "c"]);
        assert_eq!(asked, [None, Some("t/1+=".to_owned())]);
        let endless = list_pages("eu-west-1", |_| {
            Ok(r#"{"clusters":[],"nextToken":"x"}"#.into())
        });
        assert!(endless.unwrap_err().contains("more than"));
        assert!(list_pages("eu-west-1", |_| Ok("<html>".into())).is_err());
        assert_eq!(
            list_pages("eu-west-1", |_| Err("AccessDenied".into())),
            Err("AccessDenied".into())
        );
    }
    #[test]
    fn credentials_come_only_from_a_session() {
        assert!(Credentials::from_env(&AwsEnv::default()).is_none());
        let env = AwsEnv::from_pairs(&[("AWS_ACCESS_KEY_ID", "a"), ("AWS_SECRET_ACCESS_KEY", "b")]);
        let c = Credentials::from_env(&env).unwrap();
        assert_eq!((c.access_key.as_str(), c.token.is_none()), ("a", true));
        assert!(
            Credentials::from_env(&AwsEnv::from_pairs(&[("AWS_ACCESS_KEY_ID", "a")])).is_none()
        );
    }
    /// Needs the network: real endpoints must reject the example keys with their own error.
    #[test]
    #[ignore]
    fn real_endpoints_answer_with_readable_errors() {
        let cancel = AtomicBool::new(false);
        let sts = caller_identity(&example(), &cancel).err().unwrap();
        let ec2 = describe_regions(&example(), &cancel).unwrap_err();
        let eks = list_clusters(&example(), "eu-west-1", &cancel).unwrap_err();
        eprintln!("sts: {sts}\nec2: {ec2}\neks: {eks}");
        assert!(sts.starts_with("InvalidClientTokenId"), "{sts}");
        assert!(ec2.starts_with("AuthFailure"), "{ec2}");
        assert!(eks.starts_with("UnrecognizedClientException"), "{eks}");
    }
    #[test]
    fn a_cancelled_request_stops_quickly() {
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            flag.store(true, Ordering::Relaxed);
        });
        // A server that accepts the connection and never answers the TLS handshake.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = server.local_addr().unwrap().to_string();
        let request = Request {
            host,
            path: "/",
            query: vec![],
            region: "us-east-1",
            service: "sts",
        };
        let started = std::time::Instant::now();
        let result = call(&request, &example(), &cancel);
        assert_eq!(result, Err("cancelled".into()));
        assert!(started.elapsed() < std::time::Duration::from_secs(7));
    }
    #[test]
    fn assume_role_requests_go_to_the_profiles_sts_endpoint() {
        let role = AssumeRole {
            arn: "arn:aws:iam::123456789012:role/Ops",
            session_name: "me",
            external_id: Some("x/y"),
            duration: Some("900"),
            mfa: Some(("arn:aws:iam::123456789012:mfa/me", "123456")),
            region: Some("eu-west-1"),
        };
        let request = assume_role_request(&role);
        assert_eq!(
            request.url(),
            "https://sts.eu-west-1.amazonaws.com/?Action=AssumeRole&DurationSeconds=900&ExternalId=x%2Fy&RoleArn=arn%3Aaws%3Aiam%3A%3A123456789012%3Arole%2FOps&RoleSessionName=me&SerialNumber=arn%3Aaws%3Aiam%3A%3A123456789012%3Amfa%2Fme&TokenCode=123456&Version=2011-06-15"
        );
        assert_eq!((request.region, request.service), ("eu-west-1", "sts"));
        let global = assume_role_request(&AssumeRole {
            region: None,
            mfa: None,
            external_id: None,
            duration: None,
            ..role
        });
        assert_eq!(global.host, "sts.amazonaws.com");
        assert_eq!(global.region, "us-east-1");
        assert!(!global.url().contains("TokenCode"));
    }
    #[test]
    fn assumed_roles_give_credentials_and_expiry() {
        let body = "<AssumeRoleResponse><AssumeRoleResult><Credentials><AccessKeyId>ASIAEXAMPLE</AccessKeyId><SecretAccessKey>s/e+c</SecretAccessKey><SessionToken>tok&amp;en</SessionToken><Expiration>2026-11-24T11:00:00Z</Expiration></Credentials></AssumeRoleResult></AssumeRoleResponse>";
        let (credentials, expires) = assumed(body).ok().unwrap();
        assert_eq!(
            expires,
            crate::backend::parse_utc("2026-11-24T11:00:00Z").unwrap()
        );
        assert_eq!(
            session_lines(&credentials, Some(expires), Some("eu-west-1")).as_str(),
            "AWS_ACCESS_KEY_ID=ASIAEXAMPLE\nAWS_SECRET_ACCESS_KEY=s/e+c\nAWS_SESSION_TOKEN=tok&en\nAWS_CREDENTIAL_EXPIRATION=2026-11-24T11:00:00Z\nAWS_REGION=eu-west-1\nAWS_DEFAULT_REGION=eu-west-1\n"
        );
        assert!(assumed("<Credentials><AccessKeyId>A</AccessKeyId></Credentials>").is_err());
    }
}
