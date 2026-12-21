//! `kubectl` and `helm`: finding them, and downloading them when the Mac has none.
//!
//! Downloads go to the app's own folder, which sits at the end of `PATH`, so a tool the
//! user installed themselves always wins. Every download is checked against the SHA-256
//! the vendor publishes next to it.
use crate::backend::{run_config_with_timeout, AwsEnv};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Tools the app can fetch for itself.
pub const TOOLS: [&str; 2] = ["kubectl", "helm"];
/// Large downloads on slow links need longer than the usual command limit.
const DOWNLOAD_SECONDS: u64 = 600;

/// `~/Library/Application Support/pesto/bin`.
pub fn tools_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join("Library/Application Support/pesto/bin"))
}
/// Paths chosen in Settings, by tool name. A chosen path replaces the `PATH` lookup.
static CHOSEN: std::sync::Mutex<Vec<(String, PathBuf)>> = std::sync::Mutex::new(Vec::new());
/// Uses `path` for the tool `name` from now on; an empty path goes back to `PATH`.
pub fn choose(name: &str, path: &str) {
    let mut chosen = CHOSEN.lock().unwrap_or_else(|e| e.into_inner());
    chosen.retain(|(n, _)| n != name);
    if !path.is_empty() {
        chosen.push((name.into(), path.into()));
    }
}
pub fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
/// The tool to run: the path chosen in Settings if there is one (and nothing when it is
/// not an executable, so it shows as missing), else the first `name` on `PATH`.
pub fn find(name: &str) -> Option<PathBuf> {
    let chosen = CHOSEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, path)| path.clone());
    match chosen {
        Some(path) => executable(&path).then_some(path),
        None => on_path(name),
    }
}
/// First executable called `name` on `PATH`.
pub fn on_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(name))
        .find(|path| executable(path))
}
/// Where one tool was found, if anywhere.
pub struct ToolStatus {
    pub name: &'static str,
    pub path: Option<PathBuf>,
}
impl ToolStatus {
    /// The app downloaded it, as opposed to the user installing it.
    pub fn downloaded(&self) -> bool {
        match (&self.path, tools_dir()) {
            (Some(path), Some(dir)) => path.starts_with(dir),
            _ => false,
        }
    }
}
/// Every tool the app uses, with where it was found.
pub fn status() -> Vec<ToolStatus> {
    TOOLS
        .iter()
        .map(|&name| ToolStatus {
            name,
            path: find(name),
        })
        .collect()
}
/// Top bar text for the tools, and whether it is good news.
pub fn summary(tools: &[ToolStatus]) -> (String, bool) {
    let missing: Vec<&str> = tools
        .iter()
        .filter(|t| t.path.is_none())
        .map(|t| t.name)
        .collect();
    if !missing.is_empty() {
        (format!("Missing: {}", missing.join(", ")), false)
    } else if tools.iter().any(ToolStatus::downloaded) {
        ("Tools installed by Pesto".into(), true)
    } else {
        ("All tools present".into(), true)
    }
}
/// The tools that cannot be found right now.
pub fn missing() -> Vec<&'static str> {
    TOOLS
        .into_iter()
        .filter(|tool| find(tool).is_none())
        .collect()
}

/// The vendors' name for this machine's chip.
fn arch(rust_arch: &str) -> Option<&'static str> {
    match rust_arch {
        "aarch64" => Some("arm64"),
        "x86_64" => Some("amd64"),
        _ => None,
    }
}
/// A release tag such as `v1.34.1`. It ends up in a URL, so nothing else is let through.
fn release_tag(text: &str) -> Result<String, String> {
    let tag = text.trim();
    let plain = tag
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    if tag.starts_with('v') && tag.len() < 32 && plain {
        Ok(tag.to_owned())
    } else {
        Err(format!("Unexpected version answer: {tag:?}"))
    }
}
/// The hash in a `.sha256` file, which holds either only the hash or `hash  filename`.
fn published_hash(text: &str) -> Result<String, String> {
    let hash = text.split_whitespace().next().unwrap_or("");
    if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(hash.to_ascii_lowercase())
    } else {
        Err("The published checksum is not a SHA-256 hash".into())
    }
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|w| (*w).to_owned()).collect()
}
// The system tools, never ones found earlier in PATH: what they download and check is
// installed as kubectl and helm.
const CURL: &str = "/usr/bin/curl";
const SHASUM: &str = "/usr/bin/shasum";
const TAR: &str = "/usr/bin/tar";

/// Arguments for every download: `-q` first so ~/.curlrc is ignored, HTTPS only, also
/// after redirects.
fn curl_args(args: &[&str]) -> Vec<String> {
    let mut all = words(&[
        "-q",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
    ]);
    all.extend(words(args));
    all
}
fn curl(args: &[&str], cancel: &AtomicBool) -> Result<String, String> {
    let all = curl_args(args);
    run_config_with_timeout(
        CURL,
        &all,
        None,
        cancel,
        Some(DOWNLOAD_SECONDS),
        &AwsEnv::default(),
    )
}
fn download(url: &str, to: &Path, cancel: &AtomicBool) -> Result<(), String> {
    curl(&["--output", &to.to_string_lossy(), url], cancel).map(drop)
}
/// Fails unless `file` has the SHA-256 the vendor published at `hash_url`.
fn verify(file: &Path, hash_url: &str, cancel: &AtomicBool) -> Result<(), String> {
    let expected = published_hash(&curl(&[hash_url], cancel)?)?;
    let output = run_config_with_timeout(
        SHASUM,
        &words(&["-a", "256", &file.to_string_lossy()]),
        None,
        cancel,
        None,
        &AwsEnv::default(),
    )?;
    let actual = output.split_whitespace().next().unwrap_or("");
    if actual.eq_ignore_ascii_case(&expected) {
        Ok(())
    } else {
        Err("The download does not match its published checksum, so it was discarded".into())
    }
}
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("Cannot make {} executable: {e}", path.display()))
}
fn stop_if(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

/// The newest stable kubectl, or the newest patch of one minor version (`stable-1.31.txt`).
fn kubectl_release(minor: Option<(u32, u32)>, cancel: &AtomicBool) -> Result<String, String> {
    let url = match minor {
        Some((major, minor)) => format!("https://dl.k8s.io/release/stable-{major}.{minor}.txt"),
        None => "https://dl.k8s.io/release/stable.txt".into(),
    };
    release_tag(&curl(&[&url], cancel)?)
}
fn helm_release(cancel: &AtomicBool) -> Result<String, String> {
    release_tag(&curl(&["https://get.helm.sh/helm-latest-version"], cancel)?)
}
/// The newest stable release of `tool`.
fn latest_release(tool: &str, cancel: &AtomicBool) -> Result<String, String> {
    match tool {
        "kubectl" => kubectl_release(None, cancel),
        _ => helm_release(cancel),
    }
}
fn install(
    tool: &str,
    dir: &Path,
    arch: &str,
    tag: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    match tool {
        "kubectl" => install_kubectl(dir, arch, tag, cancel),
        _ => install_helm(dir, arch, tag, cancel),
    }
}
fn install_kubectl(dir: &Path, arch: &str, tag: &str, cancel: &AtomicBool) -> Result<(), String> {
    let url = format!("https://dl.k8s.io/release/{tag}/bin/darwin/{arch}/kubectl");
    let part = dir.join(".kubectl.part");
    download(&url, &part, cancel)?;
    verify(&part, &format!("{url}.sha256"), cancel)?;
    make_executable(&part)?;
    std::fs::rename(&part, dir.join("kubectl")).map_err(|e| format!("Cannot install kubectl: {e}"))
}
fn install_helm(dir: &Path, arch: &str, tag: &str, cancel: &AtomicBool) -> Result<(), String> {
    let archive_url = format!("https://get.helm.sh/helm-{tag}-darwin-{arch}.tar.gz");
    let archive = dir.join(".helm.tar.gz");
    let unpacked = dir.join(".helm-unpacked");
    let result = (|| {
        download(&archive_url, &archive, cancel)?;
        verify(&archive, &format!("{archive_url}.sha256sum"), cancel)?;
        let _ = std::fs::remove_dir_all(&unpacked);
        std::fs::create_dir_all(&unpacked).map_err(|e| format!("Cannot unpack helm: {e}"))?;
        run_config_with_timeout(
            TAR,
            &words(&[
                "-xzf",
                &archive.to_string_lossy(),
                "-C",
                &unpacked.to_string_lossy(),
            ]),
            None,
            cancel,
            None,
            &AwsEnv::default(),
        )?;
        let binary = unpacked.join(format!("darwin-{arch}/helm"));
        make_executable(&binary)?;
        std::fs::rename(&binary, dir.join("helm")).map_err(|e| format!("Cannot install helm: {e}"))
    })();
    let _ = std::fs::remove_file(&archive);
    let _ = std::fs::remove_dir_all(&unpacked);
    result
}
/// How to install `tool` without the app, for when the download cannot get through.
fn manual_install(tool: &str) -> &'static str {
    match tool {
        "kubectl" => "brew install kubectl, or see https://kubernetes.io/docs/tasks/tools/install-kubectl-macos/",
        _ => "brew install helm, or see https://helm.sh/docs/intro/install/",
    }
}
/// A failed download, with how to install the tool by hand unless the user cancelled.
fn failure_message(tool: &str, error: &str) -> String {
    let error = error.trim();
    if error.eq_ignore_ascii_case("cancelled") {
        return format!("{tool}: {error}");
    }
    format!(
        "{tool}: {error}. If this network is offline or needs a proxy, install it yourself: {}",
        manual_install(tool)
    )
}
/// This Mac's chip in the vendors' words, and the download folder, created if needed.
fn prepare_download() -> Result<(&'static str, PathBuf), String> {
    let arch = arch(std::env::consts::ARCH)
        .ok_or("This Mac's processor is not supported by the tool downloader")?;
    let dir = tools_dir().ok_or("Cannot find your home folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    Ok((arch, dir))
}
/// Downloads every tool that is missing; the answer names what was installed.
pub fn install_missing(cancel: &AtomicBool) -> Result<String, String> {
    let (arch, dir) = prepare_download()?;
    let mut installed = vec![];
    for tool in missing() {
        stop_if(cancel)?;
        latest_release(tool, cancel)
            .and_then(|tag| install(tool, &dir, arch, &tag, cancel))
            .map_err(|e| failure_message(tool, &e))?;
        installed.push(tool);
    }
    Ok(if installed.is_empty() {
        "Nothing to install".into()
    } else {
        format!("Installed {}", installed.join(" and "))
    })
}

/// What a download replaces Pesto's copy of a tool with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    /// The newest stable release.
    Latest,
    /// The newest patch of one minor version, for kubectl to match a cluster.
    Minor(u32, u32),
}
/// Replaces the copy of `tool` in Pesto's own folder. It refuses a tool the user installed
/// themselves, which Pesto never touches: a download there would not be the one that runs.
pub fn replace(tool: &str, wanted: Wanted, cancel: &AtomicBool) -> Result<String, String> {
    if !TOOLS.contains(&tool) {
        return Err(format!("Pesto does not download {tool}"));
    }
    let current = status().into_iter().find(|t| t.name == tool);
    if current.is_some_and(|t| t.path.is_some() && !t.downloaded()) {
        return Err(format!(
            "{tool} was installed outside Pesto, so Pesto leaves it alone; update it the way you installed it"
        ));
    }
    let (arch, dir) = prepare_download()?;
    let tag = match wanted {
        Wanted::Latest => latest_release(tool, cancel),
        Wanted::Minor(major, minor) if tool == "kubectl" => {
            kubectl_release(Some((major, minor)), cancel)
        }
        Wanted::Minor(..) => Err(format!("Only kubectl is matched to a cluster, not {tool}")),
    }
    .map_err(|e| failure_message(tool, &e))?;
    stop_if(cancel)?;
    install(tool, &dir, arch, &tag, cancel).map_err(|e| failure_message(tool, &e))?;
    Ok(format!("Installed {tool} {tag}"))
}

/// `(major, minor, patch)` of a version such as `v1.34.1` or `v3.19.0-rc.1`; a missing patch
/// counts as 0. Anything after the numbers (pre-release, `+build`, `-eks-…`) is ignored.
pub fn version_numbers(version: &str) -> Option<(u32, u32, u32)> {
    let version = version.trim().trim_start_matches('v');
    let mut parts = version.splitn(3, '.');
    let number = |part: Option<&str>| -> Option<u32> {
        let digits: String = part?.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let major = number(parts.next())?;
    let minor = number(parts.next())?;
    let patch = number(parts.next()).unwrap_or(0);
    Some((major, minor, patch))
}
/// Whether `latest` is a newer release than `installed`.
pub fn is_newer(latest: &str, installed: &str) -> bool {
    matches!(
        (version_numbers(latest), version_numbers(installed)),
        (Some(l), Some(i)) if l > i
    )
}
/// How many minor versions kubectl is ahead of (positive) or behind (negative) the cluster,
/// or nothing when either version cannot be read or the majors differ.
pub fn minor_skew(kubectl: &str, server: &str) -> Option<i64> {
    let (client_major, client_minor, _) = version_numbers(kubectl)?;
    let (server_major, server_minor, _) = version_numbers(server)?;
    (client_major == server_major).then(|| i64::from(client_minor) - i64::from(server_minor))
}
/// Kubernetes supports kubectl within one minor version of the API server, either side.
pub const SUPPORTED_SKEW: i64 = 1;
/// `gitVersion` of `clientVersion` or `serverVersion` in `kubectl version -o json`.
fn git_version(json: &str, which: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let version = value.get(which)?.get("gitVersion")?.as_str()?;
    version_numbers(version).map(|_| version.to_owned())
}
/// The first line of `helm version --template {{.Version}}`, if it is a version.
fn helm_version(output: &str) -> Option<String> {
    let version = output.lines().next()?.trim();
    (version.starts_with('v') && version_numbers(version).is_some()).then(|| version.to_owned())
}

/// What one look at the tools found: the version of each tool that runs, the newest release
/// of each, and the version of the open cluster. It travels from the job as JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Report {
    /// The context the cluster version belongs to.
    pub context: String,
    /// `(tool, version)` for every tool that was found and answered.
    pub installed: Vec<(String, String)>,
    /// `(tool, newest stable release)`, when the vendors could be reached.
    pub latest: Vec<(String, String)>,
    /// `gitVersion` of the open cluster, e.g. `v1.29.6-eks-1552ad0`.
    pub server: Option<String>,
    /// What could not be found out, for the Tools window.
    pub problems: Vec<String>,
}
fn lookup<'a>(list: &'a [(String, String)], tool: &str) -> Option<&'a str> {
    list.iter()
        .find(|(name, _)| name == tool)
        .map(|(_, version)| version.as_str())
}
impl Report {
    pub fn installed(&self, tool: &str) -> Option<&str> {
        lookup(&self.installed, tool)
    }
    pub fn latest(&self, tool: &str) -> Option<&str> {
        lookup(&self.latest, tool)
    }
    /// The newer release of `tool`, if there is one.
    pub fn update(&self, tool: &str) -> Option<&str> {
        let latest = self.latest(tool)?;
        is_newer(latest, self.installed(tool)?).then_some(latest)
    }
    /// kubectl's distance from the cluster when it is outside the supported skew.
    pub fn kubectl_out_of_skew(&self) -> Option<i64> {
        let skew = minor_skew(self.installed("kubectl")?, self.server.as_deref()?)?;
        (skew.abs() > SUPPORTED_SKEW).then_some(skew)
    }
    /// The kubectl minor version that matches the cluster, as `(major, minor)`.
    pub fn cluster_minor(&self) -> Option<(u32, u32)> {
        let (major, minor, _) = version_numbers(self.server.as_deref()?)?;
        Some((major, minor))
    }
}
/// Line for the Tools window about kubectl and the open cluster, and whether it is a warning.
pub fn skew_message(report: &Report) -> Option<(String, bool)> {
    let server = report.server.as_deref()?;
    let kubectl = report.installed("kubectl")?;
    let skew = minor_skew(kubectl, server)?;
    let cluster = if report.context.is_empty() {
        "This cluster".to_owned()
    } else {
        format!("Cluster {}", report.context)
    };
    let plural = |n: i64| if n == 1 { "" } else { "s" };
    Some(match skew {
        0 => (format!("{cluster} runs {server}, the same minor version as kubectl."), false),
        s if s.abs() <= SUPPORTED_SKEW => (
            format!("{cluster} runs {server}; kubectl {kubectl} is within the supported one minor version."),
            false,
        ),
        s => (
            format!(
                "{cluster} runs {server}, but kubectl {kubectl} is {} minor version{} {}. Kubernetes supports kubectl within one minor version of the cluster, so some commands may fail or behave differently.",
                s.abs(),
                plural(s.abs()),
                if s > 0 { "newer" } else { "older" },
            ),
            true,
        ),
    })
}
/// Looks at the tools: each one's version, the newest releases and, when `server_args` is
/// set (kubectl arguments naming the open context), the cluster's version. Nothing here is
/// fatal: what cannot be found out is listed in `problems`. The answer is a [`Report`] as JSON.
pub fn check(
    context: String,
    server_args: Option<Vec<String>>,
    aws: AwsEnv,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let mut report = Report {
        context,
        ..Report::default()
    };
    let run = |program: &str, args: &[&str], aws: &AwsEnv| {
        run_config_with_timeout(program, &words(args), None, cancel, Some(30), aws)
    };
    for tool in TOOLS {
        stop_if(cancel)?;
        if find(tool).is_none() {
            continue;
        }
        let version = match tool {
            "kubectl" => run(
                tool,
                &["version", "--client", "-o", "json"],
                &AwsEnv::default(),
            )
            .ok()
            .and_then(|out| git_version(&out, "clientVersion")),
            _ => run(
                tool,
                &["version", "--template", "{{.Version}}"],
                &AwsEnv::default(),
            )
            .ok()
            .and_then(|out| helm_version(&out)),
        };
        match version {
            Some(version) => report.installed.push((tool.into(), version)),
            None => report
                .problems
                .push(format!("{tool} did not report its version")),
        }
    }
    for tool in TOOLS {
        stop_if(cancel)?;
        match latest_release(tool, cancel) {
            Ok(tag) => report.latest.push((tool.into(), tag)),
            Err(e) => report
                .problems
                .push(format!("Cannot look up the newest {tool}: {}", e.trim())),
        }
    }
    if let Some(mut args) = server_args.filter(|_| find("kubectl").is_some()) {
        stop_if(cancel)?;
        args.extend(words(&["version", "-o", "json"]));
        match run_config_with_timeout("kubectl", &args, None, cancel, Some(30), &aws) {
            Ok(out) => report.server = git_version(&out, "serverVersion"),
            Err(e) => {
                let first = e
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .trim();
                report
                    .problems
                    .push(format!("Cannot read the cluster's version: {first}"));
            }
        }
    }
    serde_json::to_string(&report).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn downloads_use_the_system_tools_and_https_only() {
        let args = curl_args(&["https://dl.k8s.io/release/stable.txt"]);
        assert_eq!(args[0], "-q", "~/.curlrc must be ignored");
        assert!(args.windows(2).any(|w| w == ["--proto", "=https"]));
        assert!(args.windows(2).any(|w| w == ["--proto-redir", "=https"]));
        for tool in [CURL, SHASUM, TAR] {
            assert!(
                tool.starts_with("/usr/bin/"),
                "{tool} must not come from PATH"
            );
        }
    }
    #[test]
    fn a_chosen_tool_path_replaces_the_path_lookup() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pesto-chosen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("my-kubectl");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        let name = "pesto-test-chosen-tool";
        assert_eq!(find(name), None);
        choose(name, tool.to_str().unwrap());
        // Not executable yet: shown as missing rather than falling back to PATH.
        assert_eq!(find(name), None);
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find(name), Some(tool.clone()));
        choose(name, "");
        assert_eq!(find(name), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn chips_map_to_the_vendors_names() {
        assert_eq!(arch("aarch64"), Some("arm64"));
        assert_eq!(arch("x86_64"), Some("amd64"));
        assert_eq!(arch("riscv64"), None);
    }
    #[test]
    fn release_tags_are_checked_before_they_reach_a_url() {
        assert_eq!(release_tag("v1.34.1\n").unwrap(), "v1.34.1");
        assert!(release_tag("v3.19.0-rc.1").is_ok());
        assert!(release_tag("1.34.1").is_err());
        assert!(release_tag("v1/../../evil").is_err());
        assert!(release_tag("<html>Not Found</html>").is_err());
        assert!(release_tag("").is_err());
    }
    #[test]
    fn published_hashes_accept_both_vendor_formats() {
        let hash = "a".repeat(64);
        assert_eq!(published_hash(&hash).unwrap(), hash);
        assert_eq!(
            published_hash(&format!("{}  helm.tar.gz\n", hash.to_uppercase())).unwrap(),
            hash
        );
        assert!(published_hash("not a hash").is_err());
        assert!(published_hash("").is_err());
    }
    #[test]
    fn the_summary_names_missing_tools_and_who_installed_the_rest() {
        let tool = |name, path: Option<&str>| ToolStatus {
            name,
            path: path.map(PathBuf::from),
        };
        let system = tool("kubectl", Some("/usr/local/bin/kubectl"));
        let ours = || {
            tool(
                "helm",
                tools_dir()
                    .map(|d| d.join("helm"))
                    .as_deref()
                    .and_then(Path::to_str),
            )
        };
        let none = tool("helm", None);
        assert_eq!(summary(&[system, none]), ("Missing: helm".into(), false));
        let system = tool("kubectl", Some("/usr/local/bin/kubectl"));
        assert_eq!(
            summary(&[system, ours()]),
            ("Tools installed by Pesto".into(), true)
        );
        let (a, b) = (tool("kubectl", Some("/a")), tool("helm", Some("/b")));
        assert_eq!(summary(&[a, b]), ("All tools present".into(), true));
    }
    #[test]
    fn failed_downloads_say_how_to_install_by_hand() {
        let offline = failure_message("kubectl", "curl: (6) Could not resolve host: dl.k8s.io\n");
        assert!(offline.starts_with("kubectl: curl: (6) Could not resolve host: dl.k8s.io."));
        assert!(offline.contains("brew install kubectl"));
        assert!(offline.contains("https://kubernetes.io/"));
        let helm = failure_message("helm", "timed out");
        assert!(helm.contains("brew install helm") && helm.contains("https://helm.sh/"));
        assert_eq!(failure_message("helm", "Cancelled"), "helm: Cancelled");
        assert_eq!(
            failure_message("kubectl", "cancelled"),
            "kubectl: cancelled"
        );
    }
    #[test]
    fn versions_are_read_from_release_tags_and_vendor_builds() {
        assert_eq!(version_numbers("v1.34.1"), Some((1, 34, 1)));
        assert_eq!(version_numbers("v1.29.6-eks-1552ad0"), Some((1, 29, 6)));
        assert_eq!(version_numbers("v1.31.2+k3s1"), Some((1, 31, 2)));
        assert_eq!(version_numbers("v3.19.0-rc.1"), Some((3, 19, 0)));
        assert_eq!(version_numbers("v1.30"), Some((1, 30, 0)));
        assert_eq!(version_numbers("not a version"), None);
        assert_eq!(version_numbers(""), None);
    }
    #[test]
    fn updates_are_only_offered_for_newer_releases() {
        assert!(is_newer("v1.35.0", "v1.34.9"));
        assert!(is_newer("v1.34.2", "v1.34.1"));
        assert!(is_newer("v4.0.0", "v3.19.0"));
        assert!(!is_newer("v1.34.1", "v1.34.1"));
        assert!(!is_newer("v1.33.0", "v1.34.1"));
        assert!(!is_newer("garbage", "v1.34.1"));
    }
    #[test]
    fn kubectl_skew_is_counted_in_minor_versions() {
        assert_eq!(minor_skew("v1.34.1", "v1.29.6-eks-1552ad0"), Some(5));
        assert_eq!(minor_skew("v1.30.0", "v1.31.4"), Some(-1));
        assert_eq!(minor_skew("v1.31.0", "v1.31.4"), Some(0));
        assert_eq!(minor_skew("v2.0.0", "v1.31.4"), None);
        assert_eq!(minor_skew("v1.31.0", "unknown"), None);
    }
    #[test]
    fn kubectl_and_helm_versions_are_parsed_from_their_output() {
        let both = r#"{"clientVersion":{"major":"1","minor":"34","gitVersion":"v1.34.1"},
            "kustomizeVersion":"v5.7.1",
            "serverVersion":{"major":"1","minor":"29+","gitVersion":"v1.29.6-eks-1552ad0"}}"#;
        assert_eq!(
            git_version(both, "clientVersion").as_deref(),
            Some("v1.34.1")
        );
        assert_eq!(
            git_version(both, "serverVersion").as_deref(),
            Some("v1.29.6-eks-1552ad0")
        );
        let client_only = r#"{"clientVersion":{"gitVersion":"v1.34.1"}}"#;
        assert_eq!(git_version(client_only, "serverVersion"), None);
        assert_eq!(git_version("error: not json", "clientVersion"), None);
        assert_eq!(
            git_version(
                r#"{"clientVersion":{"gitVersion":"<html>"}}"#,
                "clientVersion"
            ),
            None
        );
        assert_eq!(helm_version("v3.19.0\n").as_deref(), Some("v3.19.0"));
        assert_eq!(helm_version("Error: unknown flag"), None);
        assert_eq!(helm_version(""), None);
    }
    fn report(kubectl: &str, server: Option<&str>) -> Report {
        Report {
            context: "prod".into(),
            installed: vec![
                ("kubectl".into(), kubectl.into()),
                ("helm".into(), "v3.18.0".into()),
            ],
            latest: vec![
                ("kubectl".into(), "v1.35.0".into()),
                ("helm".into(), "v3.18.0".into()),
            ],
            server: server.map(str::to_owned),
            problems: vec![],
        }
    }
    #[test]
    fn the_report_names_updates_and_kubectl_skew() {
        let r = report("v1.34.1", Some("v1.29.6-eks-1552ad0"));
        assert_eq!(r.update("kubectl"), Some("v1.35.0"));
        assert_eq!(r.update("helm"), None, "already the newest");
        assert_eq!(r.kubectl_out_of_skew(), Some(5));
        assert_eq!(r.cluster_minor(), Some((1, 29)));
        let (text, warning) = skew_message(&r).unwrap();
        assert!(warning);
        assert!(
            text.contains("Cluster prod runs v1.29.6-eks-1552ad0"),
            "{text}"
        );
        assert!(text.contains("5 minor versions newer"), "{text}");

        let older = report("v1.27.0", Some("v1.29.0"));
        assert_eq!(older.kubectl_out_of_skew(), Some(-2));
        assert!(skew_message(&older)
            .unwrap()
            .0
            .contains("2 minor versions older"));

        let close = report("v1.30.2", Some("v1.29.0"));
        assert_eq!(close.kubectl_out_of_skew(), None);
        assert_eq!(skew_message(&close).map(|(_, w)| w), Some(false));

        let same = report("v1.29.2", Some("v1.29.0"));
        assert!(skew_message(&same)
            .unwrap()
            .0
            .contains("same minor version"));

        let unknown = report("v1.34.1", None);
        assert_eq!(unknown.kubectl_out_of_skew(), None);
        assert_eq!(skew_message(&unknown), None);
        assert_eq!(Report::default().update("kubectl"), None);
    }
    #[test]
    fn the_report_survives_the_trip_from_the_job() {
        let r = report("v1.34.1", Some("v1.29.6"));
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Report>(&json).unwrap(), r);
    }
    #[test]
    fn replace_refuses_tools_pesto_does_not_download_or_own() {
        let cancel = AtomicBool::new(true);
        assert!(replace("aws", Wanted::Latest, &cancel)
            .unwrap_err()
            .contains("does not download"));
        // sh is on PATH and outside Pesto's folder: never replaced.
        choose("kubectl", "/bin/sh");
        let refused = replace("kubectl", Wanted::Latest, &cancel).unwrap_err();
        choose("kubectl", "");
        assert!(refused.contains("installed outside Pesto"), "{refused}");
    }
    #[test]
    fn a_tool_that_is_present_is_found_and_one_that_is_not_is_missing() {
        assert!(find("sh").is_some());
        assert!(find("pesto-no-such-tool").is_none());
    }
    /// Real downloads: `HOME=$(mktemp -d) PATH=/usr/bin:/bin cargo test -- --ignored downloads`
    #[test]
    #[ignore]
    fn downloads_install_working_tools_from_the_vendors() {
        let dir = tools_dir().unwrap();
        std::env::set_var("PATH", format!("/usr/bin:/bin:{}", dir.display()));
        assert_eq!(missing(), ["kubectl", "helm"]);
        let message = install_missing(&AtomicBool::new(false)).unwrap();
        assert_eq!(message, "Installed kubectl and helm");
        assert!(missing().is_empty());
        for (tool, args) in [
            ("kubectl", ["version", "--client"]),
            ("helm", ["version", "--short"]),
        ] {
            let out = std::process::Command::new(find(tool).unwrap())
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{tool}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        assert_eq!(
            install_missing(&AtomicBool::new(false)).unwrap(),
            "Nothing to install"
        );
        assert!(!dir.join(".helm.tar.gz").exists() && !dir.join(".kubectl.part").exists());
    }
}
