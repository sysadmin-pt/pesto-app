//! Where a profile's credentials come from, and signing in to it without Granted or the
//! AWS CLI (docs/design/native-aws.md §9, phase 5): IAM Identity Center, static keys,
//! `credential_process`, and roles assumed from another profile (`source_profile` +
//! `role_arn`), with an MFA code when the role asks for one. The order follows the AWS CLI.
//! Credentials stay in memory only.
use crate::aws::{assume_role, session_lines, AssumeRole, Credentials};
use crate::backend::{now_secs, parse_utc, run_config_with_timeout, AwsEnv};
use crate::cloud::{aws_credentials_value, aws_profile_value};
use crate::sso::{self, SsoProfile};
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;
use zeroize::Zeroizing;

/// Profiles a chain may pass through before it is taken for a loop.
const MAX_CHAIN: usize = 10;
/// Seconds a `credential_process` command may run; Granted's may wait for a browser.
const PROCESS_SECONDS: u64 = 180;

/// How one profile gets its credentials.
#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    Sso(SsoProfile),
    /// `aws_access_key_id` and `aws_secret_access_key` (and maybe `aws_session_token`).
    Keys {
        profile: String,
    },
    /// The `credential_process` command line.
    Process(String),
    /// `role_arn`, assumed with the credentials of `source`.
    Role {
        role: Role,
        source: Box<Source>,
    },
}
/// The settings of a profile with `role_arn`.
#[derive(Debug, PartialEq, Eq)]
pub struct Role {
    pub profile: String,
    pub arn: String,
    pub session_name: Option<String>,
    pub external_id: Option<String>,
    pub duration: Option<String>,
    pub mfa_serial: Option<String>,
    pub region: Option<String>,
}

/// The AWS config and shared credentials files, as text.
pub struct Files<'a> {
    pub config: &'a str,
    pub credentials: &'a str,
}
impl Files<'_> {
    fn config(&self, profile: &str, key: &str) -> Option<String> {
        aws_profile_value(self.config, profile, key).filter(|v| !v.is_empty())
    }
    fn has_keys(&self, profile: &str, in_credentials: bool) -> bool {
        ["aws_access_key_id", "aws_secret_access_key"]
            .iter()
            .all(|key| self.key(profile, key, in_credentials).is_some())
    }
    fn key(&self, profile: &str, key: &str, in_credentials: bool) -> Option<String> {
        if in_credentials {
            aws_credentials_value(self.credentials, profile, key).filter(|v| !v.is_empty())
        } else {
            self.config(profile, key)
        }
    }
}

/// How `profile` gets its credentials, or why Pesto cannot sign in to it (naming the key).
pub fn source(files: &Files, profile: &str) -> Result<Source, String> {
    source_in(files, profile, &mut Vec::new())
}
fn source_in(files: &Files, profile: &str, seen: &mut Vec<String>) -> Result<Source, String> {
    if seen.iter().any(|p| p == profile) || seen.len() >= MAX_CHAIN {
        seen.push(profile.to_owned());
        return Err(format!(
            "AWS profiles {} form a loop through source_profile.",
            seen.join(" → ")
        ));
    }
    seen.push(profile.to_owned());
    let get = |key: &str| files.config(profile, key);
    let unsupported = |key: &str| {
        format!(
            "AWS profile {profile} uses {key}, which Pesto does not support. Use a profile with SSO, a role, credential_process or access keys."
        )
    };
    if let Some(arn) = get("role_arn") {
        if get("credential_source").is_some() {
            return Err(unsupported("credential_source"));
        }
        let Some(from) = get("source_profile") else {
            return Err(format!(
                "AWS profile {profile} has role_arn but no source_profile. Add one to ~/.aws/config."
            ));
        };
        // A profile may assume its role with its own keys (the AWS CLI allows it).
        let source = if from == profile {
            static_keys(files, profile).ok_or_else(|| {
                format!("AWS profile {profile} is its own source_profile but has no access keys.")
            })?
        } else {
            source_in(files, &from, seen)?
        };
        let role = Role {
            profile: profile.to_owned(),
            arn,
            session_name: get("role_session_name"),
            external_id: get("external_id"),
            duration: get("duration_seconds"),
            mfa_serial: get("mfa_serial"),
            region: get("region"),
        };
        return Ok(Source::Role {
            role,
            source: Box::new(source),
        });
    }
    if get("web_identity_token_file").is_some() {
        return Err(unsupported("web_identity_token_file"));
    }
    if let Some(sso) = sso::sso_profile(files.config, profile)? {
        return Ok(Source::Sso(sso));
    }
    if files.has_keys(profile, true) {
        return Ok(Source::Keys {
            profile: profile.to_owned(),
        });
    }
    if let Some(command) = get("credential_process") {
        return Ok(Source::Process(command));
    }
    static_keys(files, profile).ok_or_else(|| {
        format!(
            "AWS profile {profile} has no credentials Pesto can use: none of sso_session, sso_start_url, role_arn, credential_process or aws_access_key_id."
        )
    })
}
fn static_keys(files: &Files, profile: &str) -> Option<Source> {
    (files.has_keys(profile, true) || files.has_keys(profile, false)).then(|| Source::Keys {
        profile: profile.to_owned(),
    })
}

impl Source {
    /// The SSO sign-in at the start of the chain, which needs a browser.
    pub fn sso(&self) -> Option<&SsoProfile> {
        match self {
            Self::Sso(sso) => Some(sso),
            Self::Role { source, .. } => source.sso(),
            _ => None,
        }
    }
    /// The MFA device a role in the chain asks a code for. One code is asked per sign-in,
    /// so a chain with two such roles is refused.
    pub fn mfa_serial(&self) -> Result<Option<&str>, String> {
        let Self::Role { role, source } = self else {
            return Ok(None);
        };
        match (role.mfa_serial.as_deref(), source.mfa_serial()?) {
            (Some(_), Some(_)) => Err(format!(
                "AWS profile {} chains two roles that ask for an MFA code; Pesto asks for one per sign-in.",
                role.profile
            )),
            (mine, theirs) => Ok(mine.or(theirs)),
        }
    }
}

/// A one-use reply channel ties the code to the job that resolved the source credentials.
pub struct MfaRequest {
    pub serial: String,
    pub reply: mpsc::Sender<Zeroizing<String>>,
}

/// What a sign-in needs from the user besides the profile.
pub struct Approval {
    pub flow: sso::Flow,
    /// Bundle id of the SSO browser; needed only when the chain starts with SSO.
    pub browser: String,
    pub mfa: Option<mpsc::Sender<MfaRequest>>,
}

impl Approval {
    fn request_code(
        &self,
        role: &Role,
        cancel: &AtomicBool,
    ) -> Result<Option<Zeroizing<String>>, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let Some(serial) = &role.mfa_serial else {
            return Ok(None);
        };
        let requests = self
            .mfa
            .as_ref()
            .ok_or_else(|| format!("AWS profile {} needs an MFA code to sign in.", role.profile))?;
        let (reply, codes) = mpsc::channel();
        requests
            .send(MfaRequest {
                serial: serial.clone(),
                reply,
            })
            .map_err(|_| "cancelled")?;
        while !cancel.load(Ordering::Relaxed) {
            match codes.recv_timeout(Duration::from_millis(100)) {
                Ok(code) if !cancel.load(Ordering::Relaxed) => return Ok(Some(code)),
                Ok(_) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
        Err("cancelled".into())
    }
}

/// Signs in to `source` and returns its session as `KEY=value` lines for
/// [`crate::backend::set_aws_session`]. `region` is the signed-in profile's own.
pub fn sign_in(
    files: &Files,
    source: &Source,
    region: Option<&str>,
    approval: &Approval,
    cancel: &AtomicBool,
) -> Result<Zeroizing<String>, String> {
    let login = |sso: &SsoProfile| {
        sso::sign_in(sso, approval.flow, &approval.browser, cancel).map(Zeroizing::new)
    };
    if let Source::Sso(sso) = source {
        // Its lines already carry the profile's region.
        return login(sso);
    }
    let (credentials, expires) = resolve(files, source, approval, cancel, login)?;
    Ok(session_lines(&credentials, expires, region))
}
/// The credentials of `source` and their expiry when known.
fn resolve(
    files: &Files,
    source: &Source,
    approval: &Approval,
    cancel: &AtomicBool,
    login: impl FnOnce(&SsoProfile) -> Result<Zeroizing<String>, String>,
) -> Result<(Credentials, Option<u64>), String> {
    match source {
        Source::Sso(sso) => from_lines(&login(sso)?),
        Source::Keys { profile } => keys(files, profile),
        Source::Process(command) => process(command, cancel),
        Source::Role { role, source } => {
            let (credentials, _) = resolve(files, source, approval, cancel, login)?;
            let name = role
                .session_name
                .clone()
                .unwrap_or_else(|| format!("pesto-{}", now_secs()));
            // Browser approval and earlier roles must finish before the code starts ageing.
            let code = approval.request_code(role, cancel)?;
            let mfa = role
                .mfa_serial
                .as_deref()
                .zip(code.as_ref().map(|c| c.as_str()));
            let request = AssumeRole {
                arn: &role.arn,
                session_name: &name,
                external_id: role.external_id.as_deref(),
                duration: role.duration.as_deref(),
                mfa,
                region: role.region.as_deref(),
            };
            let (credentials, expires) = assume_role(&credentials, &request, cancel)?;
            Ok((credentials, Some(expires)))
        }
    }
}
fn from_lines(lines: &str) -> Result<(Credentials, Option<u64>), String> {
    let var = |key: &str| {
        lines.lines().find_map(|line| {
            let (k, v) = line.split_once('=')?;
            (k == key).then(|| v.to_owned())
        })
    };
    let expires = var("AWS_CREDENTIAL_EXPIRATION").and_then(|v| parse_utc(&v));
    let credentials =
        Credentials::from_vars(var).ok_or("AWS SSO returned incomplete credentials")?;
    Ok((credentials, expires))
}
/// Static keys from the credentials file, else from the config file.
fn keys(files: &Files, profile: &str) -> Result<(Credentials, Option<u64>), String> {
    let in_credentials = files.has_keys(profile, true);
    let var = |key: &str| {
        let name = match key {
            "AWS_ACCESS_KEY_ID" => "aws_access_key_id",
            "AWS_SECRET_ACCESS_KEY" => "aws_secret_access_key",
            "AWS_SESSION_TOKEN" => "aws_session_token",
            _ => return None,
        };
        files.key(profile, name, in_credentials)
    };
    let credentials = Credentials::from_vars(var)
        .ok_or_else(|| format!("AWS profile {profile} has no access keys."))?;
    Ok((credentials, None))
}
/// Runs a `credential_process` command (split like a shell would, but run without one, as
/// the AWS CLI does) and reads the credentials it prints.
fn process(command: &str, cancel: &AtomicBool) -> Result<(Credentials, Option<u64>), String> {
    let words = split_command(command)?;
    let (program, args) = words
        .split_first()
        .ok_or("credential_process in ~/.aws/config is empty")?;
    let output = Zeroizing::new(
        run_config_with_timeout(
            program,
            args,
            None,
            cancel,
            Some(PROCESS_SECONDS),
            &AwsEnv::default(),
        )
        .map_err(|e| match e.as_str() {
            "cancelled" => e,
            _ => format!("credential_process {program} failed: {}", e.trim()),
        })?,
    );
    process_credentials(&output).map_err(|e| format!("credential_process {program}: {e}"))
}
fn process_credentials(output: &str) -> Result<(Credentials, Option<u64>), String> {
    let value: Value =
        serde_json::from_str(output).map_err(|_| "it did not print credentials as JSON")?;
    if value["Version"].as_u64() != Some(1) {
        return Err("it printed credentials of an unknown Version (expected 1)".into());
    }
    let text = |key: &str| value[key].as_str().map(str::to_owned);
    let credentials = Credentials::from_vars(|key| match key {
        "AWS_ACCESS_KEY_ID" => text("AccessKeyId"),
        "AWS_SECRET_ACCESS_KEY" => text("SecretAccessKey"),
        "AWS_SESSION_TOKEN" => text("SessionToken"),
        _ => None,
    })
    .ok_or("it printed no AccessKeyId or SecretAccessKey")?;
    let expires = match text("Expiration") {
        Some(at) => Some(parse_utc(&at).ok_or("it printed an unreadable Expiration")?),
        None => None,
    };
    Ok((credentials, expires))
}
/// Words of a command line with POSIX shell quoting: `'…'`, `"…"` and `\`.
fn split_command(text: &str) -> Result<Vec<String>, String> {
    let (mut words, mut word, mut in_word) = (Vec::new(), String::new(), false);
    let mut chars = text.chars();
    let unclosed = || "credential_process in ~/.aws/config has an unclosed quote".to_owned();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next().ok_or_else(unclosed)? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next().ok_or_else(unclosed)? {
                        '"' => break,
                        '\\' => match chars.next().ok_or_else(unclosed)? {
                            c @ ('"' | '\\' | '$' | '`') => word.push(c),
                            c => {
                                word.push('\\');
                                word.push(c);
                            }
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(c) = chars.next() {
                    word.push(c);
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
[profile sso]
sso_start_url = https://example.awsapps.com/start
sso_region = eu-west-1
sso_account_id = 111111111111
sso_role_name = Dev

[profile admin]
role_arn = arn:aws:iam::222222222222:role/Admin
source_profile = sso
region = eu-central-1

[profile chained]
role_arn = arn:aws:iam::333333333333:role/Ops
source_profile = admin
mfa_serial = arn:aws:iam::111111111111:mfa/me
role_session_name = me
external_id = abc
duration_seconds = 900

[profile twice]
role_arn = arn:aws:iam::444444444444:role/X
source_profile = chained
mfa_serial = arn:aws:iam::111111111111:mfa/me

[profile keys]
region = us-east-1

[profile inline]
aws_access_key_id = AKIDINLINE
aws_secret_access_key = inline-secret

[profile self]
role_arn = arn:aws:iam::555555555555:role/Self
source_profile = self

[profile proc]
credential_process = /usr/local/bin/creds --profile "my prof"

[profile loop-a]
role_arn = arn:aws:iam::1:role/A
source_profile = loop-b

[profile loop-b]
role_arn = arn:aws:iam::1:role/B
source_profile = loop-a

[profile ec2]
role_arn = arn:aws:iam::1:role/A
credential_source = Ec2InstanceMetadata

[profile web]
web_identity_token_file = /tmp/token

[profile mfa-keys]
role_arn = arn:aws:iam::666666666666:role/Mfa
source_profile = keys
mfa_serial = arn:aws:iam::111111111111:mfa/me

[profile empty]
region = eu-west-1
"#;
    const CREDENTIALS: &str = "[keys]\naws_access_key_id = AKIDFILE\naws_secret_access_key = file-secret\n\n[self]\naws_access_key_id = AKIDSELF\naws_secret_access_key = self-secret\n";
    fn files() -> Files<'static> {
        Files {
            config: CONFIG,
            credentials: CREDENTIALS,
        }
    }

    #[test]
    fn profiles_resolve_in_the_aws_cli_order() {
        let files = files();
        assert!(matches!(source(&files, "sso"), Ok(Source::Sso(_))));
        assert_eq!(
            source(&files, "keys"),
            Ok(Source::Keys {
                profile: "keys".into()
            })
        );
        assert_eq!(
            source(&files, "inline"),
            Ok(Source::Keys {
                profile: "inline".into()
            })
        );
        assert_eq!(
            source(&files, "proc"),
            Ok(Source::Process(
                "/usr/local/bin/creds --profile \"my prof\"".into()
            ))
        );
        let Ok(Source::Role { role, source: from }) = source(&files, "chained") else {
            panic!("chained is a role");
        };
        assert_eq!(role.arn, "arn:aws:iam::333333333333:role/Ops");
        assert_eq!(
            (role.session_name.as_deref(), role.external_id.as_deref()),
            (Some("me"), Some("abc"))
        );
        assert_eq!(role.duration.as_deref(), Some("900"));
        let Source::Role { role: admin, .. } = from.as_ref() else {
            panic!("admin is a role");
        };
        assert_eq!(admin.region.as_deref(), Some("eu-central-1"));
        assert_eq!(
            from.sso().map(|s| s.role_name.as_str()),
            Some("Dev"),
            "the chain starts with SSO"
        );
        assert_eq!(
            source(&files, "self"),
            Ok(Source::Role {
                role: Role {
                    profile: "self".into(),
                    arn: "arn:aws:iam::555555555555:role/Self".into(),
                    session_name: None,
                    external_id: None,
                    duration: None,
                    mfa_serial: None,
                    region: None,
                },
                source: Box::new(Source::Keys {
                    profile: "self".into()
                }),
            })
        );
    }
    #[test]
    fn unsupported_profiles_say_why() {
        let files = files();
        let error = |p| source(&files, p).unwrap_err();
        assert!(
            error("loop-a").contains("loop-a → loop-b → loop-a"),
            "{}",
            error("loop-a")
        );
        assert!(error("ec2").contains("credential_source"));
        assert!(error("web").contains("web_identity_token_file"));
        assert!(error("empty").contains("no credentials Pesto can use"));
        assert!(error("missing").contains("no credentials"));
    }
    #[test]
    fn one_mfa_code_is_asked_per_sign_in() {
        let files = files();
        let serial = |p| {
            source(&files, p)
                .unwrap()
                .mfa_serial()
                .map(|s| s.map(str::to_owned))
        };
        assert_eq!(serial("admin"), Ok(None));
        assert_eq!(
            serial("chained"),
            Ok(Some("arn:aws:iam::111111111111:mfa/me".into()))
        );
        assert!(serial("twice").unwrap_err().contains("two roles"));
    }
    #[test]
    fn mfa_waits_for_sso_and_dismissal_stops_before_sts() {
        let files = files();
        let mut admin = source(&files, "admin").unwrap();
        let Source::Role { role, .. } = &mut admin else {
            panic!()
        };
        role.mfa_serial = Some("device".into());
        let mut approval = Approval {
            flow: sso::Flow::Browser,
            browser: String::new(),
            mfa: None,
        };
        let cancel = AtomicBool::new(false);
        // A missing MFA handler must not mask an earlier SSO failure.
        let result = resolve(&files, &admin, &approval, &cancel, |_| {
            Err("SSO declined".into())
        });
        assert_eq!(result.err().as_deref(), Some("SSO declined"));

        let (tx, rx) = mpsc::channel();
        approval.mfa = Some(tx);
        std::thread::scope(|scope| {
            let job = scope.spawn(|| {
                resolve(&files, &admin, &approval, &cancel, |_| {
                    Ok(Zeroizing::new(
                        "AWS_ACCESS_KEY_ID=test\nAWS_SECRET_ACCESS_KEY=test\n".into(),
                    ))
                })
                .err()
            });
            let request = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(request.serial, "device");
            drop(request);
            assert_eq!(job.join().unwrap().as_deref(), Some("cancelled"));
        });
    }

    #[test]
    fn mfa_replies_are_private_to_the_waiting_job() {
        let Source::Role { role, .. } = source(&files(), "mfa-keys").unwrap() else {
            panic!()
        };
        let (tx, rx) = mpsc::channel();
        let approval = Approval {
            flow: sso::Flow::DeviceCode,
            browser: String::new(),
            mfa: Some(tx),
        };
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let job = scope.spawn(|| approval.request_code(&role, &cancel));
            let stale = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            cancel.store(true, Ordering::Relaxed);
            assert_eq!(job.join().unwrap().err().as_deref(), Some("cancelled"));

            cancel.store(false, Ordering::Relaxed);
            let job = scope.spawn(|| approval.request_code(&role, &cancel));
            let fresh = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(stale.reply.send(Zeroizing::new("111111".into())).is_err());
            fresh.reply.send(Zeroizing::new("222222".into())).unwrap();
            let code = job.join().unwrap().unwrap().unwrap();
            assert_eq!(code.as_str(), "222222");
        });
    }

    #[test]
    fn static_keys_become_a_session_without_expiry() {
        let approval = Approval {
            flow: sso::Flow::Browser,
            browser: String::new(),
            mfa: None,
        };
        let files = files();
        let keys = source(&files, "keys").unwrap();
        let lines = sign_in(
            &files,
            &keys,
            Some("us-east-1"),
            &approval,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            lines.as_str(),
            "AWS_ACCESS_KEY_ID=AKIDFILE\nAWS_SECRET_ACCESS_KEY=file-secret\nAWS_REGION=us-east-1\nAWS_DEFAULT_REGION=us-east-1\n"
        );
        // A role that needs MFA is not tried without a code.
        let role = source(&files, "mfa-keys").unwrap();
        let error = sign_in(&files, &role, None, &approval, &AtomicBool::new(false)).unwrap_err();
        assert!(error.contains("needs an MFA code"), "{error}");
    }
    #[test]
    fn credential_process_output_is_read() {
        let (credentials, expires) = process_credentials(
            r#"{"Version": 1, "AccessKeyId": "AKID", "SecretAccessKey": "s", "SessionToken": "t", "Expiration": "2026-11-24T10:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(expires, parse_utc("2026-11-24T10:00:00Z"));
        assert_eq!(
            session_lines(&credentials, None, None).as_str(),
            "AWS_ACCESS_KEY_ID=AKID\nAWS_SECRET_ACCESS_KEY=s\nAWS_SESSION_TOKEN=t\n"
        );
        assert!(
            process_credentials(r#"{"AccessKeyId": "a", "SecretAccessKey": "s"}"#)
                .err()
                .unwrap()
                .contains("Version")
        );
        assert!(process_credentials(r#"{"Version": 1, "AccessKeyId": "a"}"#).is_err());
        assert!(process_credentials("not json").is_err());
    }
    #[test]
    fn a_real_credential_process_runs_without_a_shell() {
        let json = r#"{"Version":1,"AccessKeyId":"AKIDPROC","SecretAccessKey":"x y"}"#;
        let command = format!("/bin/echo '{json}'");
        let (credentials, expires) = process(&command, &AtomicBool::new(false)).unwrap();
        assert_eq!(expires, None);
        assert!(session_lines(&credentials, None, None).contains("AKIDPROC"));
        let error = process("/nonexistent/creds", &AtomicBool::new(false))
            .err()
            .unwrap();
        assert!(
            error.starts_with("credential_process /nonexistent/creds failed"),
            "{error}"
        );
    }
    #[test]
    fn command_lines_split_like_a_shell() {
        assert_eq!(
            split_command(r#"granted credential-process --profile "my prof" a\ b 'c d' "e\"f""#)
                .unwrap(),
            [
                "granted",
                "credential-process",
                "--profile",
                "my prof",
                "a b",
                "c d",
                "e\"f"
            ]
        );
        assert_eq!(split_command("  ''  x").unwrap(), ["", "x"]);
        assert!(split_command("a 'b").is_err());
    }
}
