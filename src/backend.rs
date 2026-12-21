use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;
/// Number of trailing log lines requested from a container.
pub const LOG_LINES: u32 = 500;
/// Replica count assumed when a workload does not report one.
pub const DEFAULT_REPLICAS: u32 = 1;
/// Pseudo-namespace meaning "every namespace".
pub const ALL_NAMESPACES: &str = "All namespaces";
/// Container choice meaning "every container of the pod".
pub const ALL_CONTAINERS: &str = "(all containers)";

/// Link shown for a forward. Port 443 is presented as https; everything else keeps the
/// documented http default.
pub fn forward_address(local_port: u16, remote_port: u16) -> String {
    let scheme = if remote_port == 443 { "https" } else { "http" };
    format!("{scheme}://localhost:{local_port}")
}

/// `kubectl logs` arguments for one pod; `container` may be [`ALL_CONTAINERS`].
pub fn pod_log_args(name: &str, container: &str, previous: bool, follow: bool) -> Vec<String> {
    let mut args = vec!["logs".into(), name.into(), format!("--tail={LOG_LINES}")];
    if container == ALL_CONTAINERS {
        args.extend(["--all-containers=true".into(), "--prefix".into()]);
    } else if !container.is_empty() {
        args.extend(["-c".into(), container.into()]);
    }
    if previous {
        args.push("--previous".into());
    }
    if follow {
        args.push("--follow".into());
    }
    args
}
/// Names of every container (init containers last) in a pod manifest.
pub fn containers(pod: &Value) -> Vec<String> {
    ["containers", "initContainers"]
        .iter()
        .filter_map(|key| {
            pod.pointer(&format!("/spec/{key}"))
                .and_then(Value::as_array)
        })
        .flatten()
        .filter_map(|c| c["name"].as_str().map(str::to_owned))
        .collect()
}
/// Names of the pod's regular containers; init containers are not running and cannot be
/// entered with `kubectl exec`.
pub fn shell_containers(pod: &Value) -> Vec<String> {
    pod.pointer("/spec/containers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|c| c["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}
/// Seconds a short kubectl/helm call may run before it is killed.
const TIMEOUT: u64 = 90;
/// In-memory AWS session from Granted. Secret values are wiped when dropped or cleared.
struct AwsSession {
    vars: Vec<(String, Zeroizing<String>)>,
    /// Expiry as Unix seconds, when Granted reported one.
    expires: Option<u64>,
    /// Profile these credentials were signed in for.
    profile: String,
}
static AWS_SESSION: Mutex<AwsSession> = Mutex::new(AwsSession {
    vars: Vec::new(),
    expires: None,
    profile: String::new(),
});
/// Bumped whenever the session changes, so credentials derived from it (exec-plugin tokens
/// cached by the native client) are not reused after a new sign-in or sign-out.
static AWS_GENERATION: AtomicU64 = AtomicU64::new(0);
pub fn aws_session_generation() -> u64 {
    AWS_GENERATION.load(Ordering::Acquire)
}
/// The session is plain data, so a poisoned lock is still safe to use.
fn aws_session() -> std::sync::MutexGuard<'static, AwsSession> {
    AWS_SESSION.lock().unwrap_or_else(|e| e.into_inner())
}
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
/// Parses `YYYY-MM-DDTHH:MM:SS` followed by `Z` or an offset like `+00:00` into Unix seconds.
pub fn parse_utc(text: &str) -> Option<u64> {
    let t = text.trim();
    let (date, time) = t.split_once(['T', ' '])?;
    let mut d = date.split('-').map(|n| n.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let clock: String = time.chars().take(8).collect();
    let mut c = clock.split(':').map(|n| n.parse::<i64>().ok());
    let (h, mi, sec) = (c.next()??, c.next()??, c.next()??);
    // After the clock may come a fraction, then `Z` or a `+HH:MM` / `-HH:MM` offset from UTC.
    let offset = time
        .get(clock.len()..)
        .and_then(|tail| tail.find(['+', '-']).map(|i| &tail[i..]))
        .map_or(Some(0), parse_offset)?;
    // Days since 1970-01-01 (civil-from-days inverse).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + h * 3600 + mi * 60 + sec - offset).ok()
}
/// Seconds east of UTC for an offset such as `+02:00`, `-0530` or `+01`.
fn parse_offset(offset: &str) -> Option<i64> {
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let digits: String = offset[1..].chars().filter(char::is_ascii_digit).collect();
    let hours: i64 = digits.get(..2)?.parse().ok()?;
    let minutes: i64 = digits.get(2..4).unwrap_or("0").parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}
/// Records an expiry for the current session. Nothing happens if it was cleared meanwhile.
#[cfg(test)]
pub fn set_aws_expiry(at: u64) {
    let mut session = aws_session();
    if !session.vars.is_empty() {
        session.expires = Some(at);
    }
}
pub fn clear_aws_session() {
    let mut session = aws_session();
    session.vars.clear();
    session.expires = None;
    session.profile.clear();
    AWS_GENERATION.fetch_add(1, Ordering::AcqRel);
}
/// Profile the in-memory session belongs to; empty when there is none.
pub fn aws_session_profile() -> String {
    aws_session().profile.clone()
}
pub fn set_aws_session(output: &str, profile: &str) -> Result<(), String> {
    const KEPT: [&str; 6] = [
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AWS_REGION",
        "AWS_DEFAULT_REGION",
        "AWS_CREDENTIAL_EXPIRATION",
    ];
    let vars: Vec<(String, Zeroizing<String>)> = output
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| KEPT.contains(key))
        .map(|(k, v)| (k.to_owned(), Zeroizing::new(v.to_owned())))
        .collect();
    if !["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"]
        .iter()
        .all(|k| vars.iter().any(|(key, v)| key == k && !v.is_empty()))
    {
        return Err("AWS did not return session credentials. Sign in again.".into());
    }
    let expires = vars
        .iter()
        .find(|(k, _)| k == "AWS_CREDENTIAL_EXPIRATION")
        .and_then(|(_, v)| parse_utc(v));
    // Signing in again would only return the same keys, so say so instead of looping.
    if expires.is_some_and(|at| at <= now_secs()) {
        return Err(
            "AWS returned credentials that have already expired. Renew them and sign in again."
                .into(),
        );
    }
    let mut session = aws_session();
    session.vars = vars;
    session.expires = expires;
    session.profile = profile.to_owned();
    AWS_GENERATION.fetch_add(1, Ordering::AcqRel);
    Ok(())
}
#[derive(Debug, PartialEq, Eq)]
pub enum AwsState {
    None,
    /// Active; seconds left when the expiry is known.
    Active(Option<u64>),
    Expired,
}
pub fn aws_session_state() -> AwsState {
    let session = aws_session();
    if session.vars.is_empty() {
        AwsState::None
    } else {
        let now = now_secs();
        match session.expires {
            Some(at) if at <= now => AwsState::Expired,
            Some(at) => AwsState::Active(Some(at - now)),
            None => AwsState::Active(None),
        }
    }
}
/// Session credentials picked for one command, taken when it is started so a later
/// sign-in cannot change them under it. Empty means the user's own AWS configuration.
#[derive(Clone, Default)]
pub struct AwsEnv(Vec<(String, Zeroizing<String>)>);
impl AwsEnv {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// One variable of the session, for signing requests in-process.
    pub fn var(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    #[cfg(test)]
    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        Self(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), Zeroizing::new(v.to_string())))
                .collect(),
        )
    }
    pub fn apply(&self, command: &mut Command) {
        if self.is_empty() {
            return;
        }
        command
            .env_remove("AWS_PROFILE")
            .env_remove("AWS_DEFAULT_PROFILE");
        command.envs(self.0.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
}
/// The context a kubectl (`--context`) or helm (`--kube-context`) command targets.
fn command_context(args: &[String]) -> Option<&str> {
    args.iter().enumerate().find_map(|(i, arg)| {
        ["--context", "--kube-context"].iter().find_map(|flag| {
            if arg == flag {
                args.get(i + 1).map(String::as_str)
            } else {
                arg.strip_prefix(flag)?.strip_prefix('=')
            }
        })
    })
}
/// Credentials for one aws/kubectl/helm command. `aws` commands are the app's own calls for
/// the signed-in profile. kubectl and helm get the session only when the context they
/// target was imported with that same profile (`profiles`: context → profile), so contexts
/// set up elsewhere keep their own exec-plugin profile. An expired session is never used.
pub fn aws_env(
    program: &str,
    args: &[String],
    profiles: &std::collections::BTreeMap<String, String>,
) -> AwsEnv {
    if !matches!(aws_session_state(), AwsState::Active(_)) {
        return AwsEnv::default();
    }
    let session = aws_session();
    let wanted = ["kubectl", "helm"].contains(&program)
        && command_context(args)
            .and_then(|context| profiles.get(context))
            .is_some_and(|profile| *profile == session.profile);
    if wanted {
        AwsEnv(session.vars.clone())
    } else {
        AwsEnv::default()
    }
}
/// The session's variables, for the app's own AWS requests; empty without an active one.
pub fn aws_session_env() -> AwsEnv {
    if !matches!(aws_session_state(), AwsState::Active(_)) {
        return AwsEnv::default();
    }
    AwsEnv(aws_session().vars.clone())
}
/// Resolves a tool through PATH (which `main` extends with the usual macOS
/// locations and the user's ~/.local/bin, then the folder of downloaded tools), so user
/// installs win.
pub fn binary(name: &str) -> String {
    crate::tools::find(name)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.into())
}
/// Expands a leading `~` or `~/` in a user-typed path. The app often launches with the
/// working directory at `/`, so `~` must not be passed to kubectl literally.
pub fn expand_path(path: &str) -> String {
    let path = path.trim();
    if path == "~" {
        return std::env::var("HOME").unwrap_or_else(|_| path.into());
    }
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::Path::new(&home)
                .join(rest)
                .to_string_lossy()
                .into_owned();
        }
    }
    path.to_owned()
}
/// The effective target of a kubectl/helm command, for the confirmation dialog.
#[derive(Debug, PartialEq, Eq)]
pub struct Scope {
    pub context: String,
    pub namespace: String,
    pub kubeconfig: String,
}
/// The arguments kubectl and helm read flags from: pflag stops at `--`, and everything
/// after it (such as the command `exec` runs) is passed on untouched.
fn flag_args(args: &[String]) -> &[String] {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    &args[..end]
}
/// Last value of any of `flags` (`--x value`, `--x=value`, or a short `-xvalue`), because
/// pflag lets a later occurrence override an earlier one.
fn effective_value<'a>(args: &'a [String], flags: &[&str]) -> Option<&'a str> {
    let args = flag_args(args);
    let mut value = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut matched = None;
        for flag in flags {
            if arg == *flag {
                matched = args.get(i + 1).map(String::as_str);
                if matched.is_some() {
                    i += 1;
                }
                break;
            }
            if let Some(rest) = arg.strip_prefix(&format!("{flag}=")) {
                matched = Some(rest);
                break;
            }
            if flag.len() == 2
                && flag.starts_with('-')
                && !arg.starts_with("--")
                && arg.starts_with(flag)
                && arg.len() > 2
            {
                matched = Some(&arg[2..]);
                break;
            }
        }
        if let Some(v) = matched {
            value = Some(v);
        }
        i += 1;
    }
    value
}
/// A user-typed shell argument that would silently retarget the command away from the
/// cluster/namespace shown in the confirmation.
pub fn target_flag(tokens: &[String]) -> Option<&str> {
    flag_args(tokens).iter().find_map(|token| {
        let name = token.split('=').next().unwrap_or(token);
        let retargets = matches!(
            name,
            "--context"
                | "--kube-context"
                | "--kubeconfig"
                | "--cluster"
                | "--server"
                | "--user"
                | "--namespace"
                | "--all-namespaces"
        ) || {
            let short = short_group(token);
            short.all || short.server || short.namespace.is_some()
        };
        retargets.then_some(token.as_str())
    })
}
/// What a group of single-dash flags such as `-Ao`, `-wn prod` or `-Rnkube-system` sets.
#[derive(Default)]
struct ShortGroup<'a> {
    all: bool,
    server: bool,
    /// `Some("")` means the namespace is the next argument.
    namespace: Option<&'a str>,
}
/// Reads a kubectl short-flag group. Flags that take a value swallow the rest of the group,
/// so scanning stops there.
fn short_group(arg: &str) -> ShortGroup<'_> {
    let mut group = ShortGroup::default();
    if arg.starts_with("--") || !arg.starts_with('-') {
        return group;
    }
    for (i, c) in arg.char_indices().skip(1) {
        let rest = &arg[i + c.len_utf8()..];
        match c {
            'A' => group.all = true,
            'n' => {
                group.namespace = Some(rest.trim_start_matches('='));
                break;
            }
            's' => {
                group.server = true;
                break;
            }
            'f' | 'l' | 'o' | 'c' | 'p' | 'L' | 'k' => break,
            _ => {}
        }
    }
    group
}
/// Human-readable scope of a kubectl/helm argument list for confirmation prompts.
pub fn scope_of(args: &[String]) -> Scope {
    let context = effective_value(args, &["--context", "--kube-context"])
        .filter(|v| !v.is_empty())
        .unwrap_or("(kubeconfig current context)");
    let kubeconfig = effective_value(args, &["--kubeconfig"])
        .filter(|v| !v.is_empty())
        .unwrap_or("");
    let args = flag_args(args);
    let mut namespace = "(context default)";
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let short = short_group(arg);
        let mut takes_next = arg == "--namespace";
        let value = if short.all || arg == "--all-namespaces" {
            Some("all namespaces")
        } else if let Some(ns) = short.namespace {
            takes_next = ns.is_empty();
            if takes_next {
                args.get(i + 1).map(String::as_str)
            } else {
                Some(ns)
            }
        } else if arg == "--namespace" {
            args.get(i + 1).map(String::as_str)
        } else {
            arg.strip_prefix("--namespace=")
        };
        if let Some(v) = value {
            namespace = if v.is_empty() { "(context default)" } else { v };
        }
        if takes_next {
            i += 1;
        }
        i += 1;
    }
    Scope {
        context: context.into(),
        namespace: namespace.into(),
        kubeconfig: kubeconfig.into(),
    }
}
/// Removes secret payloads from a list response before it is retained. Labels, annotations and
/// metadata stay, so search, selection and actions still work; the payload is fetched only when
/// the user opens the YAML/Visual view and asks for it.
pub fn strip_secret_payloads(v: &mut Value) {
    if let Some(object) = v.as_object_mut() {
        object.remove("data");
        object.remove("stringData");
    }
    if let Some(annotations) = v
        .pointer_mut("/metadata/annotations")
        .and_then(Value::as_object_mut)
    {
        annotations.remove("kubectl.kubernetes.io/last-applied-configuration");
    }
}
/// Hides secret payloads, including the copy kubectl stores in the last-applied annotation.
pub fn redact_secret(v: &mut Value) {
    const NOTE: &str = "Hidden — use Reveal to inspect secret data";
    if v.get("data").is_some() {
        v["data"] = Value::String(NOTE.into());
    }
    if v.get("stringData").is_some() {
        v["stringData"] = Value::String(NOTE.into());
    }
    if let Some(annotations) = v
        .pointer_mut("/metadata/annotations")
        .and_then(Value::as_object_mut)
    {
        if annotations.contains_key("kubectl.kubernetes.io/last-applied-configuration") {
            annotations.insert(
                "kubectl.kubernetes.io/last-applied-configuration".into(),
                Value::String(NOTE.into()),
            );
        }
    }
}
/// The subcommand of a kubectl or helm call: the first argument that is not a global flag or
/// a flag's value. kubectl calls start with `--kubeconfig`, `--context` and `-n` from
/// [`kube_args`], so the first argument is usually not the subcommand.
fn subcommand(args: &[String]) -> Option<&str> {
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if !arg.starts_with('-') {
            return Some(arg);
        }
        let takes_value = matches!(
            arg.as_str(),
            "--kubeconfig"
                | "--context"
                | "--kube-context"
                | "-n"
                | "--namespace"
                | "--cluster"
                | "--user"
                | "-s"
                | "--server"
                | "--request-timeout"
        );
        if takes_value {
            rest.next();
        }
    }
    None
}
/// Seconds a call may run before it is stopped. Release changes get time to finish.
fn timeout_for(program: &str, args: &[String]) -> u64 {
    let sub = subcommand(args).unwrap_or_default();
    let changes_release =
        program == "helm" && ["install", "upgrade", "uninstall", "rollback"].contains(&sub);
    let slow_apply = program == "kubectl" && ["apply", "diff", "patch"].contains(&sub);
    if changes_release {
        600
    } else if slow_apply {
        300
    } else {
        TIMEOUT
    }
}
/// Whether a call changes the cluster, so warnings it prints on stderr are worth keeping.
fn mutates(args: &[String]) -> bool {
    matches!(
        subcommand(args),
        Some(
            "apply"
                | "delete"
                | "scale"
                | "rollout"
                | "upgrade"
                | "uninstall"
                | "install"
                | "rollback"
                | "patch"
                | "edit"
        )
    )
}
/// `kubectl diff` exits 1 when it found differences, which is its normal answer.
fn found_differences(program: &str, args: &[String], code: Option<i32>) -> bool {
    program == "kubectl" && subcommand(args) == Some("diff") && code == Some(1)
}
/// Asks a child to finish (SIGTERM) and force-kills it only if it ignores that for a few
/// seconds, so tools like helm can record a clean state instead of being cut off mid-change.
fn stop(child: &mut Child) {
    let id = child.id() as i32;
    unsafe {
        // Jobs get their own process group; signal the whole group so auth plugins stop too.
        if libc::kill(-id, libc::SIGTERM) != 0 {
            libc::kill(id, libc::SIGTERM);
        }
    }
    for _ in 0..125 {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(40));
    }
    unsafe {
        libc::kill(-id, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}
/// Every EKS cluster `credentials` can see, across all enabled regions, as
/// `{"account","clusters":[{"region","name"}],"failed":["region"]}`. A region that cannot be listed
/// (denied by policy, throttled) goes in `failed` instead of hiding the rest; if every
/// region fails the first error is returned.
pub fn discover_eks(
    credentials: &crate::aws::Credentials,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let regions = crate::aws::describe_regions(credentials, cancel)?;
    // The account tells clusters with the same name and region in different accounts apart.
    let account = crate::aws::caller_identity(credentials, cancel)
        .map(|identity| identity.account)
        .unwrap_or_default();
    scan_regions(&regions, &account, cancel, |region| {
        crate::aws::list_clusters(credentials, region, cancel)
    })
}
/// Runs `list` for every region, 8 at a time, and builds the [`discover_eks`] answer.
fn scan_regions(
    regions: &[String],
    account: &str,
    cancel: &AtomicBool,
    list: impl Fn(&str) -> Result<Vec<String>, String> + Sync,
) -> Result<String, String> {
    let mut clusters = Vec::new();
    let mut failed = Vec::new();
    let mut first_error = None;
    // A few regions at a time, so a large account does not open dozens of connections.
    for batch in regions.chunks(8) {
        let list = &list;
        let results: Vec<_> = thread::scope(|scope| {
            let handles: Vec<_> = batch
                .iter()
                .map(|region| scope.spawn(move || (region, list(region))))
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        for (region, result) in results {
            match result {
                Ok(names) => clusters.extend(
                    names
                        .iter()
                        .map(|name| json!({"region": region, "name": name})),
                ),
                Err(e) => {
                    failed.push(region.clone());
                    first_error.get_or_insert(e);
                }
            }
        }
    }
    if let (Some(e), true) = (first_error, failed.len() == regions.len()) {
        return Err(e);
    }
    Ok(json!({"account": account, "clusters": clusters, "failed": failed}).to_string())
}
pub fn run_config(
    program: &str,
    args: &[String],
    input: Option<String>,
    cancel: &AtomicBool,
    aws: &AwsEnv,
) -> Result<String, String> {
    run_config_with_timeout(program, args, input, cancel, None, aws)
}
/// Like [`run_config`], with an optional override for the wall-clock limit. Used by the
/// best-effort cleanup on app exit, which must not block the UI for the normal 90 s.
pub fn run_config_with_timeout(
    program: &str,
    args: &[String],
    input: Option<String>,
    cancel: &AtomicBool,
    timeout: Option<u64>,
    aws: &AwsEnv,
) -> Result<String, String> {
    let mut command = Command::new(binary(program));
    aws.apply(&mut command);
    run_command(command, program, args, input, cancel, timeout)
}
/// Runs a kubeconfig exec credential plugin the way kubectl would: with the context's AWS
/// session, then the kubeconfig's own `env` entries and `KUBERNETES_EXEC_INFO` on top, minus
/// `drop_env`. Same timeout, cancellation and process-group stop as every other command, and
/// errors never include the environment.
pub fn run_plugin(
    program: &str,
    args: &[String],
    env: &[(String, String)],
    drop_env: &[String],
    cancel: &AtomicBool,
    aws: &AwsEnv,
) -> Result<String, String> {
    let mut command = Command::new(binary(program));
    aws.apply(&mut command);
    command.envs(env.iter().map(|(k, v)| (k, v)));
    for key in drop_env {
        command.env_remove(key);
    }
    run_command(command, program, args, None, cancel, None)
}
fn poll_pipe(pipe: &impl std::os::fd::AsRawFd, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd: pipe.as_raw_fd(),
        events,
        revents: 0,
    }
}
fn nonblocking(fd: std::os::fd::RawFd) -> Result<(), String> {
    // SAFETY: the caller owns this open pipe and both commands use integer flags.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(format!(
                "Cannot configure command pipe: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}
fn retry_io(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
    )
}
fn read_pipe(
    fd: &mut libc::pollfd,
    pipe: &mut impl Read,
    bytes: &mut Vec<u8>,
) -> Result<(), String> {
    if fd.revents == 0 {
        return Ok(());
    }
    let mut buffer = [0; 16384];
    match pipe.read(&mut buffer) {
        Ok(0) => fd.fd = -1, // poll ignores negative descriptors after EOF.
        Ok(n) => bytes.extend_from_slice(&buffer[..n]),
        Err(e) if retry_io(&e) => {}
        Err(e) => return Err(format!("Cannot read command output: {e}")),
    }
    Ok(())
}

fn run_command(
    mut command: Command,
    program: &str,
    args: &[String],
    input: Option<String>,
    cancel: &AtomicBool,
    timeout: Option<u64>,
) -> Result<String, String> {
    let timeout = timeout.unwrap_or_else(|| timeout_for(program, args));
    let start = Instant::now();
    let mut child = command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| {
            // Match kubectl's wording so App::job_failed can offer Pesto credentials.
            if e.kind() == std::io::ErrorKind::NotFound
                && std::path::Path::new(program)
                    .file_name()
                    .is_some_and(|n| n == "aws")
            {
                format!("executable aws not found: {e}")
            } else {
                format!("Cannot start {program}: {e}")
            }
        })?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    // Own all three pipes here so no detached worker can outlive the deadline.
    let mut stdin = child.stdin.take();
    let mut remaining = input.as_deref().unwrap_or_default().as_bytes();
    let mut fds = [
        poll_pipe(stdin.as_ref().unwrap(), libc::POLLOUT),
        poll_pipe(&stdout, libc::POLLIN),
        poll_pipe(&stderr, libc::POLLIN),
    ];
    let mut write_error = None;
    let (mut output, mut errors) = (Vec::new(), Vec::new());
    let result = (|| {
        for fd in &fds {
            nonblocking(fd.fd)?;
        }
        loop {
            let status = child
                .try_wait()
                .map_err(|e| format!("Cannot wait for {program}: {e}"))?;
            if let Some(status) = status {
                // Do not feed any more input to a descendant of an exited command.
                stdin = None;
                if fds[1].fd < 0 && fds[2].fd < 0 {
                    return Ok(status);
                }
            }
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            if start.elapsed().as_secs() >= timeout {
                return Err(format!("{program} did not finish within {timeout} seconds"));
            }

            // One bounded operation per ready pipe keeps a busy stream from
            // starving the other pipes or the next cancellation check.
            if remaining.is_empty() || stdin.is_none() {
                stdin = None;
                fds[0].fd = -1;
            }
            // SAFETY: fds is writable for exactly the supplied number of entries.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 40) } < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("Cannot poll {program}: {e}"));
            }
            read_pipe(&mut fds[1], &mut stdout, &mut output)?;
            read_pipe(&mut fds[2], &mut stderr, &mut errors)?;
            if fds[0].revents != 0
                && !cancel.load(Ordering::Relaxed)
                && start.elapsed().as_secs() < timeout
            {
                let pipe = stdin.as_mut().unwrap();
                match pipe.write(&remaining[..remaining.len().min(16384)]) {
                    Ok(0) => stdin = None,
                    Ok(n) => remaining = &remaining[n..],
                    Err(e) if retry_io(&e) => {}
                    Err(e) => {
                        write_error = Some(e);
                        stdin = None;
                    }
                }
            }
        }
    })();
    let status = result.inspect_err(|_| {
        drop(stdin);
        // Never signal a process group through an already reaped child's PID.
        if matches!(child.try_wait(), Ok(None)) {
            stop(&mut child);
        }
    })?;
    let output = String::from_utf8_lossy(&output).into_owned();
    let errors = String::from_utf8_lossy(&errors).into_owned();
    if status.success() || found_differences(program, args, status.code()) {
        // Prefer a failing command's own diagnostic over a broken pipe.
        if !remaining.is_empty() {
            let reason = write_error
                .map(|e| e.to_string())
                .unwrap_or_else(|| "command closed its input early".into());
            return Err(format!("Cannot write to {program} stdin: {reason}"));
        }
        let mutates = mutates(args);
        Ok(if output.is_empty() {
            errors
        } else if mutates && !errors.trim().is_empty() {
            format!("{}\n{}", output.trim_end(), errors.trim_end())
        } else {
            output
        })
    } else {
        Err(format!("{errors}\n{output}"))
    }
}
/// Signals a child's whole process group while it is still unreaped. Returns true when the
/// child was alive and the signal was sent; false means it had already been waited on and its
/// pid (the group id) may now belong to an unrelated process.
pub fn signal_group(child: &mut Child, signal: libc::c_int) -> bool {
    if matches!(child.try_wait(), Ok(None)) {
        unsafe {
            libc::kill(-(child.id() as i32), signal);
        }
        true
    } else {
        false
    }
}
const WATCHDOG: &str = r#"parent=$PPID; "$@" & child=$!
while kill -0 "$parent" 2>/dev/null && kill -0 "$child" 2>/dev/null; do sleep 1; done
kill "$child" 2>/dev/null; wait "$child" 2>/dev/null"#;
/// What produces a [`Stream`]'s output.
enum Source {
    /// A child process (kubectl, or the watchdog shell running it).
    Process(Child),
    /// Work on a thread of its own, such as a log followed through the Kubernetes API.
    /// `outcome` is set (to whether it succeeded) when the work returns.
    Task {
        cancel: Arc<AtomicBool>,
        outcome: Arc<Mutex<Option<bool>>>,
    },
}
/// Keeps the last 4 KiB of a stream's output for diagnostics.
fn keep_tail(tail: &Mutex<String>, line: &str) {
    let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
    tail.push_str(line);
    if tail.len() > 4096 {
        let cut = tail.len() - 4096;
        let cut = (cut..tail.len())
            .find(|i| tail.is_char_boundary(*i))
            .unwrap_or(0);
        tail.drain(..cut);
    }
}
/// A long-running child (log follow, port-forward) or API task whose output is streamed
/// line by line. Dropping it stops the process or tells the task to stop.
pub struct Stream {
    source: Source,
    lines: Receiver<String>,
    /// Tail of the combined output, kept for diagnostics.
    tail: Arc<Mutex<String>>,
    /// Pipe readers still running; output can arrive after the child has exited.
    readers: Arc<AtomicUsize>,
    /// The child has been waited on (its pid may be reused, so never signal it again), or
    /// the task has returned.
    reaped: bool,
    /// Command-history entry; ended with the exit status here, or Cancelled when dropped.
    record: Option<crate::jobs::LiveRecord>,
}
impl Stream {
    /// Ties a command-history entry to this stream's lifetime.
    pub fn track(&mut self, record: crate::jobs::LiveRecord) {
        self.record = Some(record);
    }
    fn reap(&mut self, ok: bool) {
        self.reaped = true;
        if let Some(record) = &self.record {
            record.end(ok);
        }
    }
    /// With `guard`, a small watchdog shell runs the program and kills it as soon as this
    /// app disappears, even if the app is killed outright (SIGKILL) and cannot clean up.
    pub fn start(
        program: &str,
        args: Vec<String>,
        ctx: &eframe::egui::Context,
        guard: bool,
        aws: &AwsEnv,
    ) -> Result<Self, String> {
        let mut command = if guard {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", WATCHDOG, "sh", &binary(program)]);
            c
        } else {
            Command::new(binary(program))
        };
        aws.apply(&mut command);
        let mut child = command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Own process group: a terminal Ctrl-C or SIGHUP aimed at the app does not reach it first.
            .process_group(0)
            .spawn()
            .map_err(|e| format!("Cannot start {program}: {e}"))?;
        let (tx, lines) = mpsc::sync_channel(1024);
        let tail = Arc::new(Mutex::new(String::new()));
        let readers = Arc::new(AtomicUsize::new(2));
        let pipes: [Box<dyn Read + Send>; 2] = [
            Box::new(child.stdout.take().expect("piped stdout")),
            Box::new(child.stderr.take().expect("piped stderr")),
        ];
        for pipe in pipes {
            let (tx, tail, ctx, readers) = (tx.clone(), tail.clone(), ctx.clone(), readers.clone());
            thread::spawn(move || {
                let mut reader = BufReader::new(pipe);
                let mut raw = Vec::new();
                while matches!(reader.read_until(b'\n', &mut raw), Ok(n) if n > 0) {
                    let line = String::from_utf8_lossy(&raw).into_owned();
                    raw.clear();
                    keep_tail(&tail, &line);
                    if tx.send(line).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
                readers.fetch_sub(1, Ordering::Release);
                ctx.request_repaint();
            });
        }
        Ok(Self {
            source: Source::Process(child),
            lines,
            tail,
            readers,
            reaped: false,
            record: None,
        })
    }
    /// Runs `work` on a thread of its own, streaming each line it passes to `emit`. `emit`
    /// returns false once the stream is dropped; the flag is set then too, and `work` should
    /// stop. An error `work` returns becomes the stream's last line, where kubectl's stderr
    /// would be, and ends the history entry as failed.
    pub fn task(
        ctx: &eframe::egui::Context,
        work: impl FnOnce(&AtomicBool, &dyn Fn(String) -> bool) -> Result<(), String> + Send + 'static,
    ) -> Self {
        let (tx, lines) = mpsc::sync_channel(1024);
        let tail = Arc::new(Mutex::new(String::new()));
        let readers = Arc::new(AtomicUsize::new(1));
        let cancel = Arc::new(AtomicBool::new(false));
        let outcome = Arc::new(Mutex::new(None));
        {
            let (tail, ctx, readers) = (tail.clone(), ctx.clone(), readers.clone());
            let (cancel, outcome) = (cancel.clone(), outcome.clone());
            thread::spawn(move || {
                let emit = |line: String| {
                    keep_tail(&tail, &line);
                    let sent = tx.send(line).is_ok();
                    ctx.request_repaint();
                    sent
                };
                let ok = match work(&cancel, &emit) {
                    Ok(()) => true,
                    Err(error) => {
                        if !cancel.load(Ordering::Relaxed) {
                            emit(format!("{}\n", error.trim_end()));
                        }
                        false
                    }
                };
                // Every line is in the channel before the stream can be seen as ended.
                *outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(ok);
                readers.fetch_sub(1, Ordering::Release);
                ctx.request_repaint();
            });
        }
        Self {
            source: Source::Task { cancel, outcome },
            lines,
            tail,
            readers,
            reaped: false,
            record: None,
        }
    }
    /// [`Self::drain_into`], plus whether the stream has ended: the child has exited and
    /// both pipes have been read to the end, so the returned text includes the last lines.
    /// Returns `(truncated, ended)`.
    pub fn drain_final(&mut self, into: &mut String, cap: usize) -> (bool, bool) {
        // Checked before draining: once the readers are done, everything they read is
        // already in the channel and this drain takes it.
        let ended = !self.running() && self.readers.load(Ordering::Acquire) == 0;
        (self.drain_into(into, cap), ended)
    }
    /// Appends newly arrived output to `into`, keeping at most `cap` bytes.
    /// Returns true when older text had to be dropped.
    pub fn drain_into(&self, into: &mut String, cap: usize) -> bool {
        let mut truncated = false;
        for line in self.lines.try_iter() {
            if line.len() >= cap {
                into.clear();
                let start = line.len() - cap;
                let start = (start..line.len())
                    .find(|i| line.is_char_boundary(*i))
                    .unwrap_or(line.len());
                into.push_str(&line[start..]);
                truncated = true;
                continue;
            }
            into.push_str(&line);
            if into.len() > cap {
                trim_to_cap(into, cap);
                truncated = true;
            }
        }
        truncated
    }
    /// Drops pending output (used by streams whose text is never shown).
    pub fn discard(&self) {
        self.lines.try_iter().for_each(drop);
    }
    pub fn running(&mut self) -> bool {
        if self.reaped {
            return false;
        }
        let ended = match &mut self.source {
            Source::Process(child) => match child.try_wait() {
                Ok(Some(status)) => Some(status.success()),
                Ok(None) => None,
                Err(_) => Some(false),
            },
            Source::Task { outcome, .. } => *outcome.lock().unwrap_or_else(|e| e.into_inner()),
        };
        match ended {
            Some(ok) => {
                self.reap(ok);
                false
            }
            None => true,
        }
    }
    pub fn tail(&self) -> String {
        self.tail
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trim()
            .to_owned()
    }
}
/// Drops the oldest bytes of `text` until it fits in `cap`, keeping char boundaries.
fn trim_to_cap(text: &mut String, cap: usize) {
    if text.len() <= cap {
        return;
    }
    let mut cut = text.len() - cap;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    text.drain(..cut);
}
impl Drop for Stream {
    fn drop(&mut self) {
        // Stop the whole group (watchdog and program), not just its leader. `signal_group`
        // reports whether the child was still unreaped; on a reaped child the pid may have
        // been reused, so it must not be signalled.
        match &mut self.source {
            Source::Process(child) => {
                if signal_group(child, libc::SIGTERM) {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            Source::Task { cancel, .. } => cancel.store(true, Ordering::Relaxed),
        }
        self.reaped = true;
    }
}
pub fn kube_args(context: &str, config: &str, namespace: &str) -> Vec<String> {
    let mut args = vec![];
    let config = expand_path(config);
    if !config.trim().is_empty() {
        args.extend(["--kubeconfig".into(), config]);
    }
    if !context.is_empty() {
        args.extend(["--context".into(), context.into()]);
    }
    if !namespace.is_empty() && namespace != ALL_NAMESPACES {
        args.extend(["-n".into(), namespace.into()]);
    }
    args
}
/// `helm list` for the Helm page. Helm's defaults show only deployed and failed releases and
/// stop at 256, which would hide releases stuck in pending-upgrade, pending-install or
/// uninstalling (the ones that need attention) and cut off large clusters.
pub fn helm_list_args(context: &str, config: &str, namespace: &str) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "list".into(),
        "--all".into(),
        "--max".into(),
        "0".into(),
        "--kube-context".into(),
        context.into(),
        "--output".into(),
        "json".into(),
    ];
    if !config.is_empty() {
        a.extend(["--kubeconfig".into(), expand_path(config)]);
    }
    if namespace == ALL_NAMESPACES {
        a.push("--all-namespaces".into())
    } else {
        a.extend(["-n".into(), namespace.into()]);
    }
    a
}
/// Makes kubectl give up on an unreachable API server after 15 s. The flag applies to the whole
/// request, so it must stay off anything long-lived: log follow, watches, port-forward, shells.
pub const REQUEST_TIMEOUT: &str = "--request-timeout=15s";
/// [`kube_args`] for quick one-shot reads and cleanups, which should fail fast.
pub fn kube_read_args(context: &str, config: &str, namespace: &str) -> Vec<String> {
    let mut args = kube_args(context, config, namespace);
    args.push(REQUEST_TIMEOUT.into());
    args
}
pub fn resource_args(context: &str, config: &str, namespace: &str, resource: &str) -> Vec<String> {
    let mut a = kube_read_args(context, config, namespace);
    a.extend(["get".into(), resource.into(), "-o".into(), "json".into()]);
    if namespace == ALL_NAMESPACES && !cluster_scoped(resource) {
        a.push("--all-namespaces".into());
    }
    a
}
pub fn cluster_scoped(r: &str) -> bool {
    [
        "nodes",
        "namespaces",
        "persistentvolumes",
        "storageclasses",
        "clusterroles",
        "clusterrolebindings",
        "customresourcedefinitions",
    ]
    .contains(&r)
}
/// The `status` string (`True`, `False`, `Unknown`) of one of a resource's conditions.
fn condition<'a>(v: &'a Value, kind: &str) -> Option<&'a str> {
    v.pointer("/status/conditions")?
        .as_array()?
        .iter()
        .find(|c| c["type"] == kind)?["status"]
        .as_str()
}
/// Why a pod's container is not running yet (CrashLoopBackOff, ImagePullBackOff, ...).
fn waiting_reason(pod: &Value) -> Option<&str> {
    ["initContainerStatuses", "containerStatuses"]
        .iter()
        .filter_map(|key| pod.pointer(&format!("/status/{key}"))?.as_array())
        .flatten()
        .find_map(|c| c.pointer("/state/waiting/reason")?.as_str())
}
/// One-word health of a resource, worked out the way kubectl does instead of trusting
/// `phase` alone (a crash-looping pod is still phase Running; a NotReady node has no phase).
pub fn status(v: &Value) -> String {
    if v.pointer("/metadata/deletionTimestamp").is_some() {
        return "Terminating".into();
    }
    if let Some(phase) = v.pointer("/status/phase").and_then(Value::as_str) {
        return match waiting_reason(v) {
            Some(reason) if matches!(phase, "Pending" | "Running") => reason.into(),
            _ if phase == "Running" => {
                let statuses = v
                    .pointer("/status/containerStatuses")
                    .and_then(Value::as_array);
                if statuses.is_some_and(|s| s.iter().any(|c| c["ready"] == false)) {
                    "NotReady".into()
                } else {
                    phase.into()
                }
            }
            _ => phase.into(),
        };
    }
    let count = |p: &str| v.pointer(p).and_then(Value::as_u64).unwrap_or(0);
    match v["kind"].as_str() {
        Some("Node") => {
            let ready = if condition(v, "Ready") == Some("True") {
                "Ready"
            } else {
                "NotReady"
            };
            return if v.pointer("/spec/unschedulable") == Some(&json!(true)) {
                format!("{ready},SchedulingDisabled")
            } else {
                ready.into()
            };
        }
        Some("Job") => {
            return if condition(v, "Failed") == Some("True")
                || (count("/status/failed") > 0
                    && count("/status/active") == 0
                    && count("/status/succeeded") == 0)
            {
                "Failed".into()
            } else if condition(v, "Complete") == Some("True") {
                "Complete".into()
            } else if count("/status/active") > 0 {
                "Running".into()
            } else if count("/status/succeeded") > 0 {
                let wanted = v
                    .pointer("/spec/completions")
                    .and_then(Value::as_u64)
                    .unwrap_or(1);
                if count("/status/succeeded") >= wanted {
                    "Complete".into()
                } else {
                    "Incomplete".into()
                }
            } else {
                "Pending".into()
            };
        }
        Some("DaemonSet") => {
            return format!(
                "{} / {} ready",
                count("/status/numberReady"),
                count("/status/desiredNumberScheduled")
            );
        }
        Some("CronJob") => {
            return if v.pointer("/spec/suspend") == Some(&json!(true)) {
                "Suspended".into()
            } else {
                "Active".into()
            };
        }
        _ => {}
    }
    if condition(v, "Ready") == Some("True") {
        return "Ready".into();
    }
    if let Some(r) = v.pointer("/spec/replicas") {
        return format!(
            "{} / {} ready",
            v.pointer("/status/readyReplicas").unwrap_or(&json!(0)),
            r
        );
    }
    if v["kind"] == "Event" {
        return v["type"].as_str().unwrap_or("—").into();
    }
    "—".into()
}
/// Whether a status from [`status`] (or from Helm) means everything is as intended.
pub fn is_healthy(status: &str) -> bool {
    matches!(
        status,
        "Running"
            | "Ready"
            | "Active"
            | "deployed"
            | "Succeeded"
            | "Bound"
            | "Complete"
            | "Available"
            | "Normal"
    ) || status
        .strip_suffix(" ready")
        .and_then(|counts| counts.split_once(" / "))
        .is_some_and(|(have, want)| have == want)
}
/// A status that should be shown in red rather than amber.
pub fn is_failure(status: &str) -> bool {
    status.starts_with("NotReady")
        || matches!(
            status,
            "Failed"
                // Helm reports release states in lower case.
                | "failed"
                | "CrashLoopBackOff"
                | "ImagePullBackOff"
                | "ErrImagePull"
                | "CreateContainerConfigError"
                | "RunContainerError"
                | "Error"
                | "Warning"
        )
}
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
/// Namespace that node debug pods are created in (and cleaned up from).
pub const DEBUG_NAMESPACE: &str = "default";
/// Image used for node and ephemeral debug sessions.
pub const DEBUG_IMAGE: &str =
    "busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";
/// Whether `pod` has the shape kubectl gives the pod it creates for `kubectl debug node/<node>`:
/// `node-debugger-<node>-` and a five-character random suffix. Guards against deleting a pod
/// some other output line named.
pub fn is_node_debug_pod(node: &str, pod: &str) -> bool {
    pod.strip_prefix(&format!("node-debugger-{node}-"))
        .is_some_and(|suffix| {
            suffix.len() == 5
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}
/// The value after `flag` in a kubectl argument list, e.g. `--context`.
pub fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
}
/// Ephemeral-container shell, for pods whose own image has no shell.
pub fn ephemeral_shell_args(name: &str, container: &str) -> Vec<String> {
    let mut args = vec![
        "debug".into(),
        "-it".into(),
        name.into(),
        format!("--image={DEBUG_IMAGE}"),
    ];
    if !container.is_empty() && container != ALL_CONTAINERS {
        args.push(format!("--target={container}"));
    }
    args.extend(["--".into(), "sh".into()]);
    args
}
pub fn interactive_shell_args(resource: &str, name: &str, container: &str) -> Vec<String> {
    if resource == "nodes" {
        return vec![
            "debug".into(),
            format!("node/{name}"),
            "-it".into(),
            format!("--image={DEBUG_IMAGE}"),
            "--".into(),
            "chroot".into(),
            "/host".into(),
            "/bin/sh".into(),
        ];
    }
    let mut args = vec!["exec".into(), "-it".into(), name.into()];
    if !container.is_empty() && container != ALL_CONTAINERS {
        args.extend(["-c".into(), container.into()]);
    }
    args.extend(["--".into(), "/bin/sh".into()]);
    args
}
pub fn demo(resource: &str) -> Vec<Value> {
    let names: Vec<&str> = match resource {
        "pods" => vec![
            "api-gateway-7bc8d9-x4k2p",
            "catalog-service-68f9d-l8m3q",
            "checkout-worker-6dc7f-n2v8s",
            "redis-primary-0",
            "metrics-agent-7fx2n",
        ],
        "nodes" => vec!["worker-01", "worker-02", "control-plane"],
        "deployments" => vec!["api-gateway", "catalog-service", "checkout-worker"],
        "services" => vec!["api-gateway", "catalog-service", "redis-primary"],
        "namespaces" => vec!["default", "kube-system", "production"],
        _ => vec![],
    };
    let (kind, namespaced) = match resource {
        "pods" => ("Pod", true),
        "nodes" => ("Node", false),
        "deployments" => ("Deployment", true),
        "services" => ("Service", true),
        "namespaces" => ("Namespace", false),
        _ => ("Resource", true),
    };
    names
        .into_iter()
        .enumerate()
        .map(|(i, n)| {
            let mut v = json!({
                "apiVersion": "v1",
                "kind": kind,
                "metadata": {
                    "name": n,
                    "creationTimestamp": "2026-11-03T09:00:00Z",
                    "labels": {"app": n.split('-').next().unwrap_or(n)}
                }
            });
            if namespaced {
                v["metadata"]["namespace"] = json!("production");
            }
            match resource {
                "pods" => {
                    v["spec"] = json!({"containers":[{"name":"main","image":"example.invalid/sample:1.0","ports":[{"containerPort":8080}]}]});
                    v["status"] = json!({
                        "phase": if i == 2 { "Pending" } else { "Running" },
                        "containerStatuses": [{"name":"main","ready":i != 2,"restartCount":0}]
                    });
                }
                "deployments" => {
                    v["spec"] = json!({"replicas":3});
                    v["status"] = json!({"readyReplicas":3});
                }
                "nodes" => {
                    v["status"] = json!({"conditions":[{"type":"Ready","status":"True"}]});
                }
                "namespaces" => {
                    v["status"] = json!({"phase":"Active"});
                }
                _ => {}
            }
            v
        })
        .collect()
}
/// The same selector is sent as a kubectl flag or a Kubernetes list parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListSelector {
    Labels(String),
    Fields(String),
}
/// Which pods belong to a resource: the namespace to list in (empty for every namespace)
/// and the selector that narrows it.
#[derive(Debug, PartialEq)]
pub struct PodQuery {
    pub namespace: String,
    pub selector: Option<ListSelector>,
}
/// Kinds whose inspector lists the pods that belong to them.
pub fn has_pods(resource: &str) -> bool {
    [
        "namespaces",
        "nodes",
        "deployments",
        "statefulsets",
        "daemonsets",
        "replicasets",
        "jobs",
        "services",
    ]
    .contains(&resource)
}
/// The pods of `v`, a resource of kind `resource`: every pod in a namespace, the pods
/// scheduled on a node, or the pods a workload or service selects.
pub fn pod_query(resource: &str, v: &Value) -> Result<PodQuery, String> {
    let name = v["metadata"]["name"].as_str().unwrap_or_default();
    let own = v["metadata"]["namespace"].as_str().unwrap_or_default();
    let query = |namespace: &str, selector| PodQuery {
        namespace: namespace.to_owned(),
        selector: Some(selector),
    };
    match resource {
        "namespaces" => Ok(PodQuery {
            namespace: name.to_owned(),
            selector: None,
        }),
        "nodes" => Ok(query(
            "",
            ListSelector::Fields(format!("spec.nodeName={name}")),
        )),
        // A service selects with a plain label map; a missing or empty one selects nothing.
        "services" => match label_selector(&v["spec"]["selector"], &Value::Null) {
            Some(s) => Ok(query(own, ListSelector::Labels(s))),
            None => Err("This service has no pod selector, so no pods belong to it.".into()),
        },
        _ if has_pods(resource) => {
            let selector = &v["spec"]["selector"];
            match label_selector(&selector["matchLabels"], &selector["matchExpressions"]) {
                Some(s) => Ok(query(own, ListSelector::Labels(s))),
                None => Err("This resource has no pod selector.".into()),
            }
        }
        _ => Err("This kind of resource has no pods.".into()),
    }
}
/// A kubectl label selector from `matchLabels` and `matchExpressions`; None when both are
/// empty, since an empty selector would match every pod.
fn label_selector(labels: &Value, expressions: &Value) -> Option<String> {
    let mut terms: Vec<String> = labels
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some(format!("{k}={}", v.as_str()?)))
        .collect();
    for e in expressions.as_array().into_iter().flatten() {
        let key = e["key"].as_str()?;
        let values: Vec<&str> = e["values"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        terms.push(match e["operator"].as_str()? {
            "In" => format!("{key} in ({})", values.join(",")),
            "NotIn" => format!("{key} notin ({})", values.join(",")),
            "Exists" => key.to_owned(),
            "DoesNotExist" => format!("!{key}"),
            // An operator kubectl does not know would make the selector wrong, not narrower.
            _ => return None,
        });
    }
    (!terms.is_empty()).then(|| terms.join(","))
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    #[test]
    fn pods_of_a_namespace_node_workload_and_service() {
        let ns = json!({"metadata":{"name":"web"}});
        assert_eq!(
            pod_query("namespaces", &ns).unwrap(),
            PodQuery {
                namespace: "web".into(),
                selector: None
            }
        );
        let node = json!({"metadata":{"name":"worker-01"}});
        assert_eq!(
            pod_query("nodes", &node).unwrap(),
            PodQuery {
                namespace: String::new(),
                selector: Some(ListSelector::Fields("spec.nodeName=worker-01".into()))
            }
        );
        let deploy = json!({"metadata":{"name":"api","namespace":"web"},"spec":{"selector":{
        "matchLabels":{"app":"api"},
        "matchExpressions":[
            {"key":"tier","operator":"In","values":["a","b"]},
            {"key":"canary","operator":"DoesNotExist"}
        ]}}});
        assert_eq!(
            pod_query("deployments", &deploy).unwrap(),
            PodQuery {
                namespace: "web".into(),
                selector: Some(ListSelector::Labels("app=api,tier in (a,b),!canary".into()))
            }
        );
        let svc =
            json!({"metadata":{"name":"api","namespace":"web"},"spec":{"selector":{"app":"api"}}});
        assert_eq!(
            pod_query("services", &svc).unwrap().selector,
            Some(ListSelector::Labels("app=api".into()))
        );
    }
    #[test]
    fn an_empty_or_unknown_selector_lists_no_pods() {
        let headless = json!({"metadata":{"name":"ext","namespace":"web"},"spec":{}});
        assert!(pod_query("services", &headless).is_err());
        let empty = json!({"metadata":{"name":"x","namespace":"web"},"spec":{"selector":{}}});
        assert!(pod_query("deployments", &empty).is_err());
        let odd = json!({"metadata":{"name":"x","namespace":"web"},"spec":{"selector":{
            "matchExpressions":[{"key":"k","operator":"Gt","values":["1"]}]}}});
        assert!(pod_query("jobs", &odd).is_err());
        assert!(!has_pods("configmaps"));
        assert!(pod_query("configmaps", &empty).is_err());
    }
    /// The AWS session is process-global; serialize the tests that change it.
    pub(crate) static AWS_TEST_LOCK: Mutex<()> = Mutex::new(());
    #[test]
    fn a_region_scan_reports_denied_regions_and_keeps_the_rest() {
        let regions: Vec<String> = (1..=10).map(|n| format!("r{n}")).collect();
        let cancel = AtomicBool::new(false);
        let text = scan_regions(&regions, "123", &cancel, |region| match region {
            "r3" | "r9" => Err("AccessDeniedException: denied by SCP".into()),
            "r10" => Ok(vec!["main".into(), "dev".into()]),
            _ => Ok(vec![]),
        })
        .unwrap();
        let cloud = crate::cloud::Cloud::default();
        let clusters = cloud.parse(&text).unwrap();
        assert_eq!(clusters.len(), 2);
        assert!(clusters
            .iter()
            .all(|c| c.region == "r10" && c.account == "123"));
        assert_eq!(cloud.failed_regions(&text), ["r3", "r9"]);
        // Every region failing is an error: the first one seen, not an empty list.
        let all_failed = scan_regions(&regions[..2], "", &cancel, |_| Err("ExpiredToken".into()));
        assert_eq!(all_failed, Err("ExpiredToken".into()));
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            scan_regions(&regions, "", &cancel, |_| Ok(vec![])),
            Err("cancelled".into())
        );
    }
    #[test]
    fn session_credentials_are_filtered_and_can_be_cleared() {
        let _guard = AWS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_aws_session();
        assert!(set_aws_session("AWS_ACCESS_KEY_ID=example", "prod").is_err());
        set_aws_session("AWS_ACCESS_KEY_ID=example\nAWS_SECRET_ACCESS_KEY=test=value\nAWS_SESSION_TOKEN=token\nUNRELATED=ignored", "prod").unwrap();
        let mut command = Command::new("curl");
        aws_session_env().apply(&mut command);
        let env: Vec<_> = command.get_envs().collect();
        assert!(env
            .iter()
            .any(|(k, v)| *k == "AWS_SESSION_TOKEN" && *v == Some(std::ffi::OsStr::new("token"))));
        assert!(!env.iter().any(|(k, _)| *k == "UNRELATED"));
        clear_aws_session();
        assert_eq!(aws_session_state(), AwsState::None);
        assert_eq!(aws_session_profile(), "");
    }
    #[test]
    fn credentials_follow_the_profile_of_the_target_context() {
        let _guard = AWS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_aws_session();
        let profiles: std::collections::BTreeMap<String, String> = [
            ("prod-main".to_owned(), "prod".to_owned()),
            ("staging-main".to_owned(), "staging".to_owned()),
        ]
        .into();
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let kubectl = |context: &str| words(&["--context", context, "get", "pods"]);
        assert!(aws_env("kubectl", &kubectl("prod-main"), &profiles).is_empty());
        set_aws_session("AWS_ACCESS_KEY_ID=a\nAWS_SECRET_ACCESS_KEY=b", "prod").unwrap();
        assert_eq!(aws_session_profile(), "prod");
        assert!(!aws_env("kubectl", &kubectl("prod-main"), &profiles).is_empty());
        assert!(!aws_env(
            "kubectl",
            &words(&["--context=prod-main", "get"]),
            &profiles
        )
        .is_empty());
        assert!(!aws_env(
            "helm",
            &words(&["list", "--kube-context", "prod-main"]),
            &profiles
        )
        .is_empty());
        // Another profile's context, or one set up outside the app, keeps its own credentials.
        assert!(aws_env("kubectl", &kubectl("staging-main"), &profiles).is_empty());
        assert!(aws_env("kubectl", &kubectl("kind-dev"), &profiles).is_empty());
        assert!(aws_env("kubectl", &words(&["config", "view"]), &profiles).is_empty());
        assert!(aws_env("curl", &[], &profiles).is_empty());
        assert!(aws_env("aws", &words(&["sts", "get-caller-identity"]), &profiles).is_empty());
        assert!(!aws_session_env().is_empty());
        let mut command = Command::new("kubectl");
        aws_env("kubectl", &kubectl("prod-main"), &profiles).apply(&mut command);
        assert!(command
            .get_envs()
            .any(|(k, v)| k == "AWS_PROFILE" && v.is_none()));
        clear_aws_session();
    }
    #[test]
    fn expired_sessions_are_not_injected() {
        let _guard = AWS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_aws_session();
        assert_eq!(parse_utc("1970-01-02T00:00:00Z"), Some(86400));
        assert_eq!(parse_utc("2000-03-01T00:00:00+00:00"), Some(951868800));
        // The offset is applied: 02:00 at UTC+2 and 19:00 the evening before at UTC-5 are the same instant.
        assert_eq!(parse_utc("2000-03-01T02:00:00+02:00"), Some(951868800));
        assert_eq!(parse_utc("2000-02-29T19:00:00-05:00"), Some(951868800));
        assert_eq!(parse_utc("2000-03-01T00:00:00.250Z"), Some(951868800));
        let creds = "AWS_ACCESS_KEY_ID=a\nAWS_SECRET_ACCESS_KEY=b\n";
        set_aws_session(
            &format!("{creds}AWS_CREDENTIAL_EXPIRATION=2999-01-01T00:00:00Z"),
            "p",
        )
        .unwrap();
        // A session that expires while in use stays, but is no longer injected.
        set_aws_expiry(978307200);
        assert_eq!(aws_session_state(), AwsState::Expired);
        assert!(aws_session_env().is_empty());
        set_aws_session(
            &format!("{creds}AWS_CREDENTIAL_EXPIRATION=2999-01-01T00:00:00Z"),
            "p",
        )
        .unwrap();
        assert!(matches!(aws_session_state(), AwsState::Active(Some(_))));
        clear_aws_session();
    }
    #[test]
    fn expired_credentials_are_refused() {
        let _guard = AWS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_aws_session();
        let stale = "AWS_ACCESS_KEY_ID=a\nAWS_SECRET_ACCESS_KEY=b\nAWS_CREDENTIAL_EXPIRATION=2001-01-01T00:00:00Z";
        assert!(set_aws_session(stale, "p")
            .unwrap_err()
            .contains("already expired"));
        assert_eq!(aws_session_state(), AwsState::None);
    }
    #[test]
    fn original_log_query_branches() {
        assert_eq!(
            pod_log_args("p", "", false, false),
            ["logs", "p", "--tail=500"]
        );
        assert_eq!(
            pod_log_args("p", "web", true, true),
            [
                "logs",
                "p",
                "--tail=500",
                "-c",
                "web",
                "--previous",
                "--follow"
            ]
        );
        assert!(pod_log_args("p", ALL_CONTAINERS, false, false)
            .contains(&"--all-containers=true".into()));
    }
    #[test]
    fn container_names_include_init_containers() {
        let pod = json!({"spec":{"containers":[{"name":"a"}],"initContainers":[{"name":"i"}]}});
        assert_eq!(containers(&pod), ["a", "i"]);
        assert!(ephemeral_shell_args("p", "a").contains(&"--target=a".into()));
    }
    #[test]
    fn namespace_scope() {
        let a = resource_args("test", "/tmp/config", "All namespaces", "pods");
        assert!(a.contains(&"--all-namespaces".into()));
        assert!(!resource_args("test", "", "All namespaces", "nodes")
            .contains(&"--all-namespaces".into()));
        assert!(resource_args("test", "", "production", "pods")
            .windows(2)
            .any(|x| x == ["-n", "production"]));
    }
    #[test]
    fn node_and_pod_shell_commands() {
        assert_eq!(
            interactive_shell_args("nodes", "worker-01", "unused"),
            [
                "debug",
                "node/worker-01",
                "-it",
                format!("--image={DEBUG_IMAGE}").as_str(),
                "--",
                "chroot",
                "/host",
                "/bin/sh"
            ]
        );
        assert_eq!(
            interactive_shell_args("pods", "api", "sidecar"),
            ["exec", "-it", "api", "-c", "sidecar", "--", "/bin/sh"]
        );
        assert!(!interactive_shell_args("pods", "api", "").contains(&"-c".into()));
    }
    #[test]
    fn secrets_are_redacted_everywhere() {
        let mut v = json!({"data":{"k":"c2VjcmV0"},"metadata":{"annotations":{
            "kubectl.kubernetes.io/last-applied-configuration":"{\"data\":{\"k\":\"c2VjcmV0\"}}","keep":"x"}}});
        redact_secret(&mut v);
        assert!(!v.to_string().contains("c2VjcmV0"));
        assert_eq!(v["metadata"]["annotations"]["keep"], "x");
    }
    #[test]
    fn confirmation_scope_comes_from_the_real_arguments() {
        let a = kube_args("prod", "", "kube-system");
        assert_eq!(
            scope_of(&a),
            Scope {
                context: "prod".into(),
                namespace: "kube-system".into(),
                kubeconfig: String::new()
            }
        );
        let all = resource_args("prod", "", ALL_NAMESPACES, "pods");
        assert_eq!(scope_of(&all).namespace, "all namespaces");
    }
    #[test]
    fn confirmation_scope_uses_the_effective_last_flag() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let spoofed = args(&[
            "--context",
            "app",
            "get",
            "pods",
            "--context=prod",
            "--namespace=other",
        ]);
        assert_eq!(scope_of(&spoofed).context, "prod");
        assert_eq!(scope_of(&spoofed).namespace, "other");
        let short = args(&["-n", "a", "-n", "b"]);
        assert_eq!(scope_of(&short).namespace, "b");
        let attached = args(&["-nkube-system"]);
        assert_eq!(scope_of(&attached).namespace, "kube-system");
        let both = args(&["-n", "a", "-A"]);
        assert_eq!(scope_of(&both).namespace, "all namespaces");
        let kubeconfig = args(&["--kubeconfig=/tmp/a", "--kubeconfig", "/tmp/b"]);
        assert_eq!(scope_of(&kubeconfig).kubeconfig, "/tmp/b");
    }
    #[test]
    fn shell_tokens_cannot_retarget_the_command() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            target_flag(&args(&["get", "pods", "--context=prod"])),
            Some("--context=prod")
        );
        assert_eq!(
            target_flag(&args(&["get", "pods", "-nother"])),
            Some("-nother")
        );
        assert!(target_flag(&args(&["get", "pods", "-l", "app=web"])).is_none());
        for flag in [
            "-Ao",
            "-Rn",
            "-wnprod",
            "--server=x",
            "--cluster",
            "--user=u",
            "-s",
        ] {
            assert_eq!(target_flag(&args(&["get", flag])), Some(flag), "{flag}");
        }
        assert!(target_flag(&args(&["get", "pods", "-o", "wide", "-lA"])).is_none());
        // Arguments after `--` belong to the command `exec` runs, not to kubectl.
        for command in [
            &["exec", "api", "--", "head", "-n", "50", "/var/log/app.log"][..],
            &["exec", "api", "--", "grep", "-A", "3", "ERROR", "f"],
            &["exec", "api", "--", "find", "/", "-name", "x"],
            &["exec", "api", "--", "curl", "-s", "--user=a", "http://x"],
        ] {
            assert!(target_flag(&args(command)).is_none(), "{command:?}");
        }
        assert_eq!(
            target_flag(&args(&["exec", "-nprod", "api", "--", "ls"])),
            Some("-nprod")
        );
        let scope = scope_of(&args(&[
            "-n",
            "web",
            "exec",
            "api",
            "--",
            "head",
            "-n",
            "50",
            "--context=x",
        ]));
        assert_eq!(
            (scope.namespace.as_str(), scope.context.as_str()),
            ("web", "(kubeconfig current context)")
        );
    }
    #[test]
    fn grouped_short_flags_set_the_confirmation_scope() {
        let scope = |a: &[&str]| {
            let list: Vec<String> = a.iter().map(|s| s.to_string()).collect();
            scope_of(&list).namespace
        };
        assert_eq!(scope(&["get", "pods", "-Ao", "wide"]), "all namespaces");
        assert_eq!(scope(&["-n", "a", "get", "-RA"]), "all namespaces");
        assert_eq!(
            scope(&["delete", "pod", "web-0", "-Rn", "kube-system"]),
            "kube-system"
        );
        assert_eq!(scope(&["-n", "a", "get", "-wnprod"]), "prod");
        assert_eq!(scope(&["get", "pods", "-lA"]), "(context default)");
    }
    #[test]
    fn secret_payloads_are_removed_from_lists() {
        let mut v = json!({"metadata":{"name":"s","annotations":{
            "kubectl.kubernetes.io/last-applied-configuration":"{\"data\":{\"k\":\"c2VjcmV0\"}}",
            "keep":"x"}},"data":{"k":"c2VjcmV0"},"stringData":{"x":"y"}});
        strip_secret_payloads(&mut v);
        assert!(v.get("data").is_none() && v.get("stringData").is_none());
        assert_eq!(v["metadata"]["name"], "s");
        assert_eq!(v["metadata"]["annotations"]["keep"], "x");
        assert!(!v.to_string().contains("c2VjcmV0"));
    }
    #[test]
    fn forward_links_use_https_for_443() {
        assert_eq!(forward_address(8080, 80), "http://localhost:8080");
        assert_eq!(forward_address(8443, 443), "https://localhost:8443");
    }
    #[test]
    fn paths_expand_a_leading_tilde() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(
            expand_path("~/.kube/config"),
            format!("{home}/.kube/config")
        );
        assert_eq!(expand_path(" /tmp/x "), "/tmp/x");
        assert_eq!(expand_path("relative/path"), "relative/path");
    }
    #[test]
    fn demo_data_models_cluster_scoped_objects_correctly() {
        let node = demo("nodes").remove(0);
        assert_eq!(node["kind"], "Node");
        assert!(node["metadata"].get("namespace").is_none());
        assert_eq!(status(&node), "Ready");
        let namespace = demo("namespaces").remove(0);
        assert_eq!(namespace["kind"], "Namespace");
        assert!(namespace["metadata"].get("namespace").is_none());
        let deployment = demo("deployments").remove(0);
        assert_eq!(status(&deployment), "3 / 3 ready");
    }
    #[test]
    fn shell_containers_exclude_init_containers() {
        let pod = json!({"spec":{"containers":[{"name":"a"}],"initContainers":[{"name":"i"}]}});
        assert_eq!(shell_containers(&pod), ["a"]);
    }
    #[test]
    fn non_utf8_output_is_not_truncated() {
        let cancel = AtomicBool::new(false);
        let out = run_config(
            "/bin/sh",
            &["-c".into(), "printf 'ok\\377done\\n'".into()],
            None,
            &cancel,
            &AwsEnv::default(),
        )
        .unwrap();
        assert!(out.contains("ok") && out.contains("done"), "{out:?}");
        assert!(out.contains('\u{fffd}'));
    }
    #[test]
    fn terminal_quoting() {
        assert_eq!(shell_quote("a'b; touch x"), "'a'\\''b; touch x'");
    }
    #[test]
    fn pod_phase() {
        assert_eq!(status(&json!({"status":{"phase":"Pending"}})), "Pending");
    }
    #[test]
    fn status_reflects_real_health() {
        let pod = |extra: Value| {
            let mut p = json!({"kind":"Pod","status":{"phase":"Running"}});
            p["status"]["containerStatuses"] = extra;
            p
        };
        let crash = pod(json!([{"state":{"waiting":{"reason":"CrashLoopBackOff"}}}]));
        assert_eq!(status(&crash), "CrashLoopBackOff");
        assert!(!is_healthy(&status(&crash)));
        assert_eq!(status(&pod(json!([{"state":{"running":{}}}]))), "Running");
        assert_eq!(
            status(&pod(json!([{"ready":false,"state":{"running":{}}}]))),
            "NotReady"
        );
        let dying =
            json!({"kind":"Pod","metadata":{"deletionTimestamp":"t"},"status":{"phase":"Running"}});
        assert_eq!(status(&dying), "Terminating");
        let node = |ready: &str, cordoned: bool| {
            json!({"kind":"Node","spec":{"unschedulable":cordoned},
                   "status":{"conditions":[{"type":"Ready","status":ready}]}})
        };
        assert_eq!(status(&node("True", false)), "Ready");
        assert_eq!(status(&node("False", false)), "NotReady");
        assert_eq!(status(&node("True", true)), "Ready,SchedulingDisabled");
        assert!(is_healthy("Ready") && !is_healthy("NotReady"));
        assert!(is_failure("CrashLoopBackOff") && is_failure("NotReady"));
        assert!(!is_failure("2 / 3 ready"));
        assert!(is_healthy("Normal") && is_failure("Warning"));
        let job = |kind: &str| json!({"kind":"Job","status":{"conditions":[{"type":kind,"status":"True"}]}});
        assert_eq!(status(&job("Failed")), "Failed");
        assert_eq!(status(&job("Complete")), "Complete");
        assert_eq!(
            status(&json!({"kind":"Job","status":{"active":1}})),
            "Running"
        );
        assert_eq!(
            status(&json!({"kind":"Job","status":{"succeeded":1}})),
            "Complete"
        );
        assert_eq!(
            status(&json!({"kind":"Job","status":{"failed":1}})),
            "Failed"
        );
        assert_eq!(
            status(&json!({"kind":"Job","spec":{"completions":3},"status":{"succeeded":1}})),
            "Incomplete"
        );
        assert!(!is_healthy("Incomplete"));
        assert_eq!(
            status(&json!({"kind":"CronJob","spec":{"suspend":true}})),
            "Suspended"
        );
        assert_eq!(status(&json!({"kind":"Secret","type":"Opaque"})), "—");
        assert_eq!(status(&json!({"kind":"Event","type":"Warning"})), "Warning");
        let ds = json!({"kind":"DaemonSet","status":{"numberReady":2,"desiredNumberScheduled":3}});
        assert_eq!(status(&ds), "2 / 3 ready");
        assert!(!is_healthy("2 / 3 ready") && is_healthy("3 / 3 ready"));
        let deployment = json!({"spec":{"replicas":3},"status":{"readyReplicas":3}});
        assert!(is_healthy(&status(&deployment)));
    }
    #[test]
    fn request_timeout_only_on_quick_reads() {
        assert!(!kube_args("c", "", "ns").contains(&REQUEST_TIMEOUT.into()));
        assert!(kube_read_args("c", "", "ns").contains(&REQUEST_TIMEOUT.into()));
        assert!(resource_args("c", "", "ns", "pods").contains(&REQUEST_TIMEOUT.into()));
        // Streams are built from kube_args plus these, so they must not carry the cut-off.
        assert!(!pod_log_args("p", "", false, true).contains(&REQUEST_TIMEOUT.into()));
    }
    #[test]
    fn helm_list_shows_every_release() {
        let a = helm_list_args("c", "", ALL_NAMESPACES);
        assert!(a.contains(&"--all".into()) && a.contains(&"--all-namespaces".into()));
        let max = a.iter().position(|x| x == "--max").unwrap();
        assert_eq!(a[max + 1], "0");
        assert_eq!(subcommand(&a), Some("list"));
        assert!(helm_list_args("c", "", "web").ends_with(&["-n".into(), "web".into()]));
    }
    #[test]
    fn helm_statuses_are_coloured_by_state() {
        assert!(is_healthy("deployed"));
        assert!(is_failure("failed") && !is_healthy("failed"));
        // Releases in progress (or stuck) are amber: neither healthy nor failed.
        for s in [
            "pending-install",
            "pending-upgrade",
            "pending-rollback",
            "uninstalling",
        ] {
            assert!(!is_healthy(s) && !is_failure(s), "{s}");
        }
    }
    #[test]
    fn timeouts_fit_the_tool() {
        let helm = |first: &str| vec![first.to_owned(), "--kube-context".into(), "c".into()];
        // kubectl calls as the app builds them: global flags first, then the subcommand.
        let kubectl = |sub: &[&str]| {
            let mut a = kube_args("diff", "~/.kube/config", "diff");
            a.extend(sub.iter().map(|s| s.to_string()));
            a
        };
        assert_eq!(timeout_for("helm", &helm("upgrade")), 600);
        assert_eq!(timeout_for("helm", &helm("list")), TIMEOUT);
        assert_eq!(timeout_for("kubectl", &kubectl(&["get", "pods"])), TIMEOUT);
        assert_eq!(timeout_for("kubectl", &kubectl(&["apply", "-f", "-"])), 300);
        assert_eq!(timeout_for("kubectl", &kubectl(&["diff", "-f", "-"])), 300);
        let mut read = kube_read_args("c", "", "ns");
        read.extend([
            "apply".into(),
            "-f".into(),
            "-".into(),
            "--dry-run=server".into(),
        ]);
        assert_eq!(timeout_for("kubectl", &read), 300);
    }
    #[test]
    fn only_kubectl_diff_treats_exit_one_as_success() {
        let kubectl = |sub: &[&str]| {
            let mut a = kube_args("diff", "", "diff");
            a.extend(sub.iter().map(|s| s.to_string()));
            a
        };
        assert!(found_differences(
            "kubectl",
            &kubectl(&["diff", "-f", "-"]),
            Some(1)
        ));
        assert!(!found_differences(
            "kubectl",
            &kubectl(&["diff", "-f", "-"]),
            Some(2)
        ));
        // A namespace, context or resource named diff is not kubectl diff.
        assert!(!found_differences(
            "kubectl",
            &kubectl(&["delete", "pod", "diff"]),
            Some(1)
        ));
        assert!(!found_differences(
            "kubectl",
            &kubectl(&["get", "pods"]),
            Some(1)
        ));
        assert!(!found_differences(
            "helm",
            &["uninstall".into(), "diff".into()],
            Some(1)
        ));
    }
    #[test]
    fn changes_keep_their_warnings() {
        let mut apply = kube_args("c", "", "ns");
        apply.extend(["apply".into(), "-f".into(), "-".into()]);
        assert!(mutates(&apply));
        assert!(!mutates(&resource_args("c", "", "ns", "pods")));
        assert!(mutates(&["upgrade".into(), "r".into(), "chart".into()]));
        assert!(!mutates(&["list".into()]));
    }
    // More than a pipe can buffer, so a child that ignores stdin blocks write_all.
    fn command_stdin(script: &str, cancel: &AtomicBool, timeout: u64) -> Result<String, String> {
        run_command(
            Command::new("/bin/sh"),
            "sh",
            &["-c".into(), script.into()],
            Some("x".repeat(1024 * 1024)),
            cancel,
            Some(timeout),
        )
    }

    #[test]
    fn command_stdin_timeout_includes_blocked_writes() {
        let start = Instant::now();
        let error = command_stdin("exec sleep 4", &AtomicBool::new(false), 1).unwrap_err();
        assert!(error.contains("did not finish within"), "{error}");
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn command_stdin_stops_feeding_an_inherited_pipe_after_child_exit() {
        // Preserve the read end across the shell's background stdin redirection.
        let error = command_stdin(
            "exec 3<&0; (sleep 1; cat <&3 >/dev/null) & exit 0",
            &AtomicBool::new(false),
            4,
        )
        .unwrap_err();
        assert!(error.contains("stdin"), "{error}");
    }

    #[test]
    fn command_stdin_deadline_also_bounds_inherited_output_pipes() {
        let start = Instant::now();
        let error = command_stdin(
            "cat >/dev/null; sleep 4 & exit 0",
            &AtomicBool::new(false),
            1,
        )
        .unwrap_err();
        assert!(error.contains("did not finish within"), "{error}");
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn command_stdin_cancellation_interrupts_blocked_writes() {
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(150));
                cancel.store(true, Ordering::Relaxed);
            });
            assert_eq!(
                command_stdin("exec sleep 4", &cancel, 10).unwrap_err(),
                "cancelled"
            );
        });
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn command_stdin_rejects_partial_input_and_preserves_child_errors() {
        let cancel = AtomicBool::new(false);
        let error = command_stdin("exit 0", &cancel, 5).unwrap_err();
        assert!(error.contains("stdin"), "{error}");
        let error = command_stdin("echo 'invalid manifest' >&2; exit 2", &cancel, 5).unwrap_err();
        assert!(error.contains("invalid manifest"), "{error}");
    }

    #[test]
    fn command_stdin_delivers_large_input_and_eof() {
        let output = command_stdin("exec cat", &AtomicBool::new(false), 5).unwrap();
        assert_eq!(output.len(), 1024 * 1024);
        assert!(output.bytes().all(|b| b == b'x'));
    }

    #[test]
    fn stop_terminates_a_child_promptly() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 30"])
            .process_group(0)
            .spawn()
            .unwrap();
        let started = Instant::now();
        stop(&mut child);
        assert!(started.elapsed() < Duration::from_secs(4));
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    }
    #[test]
    fn signal_group_stops_a_group_and_ignores_reaped_children() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & wait"])
            .process_group(0)
            .spawn()
            .unwrap();
        signal_group(&mut child, libc::SIGTERM);
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
        // Reaped: the pid may now belong to someone else, so this must not signal anything.
        signal_group(&mut child, libc::SIGKILL);
    }
}

#[cfg(test)]
mod watchdog_tests {
    use super::*;
    /// Drains `stream` until it ends (or 5 s pass) and returns everything it printed.
    fn drain_to_end(stream: &mut Stream) -> (String, bool) {
        let mut out = String::new();
        for _ in 0..250 {
            if stream.drain_final(&mut out, 1 << 20).1 {
                return (out, true);
            }
            thread::sleep(Duration::from_millis(20));
        }
        (out, false)
    }
    #[test]
    fn task_streams_end_like_processes() {
        let ctx = eframe::egui::Context::default();
        let mut ok = Stream::task(&ctx, |_, emit| {
            emit("one\n".into());
            emit("two".into());
            Ok(())
        });
        assert_eq!(drain_to_end(&mut ok), ("one\ntwo".into(), true));
        assert!(!ok.running());
        // A failure becomes the last line, where kubectl's stderr would be.
        let mut failed = Stream::task(&ctx, |_, emit| {
            emit("one\n".into());
            Err("Error from server (NotFound): pods \"x\" not found\n".into())
        });
        let (out, ended) = drain_to_end(&mut failed);
        assert!(ended);
        assert_eq!(
            out,
            "one\nError from server (NotFound): pods \"x\" not found\n"
        );
        assert!(failed.tail().contains("NotFound"));
    }
    #[test]
    fn dropping_a_task_stream_tells_the_task_to_stop() {
        let ctx = eframe::egui::Context::default();
        let (seen_tx, seen) = mpsc::channel();
        let mut stream = Stream::task(&ctx, move |cancel, emit| {
            emit("started\n".into());
            while !cancel.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(10));
            }
            seen_tx.send(()).unwrap();
            Err("cancelled".into())
        });
        let mut out = String::new();
        for _ in 0..250 {
            stream.drain_into(&mut out, 1024);
            if !out.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(out, "started\n");
        assert!(stream.running());
        drop(stream);
        seen.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    #[test]
    fn guarded_stream_runs_program_and_stops_on_drop() {
        let ctx = eframe::egui::Context::default();
        let mut stream = Stream::start(
            "/bin/sh",
            vec!["-c".into(), "echo hi; sleep 30".into()],
            &ctx,
            true,
            &AwsEnv::default(),
        )
        .unwrap();
        let mut out = String::new();
        for _ in 0..100 {
            stream.drain_into(&mut out, 1024);
            if out.contains("hi") {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(out.contains("hi") && stream.running());
        drop(stream);
    }
    #[test]
    fn a_finished_stream_keeps_its_last_lines() {
        // More lines than the channel holds, so the readers are still busy after exit.
        let ctx = eframe::egui::Context::default();
        let mut stream = Stream::start(
            "/bin/sh",
            vec![
                "-c".into(),
                "i=0; while [ $i -lt 5000 ]; do echo line$i; i=$((i+1)); done; echo last >&2"
                    .into(),
            ],
            &ctx,
            false,
            &AwsEnv::default(),
        )
        .unwrap();
        while stream.running() {
            thread::sleep(Duration::from_millis(5));
        }
        let mut out = String::new();
        for _ in 0..1000 {
            let (_, ended) = stream.drain_final(&mut out, 1 << 20);
            if ended {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(out.contains("line4999\n"), "lost the end of stdout");
        assert!(out.contains("last\n"), "lost the end of stderr");
        assert_eq!(out.lines().count(), 5001);
    }
    #[test]
    fn output_is_capped_and_reports_truncation() {
        let ctx = eframe::egui::Context::default();
        let stream = Stream::start(
            "/bin/sh",
            vec![
                "-c".into(),
                "i=0; while [ $i -lt 200 ]; do echo 0123456789; i=$((i+1)); done".into(),
            ],
            &ctx,
            false,
            &AwsEnv::default(),
        )
        .unwrap();
        let mut out = String::new();
        let mut truncated = false;
        for _ in 0..100 {
            truncated |= stream.drain_into(&mut out, 32);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(truncated);
        assert!(out.len() <= 32, "{}", out.len());
        drop(stream);
    }
}
