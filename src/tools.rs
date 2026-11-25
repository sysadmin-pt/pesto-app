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

fn install_kubectl(dir: &Path, arch: &str, cancel: &AtomicBool) -> Result<(), String> {
    let tag = release_tag(&curl(&["https://dl.k8s.io/release/stable.txt"], cancel)?)?;
    let url = format!("https://dl.k8s.io/release/{tag}/bin/darwin/{arch}/kubectl");
    let part = dir.join(".kubectl.part");
    download(&url, &part, cancel)?;
    verify(&part, &format!("{url}.sha256"), cancel)?;
    make_executable(&part)?;
    std::fs::rename(&part, dir.join("kubectl")).map_err(|e| format!("Cannot install kubectl: {e}"))
}
fn install_helm(dir: &Path, arch: &str, cancel: &AtomicBool) -> Result<(), String> {
    let tag = release_tag(&curl(&["https://get.helm.sh/helm-latest-version"], cancel)?)?;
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
/// Downloads every tool that is missing; the answer names what was installed.
pub fn install_missing(cancel: &AtomicBool) -> Result<String, String> {
    let arch = arch(std::env::consts::ARCH)
        .ok_or("This Mac's processor is not supported by the tool downloader")?;
    let dir = tools_dir().ok_or("Cannot find your home folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let mut installed = vec![];
    for tool in missing() {
        stop_if(cancel)?;
        match tool {
            "kubectl" => install_kubectl(&dir, arch, cancel),
            _ => install_helm(&dir, arch, cancel),
        }
        .map_err(|e| failure_message(tool, &e))?;
        installed.push(tool);
    }
    Ok(if installed.is_empty() {
        "Nothing to install".into()
    } else {
        format!("Installed {}", installed.join(" and "))
    })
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
