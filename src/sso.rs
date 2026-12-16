//! IAM Identity Center (SSO) sign-in made by the app itself, without Granted or the AWS CLI
//! (docs/design/native-aws.md §7, phase 3). The approval runs in the browser the user chose
//! for SSO, by default through an authorization code with PKCE on a loopback address, or with
//! a device code. Tokens and credentials stay in memory only.
use crate::aws::{base64, base64url, encode, host, json_request, sha256, JsonAnswer};
use crate::backend::now_secs;
use crate::cloud::{aws_profile_value, aws_sso_session_value};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// The scope GetRoleCredentials needs, asked for when the profile names none.
const SCOPE: &str = "sso:account:access";
/// Seconds the browser approval may take before the sign-in gives up.
const APPROVAL_SECONDS: u64 = 180;
/// The redirect registered for the app; the port is chosen per sign-in (RFC 8252 §7.3).
const REDIRECT: &str = "http://127.0.0.1/oauth/callback";
const CALLBACK_PATH: &str = "/oauth/callback";

/// Where an SSO profile signs in, read from `~/.aws/config`.
#[derive(Debug, PartialEq, Eq)]
pub struct SsoProfile {
    pub start_url: String,
    pub sso_region: String,
    pub account_id: String,
    pub role_name: String,
    pub scopes: Vec<String>,
    /// The profile's own `region`, passed on as `AWS_REGION` as Granted did.
    pub region: Option<String>,
}

/// The SSO settings of `profile`: from its `sso-session`, from the legacy keys in the profile
/// itself, or from Granted's `granted_sso_*` keys. `None` for a profile that is not SSO,
/// which Granted still signs in; an error names a key that is missing.
pub fn sso_profile(config: &str, profile: &str) -> Result<Option<SsoProfile>, String> {
    let get = |key: &str| aws_profile_value(config, profile, key).filter(|v| !v.is_empty());
    let missing = |key: &str, section: &str| {
        format!("The {section} in ~/.aws/config has no {key}. Add it and sign in again.")
    };
    let in_profile = format!("profile {profile}");
    let (start_url, sso_region, scopes) = if let Some(session) = get("sso_session") {
        let section = format!("sso-session {session}");
        let value = |key: &str| {
            aws_sso_session_value(config, &session, key)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| missing(key, &section))
        };
        let scopes = aws_sso_session_value(config, &session, "sso_registration_scopes")
            .map(|s| {
                s.split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        (value("sso_start_url")?, value("sso_region")?, scopes)
    } else if let Some(url) = get("sso_start_url") {
        let region = get("sso_region").ok_or_else(|| missing("sso_region", &in_profile))?;
        (url, region, Vec::new())
    } else if let Some(url) = get("granted_sso_start_url") {
        let region =
            get("granted_sso_region").ok_or_else(|| missing("granted_sso_region", &in_profile))?;
        (url, region, Vec::new())
    } else {
        return Ok(None);
    };
    let either = |key: &str| {
        get(key)
            .or_else(|| get(&format!("granted_{key}")))
            .ok_or_else(|| missing(key, &in_profile))
    };
    // The region becomes part of the host that tokens are sent to.
    crate::aws::region_name(&sso_region)?;
    let region = get("region");
    if let Some(region) = &region {
        crate::aws::region_name(region)?;
    }
    let scopes = if scopes.is_empty() {
        vec![SCOPE.to_owned()]
    } else {
        scopes
    };
    Ok(Some(SsoProfile {
        start_url,
        sso_region,
        account_id: either("sso_account_id")?,
        role_name: either("sso_role_name")?,
        scopes,
        region,
    }))
}

/// How the user approves the sign-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// The browser comes back to Pesto on 127.0.0.1 (authorization code with PKCE).
    Browser,
    /// The user confirms a code shown by Pesto (device authorization).
    DeviceCode,
}

/// A client registration with the SSO OIDC service, reused for the app run.
struct Client {
    key: (String, String, Flow),
    id: String,
    secret: Zeroizing<String>,
    expires: u64,
}
/// What CreateToken grants: an access token, its expiry (Unix seconds), and a refresh token
/// when AWS gives one (browser sign-ins; device-code sign-ins get none).
#[derive(Clone)]
struct Grant {
    access: Zeroizing<String>,
    expires: u64,
    refresh: Option<Zeroizing<String>>,
}
impl Grant {
    fn fresh(&self, now: u64) -> bool {
        self.expires > now + 60
    }
}
/// An SSO grant, reused for every profile of the same start URL. It is kept past the access
/// token's expiry while it holds a refresh token, which renews it without the browser.
struct Token {
    key: (String, String),
    /// The client registration the refresh token belongs to.
    flow: Flow,
    grant: Grant,
}
impl Token {
    fn usable(&self, now: u64) -> bool {
        self.grant.fresh(now) || self.grant.refresh.is_some()
    }
}
static CLIENTS: Mutex<Vec<Client>> = Mutex::new(Vec::new());
static TOKENS: Mutex<Vec<Token>> = Mutex::new(Vec::new());
/// The device code the user should see while a device sign-in waits.
static USER_CODE: Mutex<Option<String>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
/// The code to confirm in the browser, while a device-code sign-in waits for it.
pub fn user_code() -> Option<String> {
    lock(&USER_CODE).clone()
}
/// Whether this run still holds an approval for `profile`'s start URL, so signing in to it
/// should open no browser page (unless AWS has since ended the SSO session).
pub fn approved(profile: &SsoProfile) -> bool {
    let now = now_secs();
    lock(&TOKENS)
        .iter()
        .any(|t| t.key.0 == profile.start_url && t.key.1 == profile.sso_region && t.usable(now))
}
/// Holds `grant` for `key`, replacing what was held before.
fn keep(key: (String, String), flow: Flow, grant: Grant) {
    let mut tokens = lock(&TOKENS);
    tokens.retain(|t| t.key != key);
    tokens.push(Token { key, flow, grant });
}
/// Drops the SSO sign-ins of this run, so the next sign-in asks the browser again.
pub fn forget() {
    lock(&TOKENS).clear();
}
/// Shows the device code until dropped.
struct ShownCode;
impl ShownCode {
    fn new(code: &str) -> Self {
        *lock(&USER_CODE) = Some(code.to_owned());
        Self
    }
}
impl Drop for ShownCode {
    fn drop(&mut self) {
        *lock(&USER_CODE) = None;
    }
}

/// Signs in to `profile` and returns its session as `KEY=value` lines, the form Granted's
/// `--exec env` gave, for [`crate::backend::set_aws_session`]. Approval pages open in
/// `browser` (a bundle id).
pub fn sign_in(
    profile: &SsoProfile,
    flow: Flow,
    browser: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let key = (profile.start_url.clone(), profile.sso_region.clone());
    let held = {
        let mut tokens = lock(&TOKENS);
        let now = now_secs();
        tokens.retain(|t| t.usable(now));
        tokens
            .iter()
            .find(|t| t.key == key)
            .map(|t| (t.flow, t.grant.clone()))
    };
    if let Some((held_flow, grant)) = held {
        if grant.fresh(now_secs()) {
            if let Ok(session) = role_credentials(profile, &grant.access, cancel)? {
                return Ok(session);
            }
        }
        // Expired, revoked or signed out elsewhere: renew without the browser when possible.
        if let Some(refresh) = &grant.refresh {
            if let Some(renewed) = renew(profile, held_flow, refresh, cancel)? {
                if let Ok(session) = role_credentials(profile, &renewed.access, cancel)? {
                    keep(key, held_flow, renewed);
                    return Ok(session);
                }
            }
        }
        lock(&TOKENS).retain(|t| t.key != key);
    }
    let grant = match flow {
        Flow::Browser => approve_in_browser(profile, browser, cancel)?,
        Flow::DeviceCode => approve_with_code(profile, browser, cancel)?,
    };
    let session = role_credentials(profile, &grant.access, cancel)?.map_err(|_| {
        format!(
            "AWS refused role {} in account {}. Check that your SSO user is assigned to it.",
            profile.role_name, profile.account_id
        )
    })?;
    keep(key, flow, grant);
    Ok(session)
}

/// A new grant for `refresh` (CreateToken with the `refresh_token` grant), or `None` when
/// AWS no longer accepts it, usually because the SSO session ended; the caller then asks the
/// browser again. Network failures and cancelling are errors, as for any other request.
fn renew(
    profile: &SsoProfile,
    flow: Flow,
    refresh: &Zeroizing<String>,
    cancel: &AtomicBool,
) -> Result<Option<Grant>, String> {
    let (client_id, secret) = client(profile, flow, cancel)?;
    let body = json!({
        "clientId": client_id,
        "clientSecret": secret.as_str(),
        "grantType": "refresh_token",
        "refreshToken": refresh.as_str(),
    });
    match oidc(profile, "/token", &body, cancel)? {
        Ok(answer) => Ok(Some(renewed_from(&answer, refresh)?)),
        Err(_) => Ok(None),
    }
}
/// The grant from a refresh answer, keeping `refresh` when AWS does not rotate it.
fn renewed_from(answer: &Value, refresh: &Zeroizing<String>) -> Result<Grant, String> {
    let mut grant = token_from(answer)?;
    grant.refresh.get_or_insert_with(|| refresh.clone());
    Ok(grant)
}

/// A JSON POST to the SSO OIDC service.
fn oidc(
    profile: &SsoProfile,
    path: &str,
    body: &Value,
    cancel: &AtomicBool,
) -> Result<JsonAnswer, String> {
    let body = Zeroizing::new(body.to_string());
    json_request(
        &host("oidc", &profile.sso_region),
        path,
        &[],
        Some(&body),
        cancel,
    )
}
fn text(value: &Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The app's client registration for `flow`, registered on first use.
fn client(
    profile: &SsoProfile,
    flow: Flow,
    cancel: &AtomicBool,
) -> Result<(String, Zeroizing<String>), String> {
    let key = (profile.start_url.clone(), profile.sso_region.clone(), flow);
    {
        let mut clients = lock(&CLIENTS);
        clients.retain(|c| c.expires > now_secs() + 600);
        if let Some(c) = clients.iter().find(|c| c.key == key) {
            return Ok((c.id.clone(), c.secret.clone()));
        }
    }
    let mut body = json!({"clientName": "Pesto", "clientType": "public", "scopes": profile.scopes});
    if flow == Flow::Browser {
        body["grantTypes"] = json!(["authorization_code", "refresh_token"]);
        body["redirectUris"] = json!([REDIRECT]);
        body["issuerUrl"] = json!(profile.start_url);
    }
    let answer = oidc(profile, "/client/register", &body, cancel)?
        .map_err(|(_, _, message)| format!("AWS SSO did not register Pesto: {message}"))?;
    let (Some(id), Some(secret)) = (text(&answer, "clientId"), text(&answer, "clientSecret"))
    else {
        return Err("AWS SSO did not register Pesto: no client id in its answer".into());
    };
    let secret = Zeroizing::new(secret);
    let expires = answer["clientSecretExpiresAt"]
        .as_u64()
        .unwrap_or(now_secs() + 3600);
    lock(&CLIENTS).push(Client {
        key,
        id: id.clone(),
        secret: secret.clone(),
        expires,
    });
    Ok((id, secret))
}

/// The grant in a CreateToken answer.
fn token_from(answer: &Value) -> Result<Grant, String> {
    let token = text(answer, "accessToken").ok_or("AWS SSO returned no access token")?;
    let lifetime = answer["expiresIn"].as_u64().unwrap_or(3600);
    Ok(Grant {
        access: Zeroizing::new(token),
        expires: now_secs() + lifetime,
        refresh: text(answer, "refreshToken").map(Zeroizing::new),
    })
}

/// `len` random bytes from the system.
fn random(len: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; len];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("Cannot read random bytes: {e}"))?;
    Ok(bytes)
}
/// The PKCE challenge for `verifier` (S256).
fn challenge(verifier: &str) -> String {
    base64url(&sha256(verifier.as_bytes()))
}

/// The authorization page the browser opens for the PKCE flow.
fn authorize_url(
    profile: &SsoProfile,
    client_id: &str,
    redirect: &str,
    state: &str,
    challenge: &str,
) -> String {
    format!(
        "https://{}/authorize?response_type=code&client_id={}&redirect_uri={}&scopes={}&state={}&code_challenge_method=S256&code_challenge={}",
        host("oidc", &profile.sso_region),
        encode(client_id),
        encode(redirect),
        encode(&profile.scopes.join(" ")),
        encode(state),
        encode(challenge)
    )
}

/// Authorization code with PKCE: the browser approves, then comes back to a one-request
/// listener on 127.0.0.1.
fn approve_in_browser(
    profile: &SsoProfile,
    browser: &str,
    cancel: &AtomicBool,
) -> Result<Grant, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("Cannot listen on 127.0.0.1 for the SSO approval: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Cannot listen on 127.0.0.1 for the SSO approval: {e}"))?
        .port();
    let redirect = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let (client_id, secret) = client(profile, Flow::Browser, cancel)?;
    let verifier = Zeroizing::new(base64url(&random(32)?));
    let state = base64url(&random(16)?);
    let url = authorize_url(
        profile,
        &client_id,
        &redirect,
        &state,
        &challenge(&verifier),
    );
    crate::browser::open_in(browser, &url, "SSO browser", cancel)?;
    let code = wait_for_code(&listener, &state, cancel)?;
    let body = json!({
        "clientId": client_id,
        "clientSecret": secret.as_str(),
        "grantType": "authorization_code",
        "code": code.as_str(),
        "redirectUri": redirect,
        "codeVerifier": verifier.as_str(),
    });
    let answer = oidc(profile, "/token", &body, cancel)?
        .map_err(|(_, _, message)| format!("AWS SSO did not issue a token: {message}"))?;
    token_from(&answer)
}

/// What one request to the loopback listener brought.
#[derive(Debug, PartialEq, Eq)]
enum Callback {
    /// Some other request (a favicon, a stale tab): answered and ignored.
    NotOurs,
    Code(Zeroizing<String>),
    Refused(String),
}
/// Reads the request line `GET /oauth/callback?code=…&state=… HTTP/1.1`.
fn callback(request_line: &str, state: &str) -> Callback {
    let Some(target) = request_line
        .strip_prefix("GET ")
        .and_then(|rest| rest.split(' ').next())
    else {
        return Callback::NotOurs;
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != CALLBACK_PATH {
        return Callback::NotOurs;
    }
    let params: Vec<(String, Zeroizing<String>)> = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (decode(k), Zeroizing::new(decode(v))))
        .collect();
    let param = |key: &str| {
        params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str().to_owned())
    };
    if param("state").as_deref() != Some(state) {
        return Callback::NotOurs;
    }
    if let Some(error) = param("error") {
        let detail = param("error_description").unwrap_or_default();
        return Callback::Refused(format!("{error} {detail}").trim().to_owned());
    }
    match param("code") {
        Some(code) if !code.is_empty() => Callback::Code(Zeroizing::new(code)),
        _ => Callback::Refused("no authorization code".into()),
    }
}
/// Percent-decoding for a query value (`+` is a space).
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
/// Waits for the browser to come back with the code, answering each request with a page.
fn wait_for_code(
    listener: &TcpListener,
    state: &str,
    cancel: &AtomicBool,
) -> Result<Zeroizing<String>, String> {
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Cannot wait for the SSO approval: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(APPROVAL_SECONDS);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        if Instant::now() > deadline {
            return Err(
                "The SSO approval was not completed within 3 minutes. Sign in again to retry."
                    .into(),
            );
        }
        match listener.accept() {
            Ok((stream, _)) => match answer_request(stream, state) {
                Callback::NotOurs => {}
                Callback::Code(code) => return Ok(code),
                Callback::Refused(why) => {
                    return Err(format!("The SSO sign-in was refused: {why}"))
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100))
            }
            Err(e) => return Err(format!("Cannot wait for the SSO approval: {e}")),
        }
    }
}
/// Reads one request from the browser and answers it with a short page.
fn answer_request(mut stream: TcpStream, state: &str) -> Callback {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut request = Zeroizing::new(Vec::new());
    let mut buf = [0u8; 2048];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 16384 {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => request.extend_from_slice(&buf[..n]),
        }
    }
    let text = Zeroizing::new(String::from_utf8_lossy(&request).into_owned());
    let result = callback(text.lines().next().unwrap_or(""), state);
    let (status, page) = match &result {
        Callback::NotOurs => (
            "404 Not Found",
            result_page(
                "#6f867a",
                "Not a Pesto page",
                "This page is not part of a Pesto sign-in.",
            ),
        ),
        Callback::Code(_) => (
            "200 OK",
            result_page(
                "#6ef0a0",
                "Signed in to AWS",
                "You can close this tab and return to Pesto.",
            ),
        ),
        Callback::Refused(_) => (
            "200 OK",
            result_page(
                "#ff6b6b",
                "Sign-in did not complete",
                "Return to Pesto to see why.",
            ),
        ),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}",
        page.len()
    );
    result
}

/// The page the browser shows after the sign-in redirect, in Pesto's colours (theme.rs)
/// with its logo inlined, since the listener answers only this one request.
fn result_page(accent: &str, title: &str, detail: &str) -> String {
    let logo = base64(include_bytes!("../assets/mark.png"), false);
    format!(
        r#"<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1"><title>Pesto · {title}</title>
<style>
body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#080d0b;color:#e9f1eb;font:15px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif}}
main{{width:min(360px,calc(100vw - 32px));box-sizing:border-box;padding:40px 32px 32px;text-align:center;background:#111a16;border:1px solid #1c2a23;border-radius:14px;box-shadow:0 24px 64px rgba(0,0,0,.45)}}
img{{width:88px;height:88px;display:block;margin:0 auto 20px}}
h1{{margin:0 0 6px;font-size:20px;font-weight:600;color:{accent}}}
p{{margin:0;color:#a9bbb0}}
footer{{margin-top:28px;font-size:12px;color:#6f867a;letter-spacing:.04em}}
</style>
<main><img src="data:image/png;base64,{logo}" alt="Pesto"><h1>{title}</h1><p>{detail}</p><footer>PESTO</footer></main></html>"#
    )
}

/// Domains AWS serves sign-in and device approval pages from: `device.sso.<region>.amazonaws.com`,
/// `<name>.awsapps.com/start`, `*.app.aws` portals, and their China equivalents.
const APPROVAL_DOMAINS: [&str; 5] = [
    "amazonaws.com",
    "amazonaws.com.cn",
    "awsapps.com",
    "awsapps.cn",
    "aws",
];

/// The approval page AWS returned, refused unless it is an `https` page on an AWS domain:
/// it is opened in the browser, so a tampered answer must not send the user elsewhere.
fn approval_page(page: String) -> Result<String, String> {
    let refused =
        || format!("AWS SSO returned an approval page that is not on an AWS domain: {page}");
    let rest = page.strip_prefix("https://").ok_or_else(refused)?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let valid = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
        && !page.chars().any(|c| c.is_control() || c.is_whitespace())
        && APPROVAL_DOMAINS
            .iter()
            .any(|d| host.strip_suffix(d).is_some_and(|sub| sub.ends_with('.')));
    if valid {
        Ok(page)
    } else {
        Err(refused())
    }
}

/// Device authorization: Pesto shows a code, the browser confirms it, Pesto polls.
fn approve_with_code(
    profile: &SsoProfile,
    browser: &str,
    cancel: &AtomicBool,
) -> Result<Grant, String> {
    let (client_id, secret) = client(profile, Flow::DeviceCode, cancel)?;
    let body = json!({"clientId": client_id, "clientSecret": secret.as_str(), "startUrl": profile.start_url});
    let start = oidc(profile, "/device_authorization", &body, cancel)?
        .map_err(|(_, _, message)| format!("AWS SSO did not start the sign-in: {message}"))?;
    let (Some(device), Some(code)) = (text(&start, "deviceCode"), text(&start, "userCode")) else {
        return Err("AWS SSO did not start the sign-in: no device code in its answer".into());
    };
    let device = Zeroizing::new(device);
    let page = text(&start, "verificationUriComplete")
        .or_else(|| text(&start, "verificationUri"))
        .ok_or("AWS SSO did not start the sign-in: no approval page in its answer")?;
    let page = approval_page(page)?;
    let mut interval = start["interval"].as_u64().unwrap_or(5).max(1);
    let deadline = Instant::now() + Duration::from_secs(start["expiresIn"].as_u64().unwrap_or(600));
    let _shown = ShownCode::new(&code);
    crate::browser::open_in(browser, &page, "SSO browser", cancel)?;
    let body = json!({
        "clientId": client_id,
        "clientSecret": secret.as_str(),
        "grantType": "urn:ietf:params:oauth:grant-type:device_code",
        "deviceCode": device.as_str(),
    });
    loop {
        sleep(interval, cancel)?;
        if Instant::now() > deadline {
            return Err(format!(
                "The code {code} was not confirmed in time. Sign in again to retry."
            ));
        }
        match oidc(profile, "/token", &body, cancel)? {
            Ok(answer) => return token_from(&answer),
            Err((_, error, message)) => match error["error"].as_str() {
                Some("authorization_pending") => {}
                Some("slow_down") => interval += 5,
                _ => return Err(format!("AWS SSO did not issue a token: {message}")),
            },
        }
    }
}
fn sleep(seconds: u64, cancel: &AtomicBool) -> Result<(), String> {
    let until = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < until {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// The role's session from the SSO portal (GetRoleCredentials). A 401 or 403 is returned
/// as `Ok(Err(status))` so a cached token can be replaced; other failures are errors.
fn role_credentials(
    profile: &SsoProfile,
    token: &str,
    cancel: &AtomicBool,
) -> Result<Result<String, u16>, String> {
    let path = format!(
        "/federation/credentials?account_id={}&role_name={}",
        encode(&profile.account_id),
        encode(&profile.role_name)
    );
    match json_request(
        &host("portal.sso", &profile.sso_region),
        &path,
        &[("x-amz-sso_bearer_token", token)],
        None,
        cancel,
    )? {
        Ok(answer) => session_lines(&answer, profile.region.as_deref()).map(Ok),
        Err((status @ (401 | 403), _, _)) => Ok(Err(status)),
        Err((_, _, message)) => Err(format!("AWS SSO did not return credentials: {message}")),
    }
}
/// `KEY=value` lines for a GetRoleCredentials answer; the expiry there is in milliseconds.
fn session_lines(answer: &Value, region: Option<&str>) -> Result<String, String> {
    let role = &answer["roleCredentials"];
    let incomplete = "AWS SSO returned incomplete credentials";
    let expires = role["expiration"].as_u64().ok_or(incomplete)? / 1000;
    let credentials = crate::aws::Credentials::from_vars(|key| match key {
        "AWS_ACCESS_KEY_ID" => text(role, "accessKeyId"),
        "AWS_SECRET_ACCESS_KEY" => text(role, "secretAccessKey"),
        "AWS_SESSION_TOKEN" => text(role, "sessionToken"),
        _ => None,
    })
    .filter(|c| c.has_token())
    .ok_or(incomplete)?;
    Ok(
        crate::aws::session_lines(&credentials, Some(expires), region)
            .as_str()
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_approval_pages_on_aws_domains_are_opened() {
        for good in [
            "https://device.sso.us-east-1.amazonaws.com/?user_code=ABCD-EFGH",
            "https://d-1234567890.awsapps.com/start/#/device?user_code=ABCD-EFGH",
            "https://ssoins-1234.portal.eu-west-1.app.aws/device?user_code=ABCD-EFGH",
            "https://device.sso.cn-north-1.amazonaws.com.cn/?user_code=ABCD-EFGH",
        ] {
            assert_eq!(approval_page(good.into()).as_deref(), Ok(good));
        }
        for bad in [
            "http://device.sso.us-east-1.amazonaws.com/",
            "https://evil.example/?amazonaws.com",
            "https://amazonaws.com.evil.example/",
            "https://evilamazonaws.com/",
            "https://user@device.sso.us-east-1.amazonaws.com/",
            "https://device.sso.us-east-1.amazonaws.com:8443/",
            "https://awsapps.com/",
            "https://device.sso.us-east-1.amazonaws.com/ --args",
            "javascript:alert(1)",
        ] {
            assert!(approval_page(bad.into()).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn regions_that_could_change_the_host_are_refused() {
        let config = "\
[profile bad]
sso_start_url = https://corp.awsapps.com/start
sso_region = evil.example/#
sso_account_id = 111122223333
sso_role_name = Admin
[profile bad-region]
sso_start_url = https://corp.awsapps.com/start
sso_region = eu-west-1
sso_account_id = 111122223333
sso_role_name = Admin
region = us-east-1.evil.example
";
        assert!(sso_profile(config, "bad").is_err());
        assert!(sso_profile(config, "bad-region").is_err());
    }

    #[test]
    fn a_held_approval_covers_its_start_url_only() {
        let profile = |url: &str| SsoProfile {
            start_url: url.into(),
            sso_region: "eu-west-1".into(),
            account_id: "111111111111".into(),
            role_name: "Dev".into(),
            scopes: Vec::new(),
            region: None,
        };
        let held = profile("https://approved-test.awsapps.com/start");
        assert!(!approved(&held));
        let key = (held.start_url.clone(), held.sso_region.clone());
        let grant = |expires: u64, refresh: Option<&str>| Grant {
            access: Zeroizing::new("token".into()),
            expires,
            refresh: refresh.map(|r| Zeroizing::new(r.to_owned())),
        };
        keep(key.clone(), Flow::Browser, grant(now_secs() + 3600, None));
        assert!(approved(&held));
        assert!(!approved(&profile("https://other-test.awsapps.com/start")));

        // An expired access token still counts while a refresh token can renew it...
        keep(
            key.clone(),
            Flow::Browser,
            grant(now_secs(), Some("refresh")),
        );
        assert!(approved(&held));
        assert_eq!(
            lock(&TOKENS).iter().filter(|t| t.key == key).count(),
            1,
            "keep replaces the earlier grant"
        );
        // ...but not without one.
        keep(key.clone(), Flow::DeviceCode, grant(now_secs(), None));
        assert!(!approved(&held));
        lock(&TOKENS).retain(|t| t.key != key);
    }

    #[test]
    fn grants_carry_the_refresh_token_and_keep_it_when_not_rotated() {
        let first = token_from(&json!({
            "accessToken": "access-1",
            "expiresIn": 3600,
            "refreshToken": "refresh-1",
        }))
        .unwrap();
        assert_eq!(first.access.as_str(), "access-1");
        assert!(first.fresh(now_secs()));
        assert_eq!(
            first.refresh.as_deref().map(String::as_str),
            Some("refresh-1")
        );

        let device = token_from(&json!({"accessToken": "access", "expiresIn": 3600})).unwrap();
        assert!(device.refresh.is_none());

        let old = Zeroizing::new("refresh-1".to_owned());
        let kept =
            renewed_from(&json!({"accessToken": "access-2", "expiresIn": 3600}), &old).unwrap();
        assert_eq!(kept.access.as_str(), "access-2");
        assert_eq!(
            kept.refresh.as_deref().map(String::as_str),
            Some("refresh-1")
        );
        let rotated = renewed_from(
            &json!({"accessToken": "access-3", "expiresIn": 3600, "refreshToken": "refresh-2"}),
            &old,
        )
        .unwrap();
        assert_eq!(
            rotated.refresh.as_deref().map(String::as_str),
            Some("refresh-2")
        );

        assert!(renewed_from(&json!({"error": "invalid_grant"}), &old).is_err());
        assert!(!token_from(&json!({"accessToken": "a", "expiresIn": 30}))
            .unwrap()
            .fresh(now_secs()));
    }

    #[test]
    fn sso_profiles_are_read_in_all_three_shapes() {
        let config = "\
[profile modern]
sso_session = corp
sso_account_id = 111122223333
sso_role_name = Admin
region = eu-west-1
[sso-session corp]
sso_start_url = https://corp.awsapps.com/start
sso_region = eu-central-1
sso_registration_scopes = sso:account:access, extra
[profile legacy]
sso_start_url = https://old.awsapps.com/start
sso_region = us-east-1
sso_account_id = 1
sso_role_name = Read
[profile granted]
credential_process = granted credential-process --profile granted
granted_sso_start_url=https://g.awsapps.com/start
granted_sso_region=us-west-2
granted_sso_account_id=2
granted_sso_role_name=Dev
[profile keys]
region = us-east-1
[profile broken]
sso_session = nowhere
";
        let modern = sso_profile(config, "modern").unwrap().unwrap();
        assert_eq!(
            modern,
            SsoProfile {
                start_url: "https://corp.awsapps.com/start".into(),
                sso_region: "eu-central-1".into(),
                account_id: "111122223333".into(),
                role_name: "Admin".into(),
                scopes: vec!["sso:account:access".into(), "extra".into()],
                region: Some("eu-west-1".into()),
            }
        );
        let legacy = sso_profile(config, "legacy").unwrap().unwrap();
        assert_eq!(
            (
                legacy.sso_region.as_str(),
                legacy.role_name.as_str(),
                legacy.scopes
            ),
            ("us-east-1", "Read", vec![SCOPE.to_owned()])
        );
        let granted = sso_profile(config, "granted").unwrap().unwrap();
        assert_eq!(
            (
                granted.start_url.as_str(),
                granted.sso_region.as_str(),
                granted.account_id.as_str(),
                granted.role_name.as_str()
            ),
            ("https://g.awsapps.com/start", "us-west-2", "2", "Dev")
        );
        assert_eq!(sso_profile(config, "keys").unwrap(), None);
        let error = sso_profile(config, "broken").unwrap_err();
        assert!(
            error.contains("sso-session nowhere") && error.contains("sso_start_url"),
            "{error}"
        );
    }
    #[test]
    fn pkce_matches_rfc_7636() {
        let bytes = [
            116, 24, 223, 180, 151, 153, 224, 37, 79, 250, 96, 125, 216, 173, 187, 186, 22, 212,
            37, 77, 105, 214, 191, 240, 91, 88, 5, 88, 83, 132, 141, 121,
        ];
        let verifier = base64url(&bytes);
        assert_eq!(verifier, "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(
            challenge(&verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        // RFC 4648 §10, in the URL alphabet and without padding.
        for (input, output) in [
            ("", ""),
            ("f", "Zg"),
            ("fo", "Zm8"),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg"),
            ("fooba", "Zm9vYmE"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64url(input.as_bytes()), output);
        }
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
        // The standard alphabet with padding, for data URIs.
        for (input, output) in [("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v")] {
            assert_eq!(base64(input.as_bytes(), false), output);
        }
        assert_eq!(base64(&[0xfb, 0xff], false), "+/8=");
        assert_eq!(random(32).unwrap().len(), 32);
    }
    #[test]
    fn only_the_matching_redirect_carries_the_code() {
        let state = "s1";
        assert_eq!(
            callback("GET /oauth/callback?code=abc%2Bd&state=s1 HTTP/1.1", state),
            Callback::Code(Zeroizing::new("abc+d".into()))
        );
        assert_eq!(
            callback("GET /favicon.ico HTTP/1.1", state),
            Callback::NotOurs
        );
        assert_eq!(
            callback("GET /oauth/callback?code=abc&state=other HTTP/1.1", state),
            Callback::NotOurs
        );
        assert_eq!(
            callback("POST /oauth/callback?code=abc&state=s1 HTTP/1.1", state),
            Callback::NotOurs
        );
        assert_eq!(
            callback("GET /oauth/callback?error=access_denied&error_description=User+said+no&state=s1 HTTP/1.1", state),
            Callback::Refused("access_denied User said no".into())
        );
        assert_eq!(decode("a%20b%zz%4"), "a b%zz%4");
    }
    #[test]
    fn the_listener_answers_the_browser_and_returns_the_code() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let browser = std::thread::spawn(move || {
            let get = |path: &str| {
                let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
                write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
                let mut page = String::new();
                s.read_to_string(&mut page).unwrap();
                page
            };
            (
                get("/favicon.ico"),
                get("/oauth/callback?code=xyz&state=st"),
            )
        });
        let code = wait_for_code(&listener, "st", &AtomicBool::new(false)).unwrap();
        assert_eq!(code.as_str(), "xyz");
        let (other, done) = browser.join().unwrap();
        assert!(other.starts_with("HTTP/1.1 404"), "{other}");
        assert!(
            done.starts_with("HTTP/1.1 200") && done.contains("return to Pesto"),
            "{done}"
        );
        // A cancelled sign-in stops waiting at once.
        let cancel = AtomicBool::new(true);
        assert_eq!(
            wait_for_code(&listener, "st", &cancel).unwrap_err(),
            "cancelled"
        );
    }
    #[test]
    fn role_credentials_become_a_session_with_its_expiry() {
        let answer = json!({"roleCredentials": {
            "accessKeyId": "ASIAEXAMPLE", "secretAccessKey": "secret", "sessionToken": "token",
            "expiration": 1_700_000_000_000u64,
        }});
        let lines = session_lines(&answer, Some("eu-west-1")).unwrap();
        assert_eq!(lines, "AWS_ACCESS_KEY_ID=ASIAEXAMPLE\nAWS_SECRET_ACCESS_KEY=secret\nAWS_SESSION_TOKEN=token\nAWS_CREDENTIAL_EXPIRATION=2023-11-14T22:13:20Z\nAWS_REGION=eu-west-1\nAWS_DEFAULT_REGION=eu-west-1\n");
        assert_eq!(
            crate::backend::parse_utc("2023-11-14T22:13:20Z"),
            Some(1_700_000_000)
        );
        assert!(session_lines(&json!({"roleCredentials": {"accessKeyId": "a"}}), None).is_err());
    }
    #[test]
    fn approval_pages_and_hosts_follow_the_partition() {
        let profile = SsoProfile {
            start_url: "https://x.awsapps.com/start".into(),
            sso_region: "cn-north-1".into(),
            account_id: "1".into(),
            role_name: "r".into(),
            scopes: vec![SCOPE.into()],
            region: None,
        };
        assert_eq!(
            host("portal.sso", "eu-west-1"),
            "portal.sso.eu-west-1.amazonaws.com"
        );
        assert_eq!(
            authorize_url(&profile, "id", "http://127.0.0.1:5/oauth/callback", "st", "ch"),
            "https://oidc.cn-north-1.amazonaws.com.cn/authorize?response_type=code&client_id=id&redirect_uri=http%3A%2F%2F127.0.0.1%3A5%2Foauth%2Fcallback&scopes=sso%3Aaccount%3Aaccess&state=st&code_challenge_method=S256&code_challenge=ch"
        );
    }
}
