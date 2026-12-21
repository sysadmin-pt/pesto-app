mod aws;
mod backend;
mod browser;
mod cloud;
mod command;
mod credentials;
mod dialogs;
mod icons;
mod jobs;
mod kube_native;
mod kube_op;
mod kubeconfig;
mod manifest;
mod metrics;
mod palette;
mod rows;
mod sso;
mod terminal;
mod theme;
mod tools;
mod views;
use backend::*;
use cloud::Cloud;
use eframe::egui::{self, Color32, Vec2};
use jobs::{JobKind, JobOutput, Jobs};
use kube_op::{KubeOp, Target};
use rows::{Row, SortKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, Instant};
use theme::*;

/// Longest log text kept in memory (older lines are discarded first).
const LOG_CAP: usize = 2 * 1024 * 1024;
/// Sidebar folders: (folder, [(label, page key)]). Icons come from `icons::for_page`.
/// (label, page key)
type NavItem = (&'static str, &'static str);
/// Pages reachable with Cmd/Ctrl+1..9, in that order.
const QUICK_PAGES: [&str; 9] = [
    "overview",
    "pods",
    "deployments",
    "services",
    "ingresses",
    "nodes",
    "events",
    "configmaps",
    "helm",
];
const CATEGORIES: &[(&str, &[NavItem])] = &[
    (
        "CLUSTER",
        &[
            ("Overview", "overview"),
            ("Nodes", "nodes"),
            ("Namespaces", "namespaces"),
            ("Events", "events"),
        ],
    ),
    (
        "WORKLOADS",
        &[
            ("Pods", "pods"),
            ("Deployments", "deployments"),
            ("Daemon Sets", "daemonsets"),
            ("Stateful Sets", "statefulsets"),
            ("Replica Sets", "replicasets"),
            ("Jobs", "jobs"),
            ("Cron Jobs", "cronjobs"),
        ],
    ),
    (
        "NETWORK",
        &[
            ("Services", "services"),
            ("Ingresses", "ingresses"),
            ("Network Policies", "networkpolicies"),
            ("Port Forwards", "forwards"),
        ],
    ),
    (
        "CONFIGURATION",
        &[
            ("Config Maps", "configmaps"),
            ("Secrets", "secrets"),
            ("Resource Quotas", "resourcequotas"),
        ],
    ),
    (
        "STORAGE",
        &[
            ("Volume Claims", "persistentvolumeclaims"),
            ("Volumes", "persistentvolumes"),
            ("Storage Classes", "storageclasses"),
        ],
    ),
    (
        "ACCESS CONTROL",
        &[
            ("Service Accounts", "serviceaccounts"),
            ("Roles", "roles"),
            ("Role Bindings", "rolebindings"),
            ("Cluster Roles", "clusterroles"),
            ("Cluster Role Bindings", "clusterrolebindings"),
        ],
    ),
    (
        "EXTENSIONS",
        &[
            ("Helm Releases", "helm"),
            ("Custom Resources", "customresourcedefinitions"),
        ],
    ),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Catalog,
    Cloud,
    Overview,
    Forwards,
    Helm,
    /// A kubectl resource list, named as kubectl names it.
    Resource(&'static str),
}
impl Page {
    fn from_key(key: &'static str) -> Self {
        match key {
            "overview" => Self::Overview,
            "forwards" => Self::Forwards,
            "helm" => Self::Helm,
            other => Self::Resource(other),
        }
    }
    /// The kubectl resource behind the page; empty when the page lists none.
    fn resource(self) -> &'static str {
        match self {
            Self::Overview => "pods",
            Self::Resource(r) => r,
            Self::Helm => "helm",
            _ => "",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Visual,
    Yaml,
    Logs,
    Shell,
    Pods,
    Actions,
}

#[derive(Default, Serialize, Deserialize)]
struct Settings {
    config: String,
    context: String,
    #[serde(default)]
    favorites: Vec<String>,
    /// Last inner window size in points, so the workspace reopens where it was left.
    #[serde(default)]
    window_size: Option<[f32; 2]>,
    /// AWS profile each imported cluster context was connected with, for the web console.
    #[serde(default)]
    aws_profiles: std::collections::BTreeMap<String, String>,
    /// AWS account of each imported cluster context. Kept here because kubeconfig loses it
    /// once the context's ARN-named entries are renamed.
    #[serde(default)]
    aws_accounts: std::collections::BTreeMap<String, String>,
    /// Read resource lists and YAML through the Kubernetes API instead of kubectl (issue #3). The
    /// history still shows the kubectl command for each read.
    #[serde(default)]
    api_reads: bool,
    /// Bundle id of the browser the AWS console opens in; asked for on first use.
    #[serde(default)]
    console_browser: Option<String>,
    /// Open the console in a Firefox container named after the profile.
    #[serde(default)]
    console_containers: bool,
    #[serde(default)]
    container_addon: browser::ContainerAddon,
    /// Bundle id of the browser SSO approval pages open in; asked for on first use.
    #[serde(default)]
    sso_browser: Option<String>,
    /// Approve SSO sign-ins with a device code instead of a redirect to 127.0.0.1.
    #[serde(default)]
    sso_device_code: bool,
    /// kubectl and Helm chosen in Settings, by tool name; absent means the first on PATH.
    #[serde(default)]
    tool_paths: std::collections::BTreeMap<String, String>,
}
/// Program name shown in the command history for AWS requests the app makes itself.
const NATIVE_AWS: &str = "pesto-aws";
impl Settings {
    fn path() -> std::path::PathBuf {
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        home.join("Library/Application Support/Pesto/settings.json")
    }
    /// Loads saved settings. An unreadable file is moved aside, not overwritten.
    fn load_from(path: &std::path::Path) -> (Self, Option<String>) {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => return (Self::default(), Some(format!("Cannot read settings: {e}"))),
        };
        match serde_json::from_str(&text) {
            Ok(settings) => (settings, None),
            Err(e) => {
                let mut backup = path.with_extension("json.bak");
                let mut n = 1;
                while backup.exists() {
                    backup = path.with_extension(format!("json.bak.{n}"));
                    n += 1;
                }
                let _ = std::fs::rename(path, &backup);
                (
                    Self::default(),
                    Some(format!(
                        "Settings were unreadable ({e}); the old file was kept as {}",
                        backup.display()
                    )),
                )
            }
        }
    }
    /// Writes a temporary file and renames it into place, so a crash mid-save cannot leave
    /// a half-written settings file behind.
    fn save_to(&self, path: &std::path::Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, text).map_err(|e| e.to_string())?;
        std::fs::rename(&temporary, path).map_err(|e| e.to_string())
    }
}

/// Usable inner size from settings, ignoring nonsense saved values.
fn saved_window_size(settings: &Settings) -> [f32; 2] {
    match settings.window_size {
        Some([w, h])
            if w.is_finite()
                && h.is_finite()
                && w >= 960.0
                && h >= 640.
                && w <= 10000.
                && h <= 10000. =>
        {
            [w, h]
        }
        _ => [1280., 820.],
    }
}

/// A node debug pod to delete, with the cluster it was created in.
#[derive(Clone)]
struct DebugPod {
    name: String,
    context: String,
    config: String,
    /// AWS credentials the shell started with; deleting must not use a later session's.
    aws: AwsEnv,
}
// Credentials are kept out of Debug output and equality.
impl std::fmt::Debug for DebugPod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DebugPod")
            .field("name", &self.name)
            .field("context", &self.context)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}
impl PartialEq for DebugPod {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.context == other.context && self.config == other.config
    }
}
impl DebugPod {
    fn delete_args(&self) -> Vec<String> {
        let mut a = kube_read_args(&self.context, &self.config, DEBUG_NAMESPACE);
        a.extend([
            "delete".into(),
            format!("pod/{}", self.name),
            "--ignore-not-found".into(),
            "--wait=false".into(),
        ]);
        a
    }
}
/// A cluster-changing command waiting for the user's confirmation.
struct Pending {
    label: String,
    program: &'static str,
    args: Vec<String>,
    input: Option<String>,
    /// Run in the embedded terminal instead of as a background job.
    terminal: bool,
    /// Node whose debug pod must be removed when the terminal session ends.
    debug_node: Option<String>,
    /// Extra warning shown in the confirmation, e.g. the namespaces a manifest actually targets.
    note: Option<String>,
    /// For destructive actions: the name the user must type to proceed.
    confirm_word: Option<String>,
}
impl Pending {
    fn new(label: &str, program: &'static str, args: Vec<String>) -> Self {
        Self {
            label: label.into(),
            program,
            args,
            input: None,
            terminal: false,
            debug_node: None,
            note: None,
            confirm_word: None,
        }
    }
    fn kubectl(label: &str, args: Vec<String>) -> Self {
        Self::new(label, "kubectl", args)
    }
    fn input(mut self, input: Option<String>) -> Self {
        self.input = input;
        self
    }
    fn terminal(mut self) -> Self {
        self.terminal = true;
        self
    }
    fn type_to_confirm(mut self, word: &str) -> Self {
        self.confirm_word = Some(word.into());
        self
    }
    fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

/// A page followed through a watch, with its Running history entry.
struct PageWatch {
    op: KubeOp,
    watch: kube_native::Watch,
    record: jobs::LiveRecord,
    /// False after an error until rows arrive again; a refresh then starts a new watch.
    healthy: bool,
}

struct Forward {
    name: String,
    /// Context the forward was created against; shown so it is not mistaken for the current one.
    context: String,
    address: String,
    stream: Stream,
}
/// A transient message floating bottom-right. Errors stay until dismissed.
struct Toast {
    id: u64,
    text: String,
    error: bool,
    born: Instant,
}
/// How long an informational toast stays fully visible, then how long it fades.
const TOAST_HOLD: f32 = 4.0;
const TOAST_FADE: f32 = 0.6;

struct App {
    ctx: egui::Context,
    cloud: Cloud,
    settings: Settings,
    /// Where preferences are read from and written to. Tests point this at a temp file.
    settings_path: std::path::PathBuf,
    /// Current inner size, persisted when the app exits.
    window_size: [f32; 2],
    /// Settings edited in the dialog; committed only when the user saves.
    settings_config_draft: String,
    /// Tool paths edited in the dialog, in `tools::TOOLS` order.
    settings_tool_drafts: [String; 2],
    contexts: Vec<String>,
    namespaces: Vec<String>,
    namespace: String,
    page: Page,
    search: String,
    rows: Vec<Row>,
    /// Indices into `rows` that match `search`, recomputed when either changes.
    visible: Vec<usize>,
    /// Column and direction (true = ascending) the table is ordered by; `None` keeps load order.
    sort: Option<(SortKey, bool)>,
    selected: Option<Value>,
    detail_tab: Tab,
    detail: String,
    visual: Option<Value>,
    visual_error: String,
    diff: String,
    logs: String,
    log_filter: String,
    log_stream: Option<Stream>,
    /// A follow stream has ended; shown until the user reloads.
    log_stream_ended: bool,
    /// Older lines were dropped at the memory cap.
    logs_truncated: bool,
    /// Filtered log lines, rebuilt only when the log text or filter changes.
    log_lines_cache: Vec<String>,
    log_cache_key: (u64, String),
    /// Bumped whenever `logs` changes, so the filtered view can be cached.
    log_revision: u64,
    /// A manifest fetch is in flight.
    detail_loading: bool,
    /// Why the last manifest fetch failed. Secret payloads are not fetched again on their own
    /// until Reload or another selection clears it, so a failure cannot re-run kubectl each frame.
    detail_error: String,
    /// Pods that belong to the selected namespace, node, workload or service.
    pod_list: Vec<Value>,
    pod_list_loading: bool,
    pod_list_error: String,
    pod_list_filter: String,
    container: String,
    previous: bool,
    follow: bool,
    jobs: Jobs,
    /// Last message, kept for tests and the copy action; toasts are what the user sees.
    message: String,
    message_is_error: bool,
    toasts: Vec<Toast>,
    toast_seq: u64,
    preview_error_toast: Option<u64>,
    palette: palette::Palette,
    /// Navigation rail shows labels beside its icons.
    rail_expanded: bool,
    /// Outcome of the last cluster read, for the health dot: (context, reachable).
    health: Option<(String, bool)>,
    demo: bool,
    settings_open: bool,
    settings_tab: dialogs::SettingsTab,
    /// Contexts already told why their reads go through kubectl despite API reads being on.
    api_fallback_noted: std::collections::HashSet<String>,
    /// The current page followed through a Kubernetes API watch (issue #14).
    watch: Option<PageWatch>,
    /// Lists whose server refused a watch; they are polled instead until the cluster changes.
    watch_refused: Vec<KubeOp>,
    mark: Option<egui::TextureHandle>,
    history_open: bool,
    /// Command history order: newest first when true, oldest first otherwise.
    history_newest_first: bool,
    create_open: bool,
    draft: String,
    confirm: Option<Pending>,
    typed_confirmation: String,
    replicas: u32,
    port_local: String,
    port_remote: String,
    forwards: Vec<Forward>,
    terminal_input: String,
    /// Context being renamed in the catalog and the name typed so far.
    renaming: Option<(String, String)>,
    /// Context waiting for the user to confirm its removal from kubeconfig.
    deleting: Option<String>,
    terminal: Option<terminal::Session>,
    /// Node of the running node shell, whose debug pod must be removed when it ends.
    debug_node: Option<String>,
    /// Context and kubeconfig the node shell's command used; cleanup must not follow a later
    /// settings change. Empty means the command passed no such flag.
    debug_context: String,
    debug_config: String,
    /// AWS credentials the node shell started with; its cleanup must not use a later session.
    debug_aws: AwsEnv,
    /// Browsers that open https links and the system default's bundle id, found when a
    /// browser picker is first shown.
    browsers: Option<(Vec<browser::Browser>, Option<String>)>,
    /// The console waiting for the user to pick the console browser.
    browser_prompt: Option<dialogs::BrowserPrompt>,
    /// Only the current sign-in can open an MFA prompt or receive its reply.
    mfa_requests: Option<std::sync::mpsc::Receiver<credentials::MfaRequest>>,
    mfa_prompt: Option<dialogs::MfaPrompt>,
    /// Debug pod deletion currently in flight.
    cleanup: Option<DebugPod>,
    /// Shells that ended while another cleanup was running; their pods wait here.
    pending_cleanups: Vec<DebugPod>,
    focus_confirm: bool,
    helm_chart: String,
    helm_release: String,
    helm_namespace: String,
    helm_values: String,
    usage: metrics::Usage,
    /// Where each tool was found; the top bar and the Tools window show it.
    tools: Vec<tools::ToolStatus>,
    tools_open: bool,
    last_refresh: Instant,
    auto_refresh: bool,
    reveal: bool,
    screenshot: Option<String>,
    frames: u32,
    shot_sent: bool,
    screenshot_deadline: Option<Instant>,
    screenshot_started: Option<Instant>,
}
impl Default for App {
    fn default() -> Self {
        let args: Vec<String> = std::env::args().collect();
        Self {
            ctx: egui::Context::default(),
            cloud: Cloud::default(),
            settings: Settings::default(),
            settings_path: Settings::path(),
            window_size: [1280., 820.],
            settings_config_draft: String::new(),
            settings_tool_drafts: Default::default(),
            contexts: vec![],
            namespaces: default_namespaces(),
            namespace: ALL_NAMESPACES.into(),
            page: Page::Catalog,
            search: String::new(),
            rows: vec![],
            visible: vec![],
            sort: None,
            selected: None,
            detail_tab: Tab::Visual,
            detail: String::new(),
            visual: None,
            visual_error: String::new(),
            diff: String::new(),
            logs: String::new(),
            log_filter: String::new(),
            log_stream: None,
            log_stream_ended: false,
            logs_truncated: false,
            log_lines_cache: Vec::new(),
            log_cache_key: (0, String::new()),
            log_revision: 0,
            detail_loading: false,
            detail_error: String::new(),
            pod_list: Vec::new(),
            pod_list_loading: false,
            pod_list_error: String::new(),
            pod_list_filter: String::new(),
            container: String::new(),
            previous: false,
            follow: false,
            jobs: Jobs::default(),
            message: "Choose a cluster or explore the clearly labeled demo workspace.".into(),
            message_is_error: false,
            toasts: Vec::new(),
            toast_seq: 0,
            preview_error_toast: None,
            palette: palette::Palette::default(),
            rail_expanded: args.iter().any(|a| a == "--rail-expanded"),
            health: None,
            demo: false,
            settings_open: false,
            settings_tab: Default::default(),
            api_fallback_noted: Default::default(),
            watch: None,
            watch_refused: Vec::new(),
            mark: None,
            history_open: false,
            history_newest_first: true,
            create_open: false,
            draft: "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: example\n  namespace: default\ndata:\n  greeting: hello\n".into(),
            confirm: None,
            typed_confirmation: String::new(),
            replicas: DEFAULT_REPLICAS,
            port_local: "8080".into(),
            port_remote: "8080".into(),
            forwards: vec![],
            terminal_input: "get pods".into(),
            renaming: None,
            deleting: None,
            terminal: None,
            debug_node: None,
            debug_context: String::new(),
            debug_aws: AwsEnv::default(),
            browsers: None,
            browser_prompt: None,
            mfa_prompt: None,
            mfa_requests: None,
            debug_config: String::new(),
            cleanup: None,
            pending_cleanups: Vec::new(),
            focus_confirm: false,
            helm_chart: String::new(),
            helm_release: String::new(),
            helm_namespace: String::new(),
            helm_values: String::new(),
            usage: metrics::Usage::default(),
            tools: tools::status(),
            tools_open: false,
            last_refresh: Instant::now(),
            auto_refresh: false,
            reveal: false,
            screenshot: args
                .iter()
                .position(|a| a == "--screenshot")
                .and_then(|i| args.get(i + 1))
                .cloned(),
            frames: 0,
            shot_sent: false,
            screenshot_deadline: None,
            screenshot_started: None,
        }
    }
}
fn default_namespaces() -> Vec<String> {
    vec![
        ALL_NAMESPACES.into(),
        "default".into(),
        "kube-system".into(),
    ]
}
impl App {
    fn new(cc: &eframe::CreationContext<'_>, settings: Settings, problem: Option<String>) -> Self {
        theme::install(&cc.egui_ctx);
        cc.egui_ctx.set_embed_viewports(false);
        let mut app = Self::default();
        app.ctx = cc.egui_ctx.clone();
        app.mark = load_mark(&cc.egui_ctx);
        app.settings = settings;
        app.settings.config = expand_path(&app.settings.config);
        app.window_size = saved_window_size(&app.settings);
        app.settings_config_draft = app.settings.config.clone();
        app.use_tool_paths();
        if let Some(problem) = problem {
            app.fail(problem);
        }
        if app.tools_missing().contains(&"kubectl") {
            app.say("kubectl was not found. Click Missing in the top bar, then Download in the Tools window.");
        } else {
            app.load_contexts();
        }
        app.cloud.load_profiles();
        if std::env::args().any(|a| a == "--tools-view") {
            app.tools_open = true;
        }
        if std::env::args().any(|a| a == "--history-view") {
            app.history_open = true;
        }
        if std::env::args().any(|a| a == "--demo") {
            app.demo = true;
            app.page = Page::Resource("pods");
            app.set_rows(demo("pods"), false);
            app.usage = metrics::demo();
            app.contexts = vec![
                "demo-cluster".into(),
                "staging-eu".into(),
                "prod-us-east".into(),
            ];
            app.namespaces
                .extend(["web".into(), "payments".into(), "monitoring".into()]);
            app.toasts.clear();
            app.say("Demo workspace loaded. Sample data, read only.");
        }
        if let Some(query) = std::env::args().skip_while(|a| a != "--palette").nth(1) {
            app.toggle_palette();
            app.palette.query = query;
        }
        if std::env::args().any(|a| a == "--demo-error") {
            app.fail("kubectl: connection refused (dial tcp 10.0.0.1:443). Check the cluster is reachable.");
        }
        if std::env::args().any(|a| a == "--demo-overview") {
            app.demo = true;
            app.page = Page::Overview;
            app.set_rows(demo("pods"), false);
            app.usage = metrics::demo();
        }
        // Screenshot helpers: `--demo` shows the sample pods, `--open-first` opens the first row.
        if std::env::args().any(|a| a == "--demo" || a == "--demo-pods") {
            app.demo = true;
            app.page = Page::Resource("pods");
            app.set_rows(demo("pods"), false);
        }
        if let Some(row) = app
            .rows
            .first()
            .filter(|_| std::env::args().any(|a| a == "--open-first"))
        {
            app.open_detail(row.value.clone());
        }
        if std::env::args().any(|a| a == "--demo-resource") {
            app.demo = true;
            app.page = Page::Resource("pods");
            app.set_rows(demo("pods"), false);
            if let Some(row) = app.rows.first() {
                let value = row.value.clone();
                app.open_detail(value);
            }
            if std::env::args().any(|a| a == "--terminal-view") {
                app.detail_tab = Tab::Shell;
                app.terminal = terminal::Session::start(
                    &cc.egui_ctx,
                    "/bin/sh",
                    &[
                        "-c".into(),
                        "printf '\x1b[32mEmbedded Ghostty terminal ready\x1b[0m\r\n'; exec /bin/sh"
                            .into(),
                    ],
                    &AwsEnv::default(),
                )
                .ok();
            }
            if std::env::args().any(|a| a == "--yaml-view") {
                app.detail_tab = Tab::Yaml;
                app.fetch_yaml();
            }
        }
        // No AWS sign-in at startup: the context restored from last time signs in when the
        // user connects to it, so one client's account is never signed in unasked.
        app
    }
    fn save(&mut self) {
        self.settings.window_size = Some(self.window_size);
        if let Err(e) = self.settings.save_to(&self.settings_path) {
            self.fail(format!("Cannot save settings: {e}"));
        }
    }
    fn say(&mut self, text: impl Into<String>) {
        self.message = text.into();
        self.message_is_error = false;
        self.toast(self.message.clone(), false);
    }
    fn fail(&mut self, text: impl Into<String>) {
        self.message = text.into();
        self.message_is_error = true;
        self.toast(self.message.clone(), true);
    }
    /// Routine status that needs no toast (the page already shows it).
    fn note(&mut self, text: impl Into<String>) {
        self.message = text.into();
        self.message_is_error = false;
    }
    fn toast(&mut self, text: String, error: bool) {
        // Repeating the newest message refreshes it instead of stacking a copy.
        if let Some(last) = self.toasts.last_mut() {
            if Some(last.id) != self.preview_error_toast && last.text == text && last.error == error
            {
                last.born = Instant::now();
                return;
            }
        }
        self.toast_seq += 1;
        self.toasts.push(Toast {
            id: self.toast_seq,
            text,
            error,
            born: Instant::now(),
        });
        while self.toasts.len() > 4 {
            let oldest_info = self.toasts.iter().position(|t| !t.error).unwrap_or(0);
            self.toasts.remove(oldest_info);
        }
        self.ctx.request_repaint();
    }
    /// Drops informational toasts that have fully faded.
    fn expire_toasts(&mut self) {
        self.toasts
            .retain(|t| t.error || t.born.elapsed().as_secs_f32() < TOAST_HOLD + TOAST_FADE);
    }
    /// Required tools that cannot be found.
    fn tools_missing(&self) -> Vec<&'static str> {
        self.tools
            .iter()
            .filter(|t| t.path.is_none())
            .map(|t| t.name)
            .collect()
    }
    fn install_tools(&mut self) {
        let args = self.tools_missing().iter().map(|t| t.to_string()).collect();
        self.jobs.start_task(
            &self.ctx,
            JobKind::InstallTools,
            "curl",
            args,
            false,
            tools::install_missing,
        );
    }
    fn launch(&mut self, kind: JobKind, program: &str, args: Vec<String>, input: Option<String>) {
        let aws = self.aws_env(program, &args);
        self.jobs.start(&self.ctx, kind, program, args, input, aws);
    }
    /// AWS credentials for one command, from the profile its context was imported with.
    fn aws_env(&self, program: &str, args: &[String]) -> AwsEnv {
        backend::aws_env(program, args, &self.settings.aws_profiles)
    }
    /// Runs one cluster read. The history shows its kubectl command, whichever path answers.
    /// With API reads on, the Kubernetes API answers when it can; otherwise kubectl does,
    /// and the first time for each context the user is told why.
    fn launch_op(&mut self, kind: JobKind, op: KubeOp) {
        let args = op.kubectl_args();
        if self.settings.api_reads {
            match kube_native::prepare(&op) {
                Ok(prepared) => {
                    let aws = self.aws_env("kubectl", &args);
                    let request = prepared.request_line();
                    self.jobs
                        .start_api(&self.ctx, kind, ("kubectl", args), request, move |flag| {
                            prepared.run(flag, &aws)
                        });
                    return;
                }
                Err(reason) => {
                    if matches!(
                        op,
                        KubeOp::List { .. } | KubeOp::Get { .. } | KubeOp::Top { .. }
                    ) && self
                        .api_fallback_noted
                        .insert(self.settings.context.clone())
                    {
                        self.say(format!(
                            "Reading this cluster with kubectl instead of the API: {reason}."
                        ));
                    }
                }
            }
        }
        self.launch(kind, "kubectl", args, None);
    }
    /// The current context in the toolbar's namespace.
    fn target(&self) -> Target {
        Target {
            config: self.settings.config.clone(),
            context: self.settings.context.clone(),
            namespace: self.namespace.clone(),
        }
    }
    /// Asks AWS who the session is (`AwsIdentity`); the answer is the AWS CLI's JSON shape.
    fn check_identity(&mut self) {
        let args: Vec<String> = ["sts", "get-caller-identity", "--output", "json"]
            .map(String::from)
            .to_vec();
        let Some(credentials) = aws::Credentials::from_env(&aws_session_env()) else {
            return;
        };
        self.jobs.start_task(
            &self.ctx,
            JobKind::AwsIdentity,
            NATIVE_AWS,
            args,
            false,
            move |cancel| {
                let id = aws::caller_identity(&credentials, cancel)?;
                Ok(
                    serde_json::json!({"Account": id.account, "Arn": id.arn, "UserId": id.user_id})
                        .to_string(),
                )
            },
        );
    }
    /// Arguments for applying manifests that name their own namespaces. A `-n` here would make
    /// kubectl refuse every manifest whose namespace differs from the toolbar's.
    fn manifest_args(&self) -> Vec<String> {
        let mut a = kube_args(&self.settings.context, &self.settings.config, "");
        a.extend(["apply".into(), "-f".into(), "-".into()]);
        a
    }
    /// Renames the context being edited in the catalog, with its cluster and user entries,
    /// in kubeconfig, and moves everything the app keyed by the old name to the new one.
    pub(crate) fn commit_rename(&mut self) {
        let Some((old, draft)) = self.renaming.take() else {
            return;
        };
        let new = draft.trim().to_owned();
        if new.is_empty() || new == old {
            return;
        }
        if let Err(e) = kubeconfig::rename_in_files(&self.settings.config, &old, &new, false) {
            self.fail(e);
            return;
        }
        let settings = &mut self.settings;
        if settings.context == old {
            settings.context = new.clone();
        }
        for favorite in settings.favorites.iter_mut().filter(|f| **f == old) {
            *favorite = new.clone();
        }
        if let Some(profile) = settings.aws_profiles.remove(&old) {
            settings.aws_profiles.insert(new.clone(), profile);
        }
        if let Some(account) = settings.aws_accounts.remove(&old) {
            settings.aws_accounts.insert(new.clone(), account);
        }
        self.save();
        self.load_contexts();
        self.say(format!(
            "Renamed {old} to {new} in kubeconfig. The previous file is kept as a .pesto-bak copy."
        ));
    }
    /// Removes the confirmed context, and the cluster and user only it used, from
    /// kubeconfig, then forgets what the app kept for it.
    pub(crate) fn commit_delete(&mut self) {
        let Some(name) = self.deleting.take() else {
            return;
        };
        if let Err(e) = kubeconfig::delete_in_files(&self.settings.config, &name) {
            self.fail(e);
            return;
        }
        self.settings.favorites.retain(|f| *f != name);
        self.settings.aws_profiles.remove(&name);
        self.settings.aws_accounts.remove(&name);
        self.save();
        self.load_contexts();
        self.say(format!(
            "Removed {name} from kubeconfig. The previous file is kept as a .pesto-bak copy."
        ));
    }
    /// Points the contexts Pesto imported back at this executable when the app has moved
    /// since, so kubectl can still run `pesto eks get-token`.
    fn repoint_moved_contexts(&mut self, view: &Value) {
        let Ok(exe) = pesto_exe() else { return };
        let moved = kubeconfig::moved_pesto_contexts(view, std::path::Path::new(&exe));
        if moved.is_empty() {
            return;
        }
        for context in &moved {
            if let Err(e) = kubeconfig::use_pesto_in_files(&self.settings.config, context, &exe) {
                return self.fail(format!(
                    "Pesto has moved; could not update context {context}: {e}"
                ));
            }
        }
        self.say(format!(
            "Pesto has moved; {} EKS context(s) now run it from {exe}.",
            moved.len()
        ));
    }
    /// Makes one context imported with the AWS CLI get its tokens from Pesto instead.
    fn use_pesto_credentials(&mut self, context: &str) {
        let result = pesto_exe()
            .and_then(|exe| kubeconfig::use_pesto_in_files(&self.settings.config, context, &exe));
        match result {
            Ok(()) => {
                self.say(format!("{context} now gets its AWS tokens from Pesto."));
                self.load_contexts();
            }
            Err(e) => self.fail(format!(
                "Could not switch {context} to Pesto credentials: {e}"
            )),
        }
    }
    fn load_contexts(&mut self) {
        let mut args = vec![];
        if !self.settings.config.is_empty() {
            args.extend(["--kubeconfig".into(), expand_path(&self.settings.config)]);
        }
        args.extend(["config".into(), "view".into(), "-o".into(), "json".into()]);
        self.launch(JobKind::Contexts, "kubectl", args, None);
    }
    fn set_rows(&mut self, items: Vec<Value>, helm: bool) {
        self.rows = items.into_iter().map(|v| Row::new(v, helm)).collect();
        self.refilter();
    }
    fn refilter(&mut self) {
        let query = self.search.to_lowercase();
        self.visible = (0..self.rows.len())
            .filter(|&i| self.rows[i].matches(&query))
            .collect();
        if let Some((key, ascending)) = self.sort {
            self.visible.sort_by_cached_key(|&i| {
                (
                    self.rows[i].sort_text(key),
                    self.rows[i].name.to_lowercase(),
                )
            });
            if !ascending {
                self.visible.reverse();
            }
        }
    }
    /// Header click: ascending, then descending, then back to the original order.
    fn toggle_sort(&mut self, key: SortKey) {
        self.sort = match self.sort {
            Some((k, true)) if k == key => Some((key, false)),
            Some((k, false)) if k == key => None,
            _ => Some((key, true)),
        };
        self.refilter();
    }
    fn select_page(&mut self, page: Page) {
        self.jobs.cancel_views();
        self.watch = None;
        self.close_detail();
        self.page = page;
        self.search.clear();
        self.rows.clear();
        self.visible.clear();
        self.detail.clear();
        self.invalidate_preview();
        if page == Page::Cloud {
            self.cloud.load_profiles();
        }
        self.load_page(true);
    }
    /// Reloads the current page. A timed refresh never starts an AWS sign-in by itself.
    fn refresh(&mut self) {
        self.load_page(false);
    }
    /// With `sign_in`, a context whose AWS session is missing starts one instead of running
    /// kubectl with the wrong (or no) credentials; without it, the page just waits.
    fn load_page(&mut self, sign_in: bool) {
        self.last_refresh = Instant::now();
        if matches!(self.page, Page::Cloud | Page::Catalog | Page::Forwards) {
            return;
        }
        if self.demo {
            self.set_rows(demo(self.page.resource()), false);
            self.usage = metrics::demo();
            return;
        }
        if self.settings.context.is_empty() {
            return;
        }
        let context = self.settings.context.clone();
        if self.sign_in_for(&context, sign_in) {
            return;
        }
        if self.page == Page::Overview {
            self.refresh_usage();
        }
        match self.page {
            Page::Helm => {
                let a = helm_list_args(
                    &self.settings.context,
                    &self.settings.config,
                    &self.namespace,
                );
                self.launch(JobKind::Helm, "helm", a, None);
            }
            page => {
                let op = KubeOp::List {
                    selector: None,
                    target: self.target(),
                    resource: page.resource(),
                };
                if !self.follow_page(&op) {
                    self.launch_op(JobKind::Resources, op);
                }
            }
        }
    }
    /// With API reads and Auto refresh on, follows the page through a watch instead of listing
    /// it on the 10 s timer. True when a watch covers `op`, running already or just started;
    /// false leaves the page to the timed list, which also says why the API cannot be used.
    fn follow_page(&mut self, op: &KubeOp) -> bool {
        if let Some(current) = &self.watch {
            if current.op == *op && current.healthy {
                return true;
            }
        }
        // The old watch (another page, namespace or a failing one) stops here.
        self.watch = None;
        if !(self.settings.api_reads && self.auto_refresh) || self.watch_refused.contains(op) {
            return false;
        }
        let Ok(prepared) = kube_native::prepare(op) else {
            return false;
        };
        if !prepared.watchable() {
            return false;
        }
        let aws = self.aws_env("kubectl", &op.kubectl_args());
        let record = self.jobs.track_api(
            JobKind::Resources,
            "kubectl",
            op.watch_args(),
            prepared.watch_request_line(),
        );
        let ctx = self.ctx.clone();
        let watch = prepared.watch(aws, move || ctx.request_repaint());
        self.watch = Some(PageWatch {
            op: op.clone(),
            watch,
            record,
            healthy: true,
        });
        true
    }
    /// Applies what the page watch sent since the last frame.
    fn pump_watch(&mut self) {
        if self.watch.is_some() && !(self.settings.api_reads && self.auto_refresh) {
            self.watch = None;
        }
        let Some(current) = &self.watch else {
            return;
        };
        for update in current.watch.updates() {
            let context = self.settings.context.clone();
            match update {
                kube_native::Update::Rows(items) => {
                    if let Some(w) = &mut self.watch {
                        w.healthy = true;
                    }
                    self.health = Some((context, true));
                    self.set_rows(items, false);
                    self.note(format!("{} resources loaded", self.rows.len()));
                }
                kube_native::Update::Retrying(error) => {
                    if let Some(w) = &mut self.watch {
                        w.healthy = false;
                    }
                    self.health = Some((context, false));
                    self.fail(format!("Watching resources: {} (retrying)", error.trim()));
                }
                kube_native::Update::Refused(error) => {
                    if let Some(w) = self.watch.take() {
                        w.record.end(false);
                        self.watch_refused.push(w.op);
                    }
                    self.say(format!(
                        "This cluster does not allow watching this list, so it refreshes every 10 s instead: {}",
                        error.trim()
                    ));
                    return;
                }
                kube_native::Update::Failed(error) => {
                    if let Some(w) = self.watch.take() {
                        w.record.end(false);
                    }
                    self.health = Some((context, false));
                    self.fail(format!("{}: {}", JobKind::Resources.label(), error.trim()));
                    return;
                }
            }
        }
    }
    /// Asks for node and pod usage; the answers replace the charts when they arrive.
    fn refresh_usage(&mut self) {
        let target = self.target();
        let nodes = KubeOp::Top {
            target: target.clone(),
            nodes: true,
        };
        self.launch_op(JobKind::NodeMetrics, nodes);
        self.usage.request_pods(&self.namespace);
        self.launch_op(
            JobKind::PodMetrics,
            KubeOp::Top {
                target,
                nodes: false,
            },
        );
    }
    fn poll(&mut self) {
        for (kind, result) in self.jobs.finished() {
            if matches!(
                kind,
                JobKind::Resources | JobKind::Helm | JobKind::Namespaces
            ) {
                self.health = Some((self.settings.context.clone(), result.is_ok()));
            }
            match result {
                Ok(JobOutput::Text(output)) => self.job_done(kind, output),
                Ok(JobOutput::Nodes(nodes)) => self.usage.set_nodes(Ok(nodes)),
                Ok(JobOutput::Pods(pods)) => self.usage.set_pods(Ok(pods)),
                Err(error) => self.job_failed(kind, error),
            }
        }
    }
    fn job_failed(&mut self, kind: JobKind, mut error: String) {
        // kubectl could not run the AWS CLI for a context it imported: Pesto can stand in.
        if error.contains("executable aws not found")
            && self.cloud.aws_cli_contexts.contains(&self.settings.context)
        {
            error = format!(
                "{}\nThis context was imported with the AWS CLI. Pesto can get its tokens instead: scan on the Cloud page and choose \"Use Pesto credentials\" on this cluster.",
                error.trim()
            );
        }
        match kind {
            JobKind::AwsSignIn => {
                self.cloud.resume = None;
                self.cloud.console_after = None;
                self.cloud.status = "Sign-in failed; retry to renew your session.".into();
            }
            JobKind::CloudConnect => self.cloud.pending = None,
            JobKind::InstallTools => self.tools = tools::status(),
            JobKind::Diff => self.diff = error.trim().to_owned(),
            JobKind::Cleanup => {
                if let Some(pod) = self.finish_cleanup() {
                    error = format!(
                        "Check {DEBUG_NAMESPACE}/{} in context {} for manual cleanup.\n{}",
                        pod.name,
                        pod.context,
                        error.trim()
                    );
                }
            }
            JobKind::Detail => {
                self.detail_loading = false;
                self.detail_error = error.trim().to_owned();
            }
            JobKind::Pods => {
                self.pod_list_loading = false;
                self.pod_list_error = error.trim().to_owned();
                return;
            }
            // Shown inside the usage section; a missing Metrics Server is not an app error.
            JobKind::NodeMetrics => return self.usage.nodes_answered(Err(error)),
            JobKind::PodMetrics => return self.usage.pods_answered(Err(error)),
            _ => {}
        }
        self.fail(format!("{}: {}", kind.label(), error.trim()));
        if kind == JobKind::Diff {
            self.preview_error_toast = Some(self.toast_seq);
        }
    }
    fn job_done(&mut self, kind: JobKind, s: String) {
        match kind {
            JobKind::AwsSignIn => {
                match set_aws_session(&s, &self.cloud.signing_in) {
                    Ok(()) => {
                        let profile = std::mem::take(&mut self.cloud.signing_in);
                        self.cloud.status = format!(
                        "Signed in as {profile}. Credentials stay in memory; renew when expired."
                    );
                        self.cloud.identity.clear();
                        self.check_identity();
                        // Taken first: opening another cluster drops a pending console.
                        let console = self.cloud.console_after.take();
                        match self.cloud.resume.take() {
                            // Signed in for the cluster already shown: load it where the user is.
                            Some(context) if context == self.settings.context => {
                                self.load_page(false);
                                self.load_namespaces();
                            }
                            Some(context) => self.cluster_open(context),
                            None => {}
                        }
                        if let Some(context) = console {
                            self.open_aws_console(context);
                        }
                        // The list must show this account's clusters, whatever the sign-in was for.
                        self.discover_clusters();
                    }
                    // Like a failed sign-in: nothing opens later, and the error is seen off the Cloud page too.
                    Err(e) => {
                        self.cloud.resume = None;
                        self.cloud.status = e.clone();
                        self.fail(format!("{}: {e}", kind.label()));
                    }
                }
            }
            JobKind::AwsConsole => self.say("AWS console opened in your browser."),
            JobKind::AwsIdentity => {
                self.cloud.status = match serde_json::from_str::<Value>(&s) {
                    Ok(v) => {
                        let arn = v["Arn"].as_str().unwrap_or("identity verified");
                        self.cloud.identity = arn.to_owned();
                        format!("AWS session: {arn}")
                    }
                    Err(_) => "Unable to read AWS identity".into(),
                };
            }
            JobKind::CloudDiscover => match self.cloud.parse(&s) {
                Ok(clusters) => {
                    self.cloud.clusters = clusters;
                    let skipped = self.cloud.failed_regions(&s);
                    let mut message = format!("{} cloud clusters found", self.cloud.clusters.len());
                    if !skipped.is_empty() {
                        message.push_str(&format!(
                            ". Could not list {} region(s): {}",
                            skipped.len(),
                            skipped.join(", ")
                        ));
                    }
                    self.say(message);
                }
                Err(e) => self.fail(e),
            },
            JobKind::InstallTools => {
                self.tools = tools::status();
                self.say(s);
                self.load_contexts();
            }
            JobKind::CloudConnect => {
                if let Some(import) = self.cloud.pending.take() {
                    // The profile that ran the import, not whatever is selected now.
                    if !import.profile.is_empty() {
                        self.settings
                            .aws_profiles
                            .insert(import.context.clone(), import.profile.clone());
                    }
                    if !import.cluster.account.is_empty() {
                        self.settings
                            .aws_accounts
                            .insert(import.context.clone(), import.cluster.account.clone());
                    }
                    self.load_contexts();
                    self.cluster_open(import.context);
                    self.say(if import.replaces {
                        "Cluster entry in kubeconfig replaced. Connecting…"
                    } else {
                        "Cloud credentials imported. Connecting to cluster…"
                    });
                }
            }
            JobKind::Contexts => match serde_json::from_str::<Value>(&s) {
                Ok(v) => {
                    let accounts = &self.settings.aws_accounts;
                    self.cloud.imported = kubeconfig::eks_contexts(&v)
                        .into_iter()
                        .map(|(region, name, context, account)| {
                            let account = Some(account)
                                .filter(|a| !a.is_empty())
                                .or_else(|| accounts.get(&context).cloned())
                                .unwrap_or_default();
                            (
                                cloud::Cluster {
                                    name,
                                    region,
                                    account,
                                },
                                context,
                            )
                        })
                        .collect();
                    self.cloud.aws_cli_contexts = kubeconfig::aws_cli_contexts(&v);
                    self.repoint_moved_contexts(&v);
                    self.contexts = v["contexts"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x["name"].as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut stale = None;
                    if self.settings.context.is_empty() {
                        self.settings.context = v["current-context"].as_str().unwrap_or("").into();
                    } else if !self.contexts.contains(&self.settings.context) {
                        stale = Some(self.settings.context.clone());
                        self.reset_workspace();
                        self.settings.context.clear();
                        self.page = Page::Catalog;
                        self.save();
                    }
                    // A context restored at startup opens without cluster_open, so fetch its
                    // namespaces here; later context reloads keep a list already loaded.
                    // Not while it lacks its AWS session: connecting signs in and loads them.
                    let context = self.settings.context.clone();
                    if !context.is_empty()
                        && self.namespaces == default_namespaces()
                        && !self.jobs.running(JobKind::Namespaces)
                        && !self.sign_in_for(&context, false)
                    {
                        self.load_namespaces();
                    }
                    if let Some(context) = stale {
                        self.say(format!(
                            "Saved context {context} is not in this kubeconfig; choose another."
                        ));
                    } else {
                        self.say(format!(
                            "{} cluster context(s) found. Credentials stay with kubectl.",
                            self.contexts.len()
                        ));
                    }
                }
                Err(e) => self.fail(format!("kubectl returned an unreadable kubeconfig: {e}")),
            },
            JobKind::Resources => match serde_json::from_str::<Value>(&s) {
                Ok(v) => {
                    let mut items = v["items"].as_array().cloned().unwrap_or_default();
                    if self.page.resource() == "secrets" {
                        items.iter_mut().for_each(strip_secret_payloads);
                    }
                    self.set_rows(items, false);
                    self.note(format!("{} resources loaded", self.rows.len()));
                }
                Err(e) => self.fail(format!("Invalid cluster response: {e}")),
            },
            JobKind::Namespaces => {
                if let Ok(v) = serde_json::from_str::<Value>(&s) {
                    self.namespaces = vec![ALL_NAMESPACES.into()];
                    if let Some(items) = v["items"].as_array() {
                        self.namespaces.extend(
                            items
                                .iter()
                                .filter_map(|v| v["metadata"]["name"].as_str().map(String::from)),
                        );
                    }
                }
            }
            JobKind::Helm => match serde_json::from_str::<Vec<Value>>(&s) {
                Ok(items) => {
                    self.set_rows(items, true);
                    self.note(format!("{} Helm releases loaded", self.rows.len()));
                }
                Err(e) => self.fail(format!("Invalid Helm response: {e}")),
            },
            JobKind::Detail => {
                self.invalidate_preview();
                self.detail = s;
                self.detail_loading = false;
                if self.detail_tab == Tab::Visual {
                    self.open_visual();
                }
            }
            JobKind::Pods => {
                self.pod_list_loading = false;
                match serde_json::from_str::<Value>(&s) {
                    Ok(v) => self.pod_list = v["items"].as_array().cloned().unwrap_or_default(),
                    Err(e) => self.pod_list_error = format!("Invalid cluster response: {e}"),
                }
            }
            JobKind::Logs => {
                self.logs = s;
                self.log_revision = self.log_revision.wrapping_add(1);
            }
            JobKind::Diff => {
                self.diff = if s.trim().is_empty() {
                    "No differences.".into()
                } else {
                    s
                };
            }
            JobKind::NodeMetrics => self.usage.nodes_answered(Ok(&s)),
            JobKind::PodMetrics => self.usage.pods_answered(Ok(&s)),
            JobKind::Cleanup => {
                if self.finish_cleanup().is_some() && !s.trim().is_empty() {
                    self.say("Node debug pod removed.");
                }
            }
            // History entries only (`Jobs::track`); they never finish as jobs.
            JobKind::LogFollow | JobKind::PortForward | JobKind::Shell => {}
            JobKind::Operation => {
                self.say(if s.trim().is_empty() {
                    "Command completed".into()
                } else {
                    s
                });
                self.refresh();
            }
        }
    }
    /// (name, namespace) of the selected resource; the namespace is empty when it has none.
    fn selected_id(&self) -> Option<(String, String)> {
        self.selected.as_ref().map(|v| {
            let text = |a: &Value, b: &Value| a.as_str().or(b.as_str()).unwrap_or("").to_owned();
            (
                text(&v["metadata"]["name"], &v["name"]),
                text(&v["metadata"]["namespace"], &v["namespace"]),
            )
        })
    }
    /// The selected resource's own namespace (none for cluster-scoped resources).
    fn selected_target(&self) -> Target {
        let own = self.selected_id().map(|(_, ns)| ns).unwrap_or_default();
        let namespace = if cluster_scoped(self.page.resource()) {
            String::new()
        } else if own.is_empty() {
            self.namespace.clone()
        } else {
            own
        };
        Target {
            namespace,
            ..self.target()
        }
    }
    /// kubectl arguments targeting the selected resource's own namespace.
    fn selected_base(&self) -> Vec<String> {
        let t = self.selected_target();
        kube_args(&t.context, &t.config, &t.namespace)
    }
    /// Closes the detail window together with everything that lives only for it: the log
    /// stream and the shell. Without the window nothing would ever stop them.
    fn close_detail(&mut self) {
        self.selected = None;
        self.drop_terminal_confirm();
        self.stop_terminal();
        self.stop_logs();
    }
    /// A pending shell belongs to the window it was asked for; without that window nothing
    /// would show or stop it.
    fn drop_terminal_confirm(&mut self) {
        if self.confirm.as_ref().is_some_and(|p| p.terminal) {
            self.confirm = None;
            self.typed_confirmation.clear();
        }
    }
    fn open_detail(&mut self, v: Value) {
        self.drop_terminal_confirm();
        self.stop_terminal();
        self.stop_logs();
        self.jobs.cancel(|k| {
            matches!(
                k,
                JobKind::Detail | JobKind::Logs | JobKind::Pods | JobKind::Diff
            )
        });
        self.replicas = v
            .pointer("/spec/replicas")
            .and_then(Value::as_u64)
            .unwrap_or(u64::from(DEFAULT_REPLICAS)) as u32;
        self.container = containers(&v).into_iter().next().unwrap_or_default();
        self.visual = None;
        self.visual_error.clear();
        self.selected = Some(v);
        self.detail_tab = Tab::Visual;
        self.reveal = false;
        self.detail_loading = false;
        self.detail_error.clear();
        self.detail.clear();
        self.invalidate_preview();
        self.pod_list.clear();
        self.pod_list_loading = false;
        self.pod_list_error.clear();
        self.pod_list_filter.clear();
        self.logs.clear();
        self.log_revision = self.log_revision.wrapping_add(1);
        self.log_stream_ended = false;
        self.logs_truncated = false;
        self.log_filter.clear();
        self.previous = false;
        self.follow = false;
        self.typed_confirmation.clear();
    }
    /// Lists the pods that belong to the selected resource, for the inspector's Pods tab.
    fn fetch_pods(&mut self) {
        self.pod_list.clear();
        self.pod_list_error.clear();
        let Some(v) = self.selected.clone() else {
            return;
        };
        let query = match pod_query(self.page.resource(), &v) {
            Ok(query) => query,
            Err(e) => {
                self.pod_list_error = e;
                return;
            }
        };
        if self.demo {
            self.pod_list = demo("pods")
                .into_iter()
                .filter(|p| {
                    query.namespace.is_empty() || p["metadata"]["namespace"] == query.namespace
                })
                .collect();
            return;
        }
        let mut target = self.target();
        target.namespace = if query.namespace.is_empty() {
            ALL_NAMESPACES.into()
        } else {
            query.namespace
        };
        self.pod_list_loading = true;
        self.launch_op(
            JobKind::Pods,
            KubeOp::List {
                target,
                resource: "pods",
                selector: query.selector,
            },
        );
    }
    /// Shows one pod from a Pods tab on the Pods page, with its inspector open. The namespace
    /// filter follows the pod unless it already shows every namespace, so the list holds it.
    pub(crate) fn open_pod(&mut self, pod: Value) {
        let ns = pod["metadata"]["namespace"].as_str().unwrap_or_default();
        if self.namespace != ALL_NAMESPACES && !ns.is_empty() && self.namespace != ns {
            self.namespace = ns.to_owned();
            self.helm_namespace = self.namespace.clone();
        }
        self.select_page(Page::Resource("pods"));
        self.open_detail(pod);
    }
    fn invalidate_preview(&mut self) {
        self.diff.clear();
        if let Some(id) = self.preview_error_toast.take() {
            self.toasts.retain(|toast| toast.id != id);
            // A newer toast or routine status owns the message now.
            if self.toast_seq == id && self.message_is_error {
                self.note("");
            }
        }
        // Dropping the job's receiver also discards any result awaiting the next poll.
        self.jobs.cancel(|kind| kind == JobKind::Diff);
    }
    fn fetch_yaml(&mut self) {
        self.detail_loading = false;
        self.detail_error.clear();
        if self.demo {
            self.invalidate_preview();
            self.detail = serde_json::to_string_pretty(&self.selected).unwrap_or_default();
            return;
        }
        if let Some((name, _)) = self.selected_id() {
            let op = KubeOp::Get {
                target: self.selected_target(),
                resource: self.page.resource(),
                name,
            };
            self.detail_loading = true;
            self.launch_op(JobKind::Detail, op);
        }
    }
    /// Whether the revealed secret's payloads should be fetched without the user asking:
    /// nothing is loaded, nothing is loading, and the last fetch did not fail.
    fn secret_fetch_due(&self) -> bool {
        self.detail.is_empty() && !self.detail_loading && self.detail_error.is_empty()
    }
    fn stop_logs(&mut self) {
        self.log_stream = None;
        self.jobs.cancel(|k| k == JobKind::Logs);
    }
    /// (Re)loads the selected pod's logs, streaming them when Follow is on.
    fn fetch_logs(&mut self) {
        self.stop_logs();
        self.log_stream_ended = false;
        self.logs_truncated = false;
        if self.page.resource() != "pods" {
            return;
        }
        if self.demo {
            self.logs = "[demo] Service initialized\n[demo] Health check passed\n[demo] Listening on :8080\n".into();
            self.log_revision = self.log_revision.wrapping_add(1);
            return;
        }
        let Some((name, _)) = self.selected_id() else {
            return;
        };
        let follow = self.follow && !self.previous;
        let op = KubeOp::Logs {
            target: self.selected_target(),
            pod: name,
            container: self.container.clone(),
            previous: self.previous,
            follow,
        };
        // Cleared up front so a failed reload (say, Previous with no previous container)
        // cannot leave the earlier logs looking like the answer.
        self.logs.clear();
        self.log_revision = self.log_revision.wrapping_add(1);
        if follow {
            let a = op.kubectl_args();
            let aws = self.aws_env("kubectl", &a);
            match Stream::start("kubectl", a.clone(), &self.ctx, false, &aws) {
                Ok(mut stream) => {
                    stream.track(self.jobs.track(JobKind::LogFollow, "kubectl", a));
                    self.log_stream = Some(stream);
                }
                Err(e) => self.fail(e),
            }
        } else {
            self.launch_op(JobKind::Logs, op);
        }
    }
    /// Asks for confirmation before running a cluster-changing command.
    fn confirm(&mut self, pending: Pending) {
        if self.demo {
            self.say("Demo is read-only. Connect your cluster to make changes.");
        } else if self.confirm.is_some() {
            self.fail("Finish or cancel the pending confirmation first.");
        } else if !pending.terminal && self.jobs.running(JobKind::Operation) {
            self.fail("Another operation is still running; wait for it to finish.");
        } else {
            self.typed_confirmation.clear();
            self.confirm = Some(pending);
            self.focus_confirm = true;
        }
    }
    /// Opens a shell straight away: the button itself is the user's intent, and the shell
    /// changes nothing in the cluster that outlives it.
    fn open_shell(&mut self, pending: Pending) {
        if self.demo {
            self.say("Demo is read-only. Connect your cluster to open a shell.");
        } else {
            self.drop_terminal_confirm();
            self.run_confirmed(pending);
        }
    }
    fn run_confirmed(&mut self, pending: Pending) {
        if pending.terminal {
            let aws = self.aws_env(pending.program, &pending.args);
            match terminal::Session::start(&self.ctx, &binary(pending.program), &pending.args, &aws)
            {
                Ok(mut session) => {
                    self.stop_terminal();
                    session.track(self.jobs.track(
                        JobKind::Shell,
                        pending.program,
                        pending.args.clone(),
                    ));
                    self.terminal = Some(session);
                    self.detail_tab = Tab::Shell;
                    if let Some(node) = pending.debug_node {
                        // The pod lives where the command ran, not where settings point now.
                        self.debug_node = Some(node);
                        self.debug_context =
                            flag_value(&pending.args, "--context").unwrap_or_default();
                        self.debug_config =
                            flag_value(&pending.args, "--kubeconfig").unwrap_or_default();
                        self.debug_aws = aws;
                    }
                }
                Err(error) => self.fail(format!("Cannot start terminal: {error}")),
            }
        } else {
            self.launch(
                JobKind::Operation,
                pending.program,
                pending.args,
                pending.input,
            );
        }
    }
    fn stop_terminal(&mut self) {
        // Read the pod name before the session (and its reader) goes away.
        self.queue_debug_cleanup();
        self.terminal = None;
    }
    /// Removes the pod `kubectl debug node/...` created for the ending node shell: exactly the
    /// pod kubectl announced, never other `node-debugger-*` pods (a teammate's, another node's
    /// or a newer shell's). The cluster is the one the shell's command targeted. Only one
    /// cleanup runs at a time; a shell that ends during another waits in `pending_cleanups`.
    fn queue_debug_cleanup(&mut self) {
        if let Some(pod) = self.take_debug_pod() {
            self.pending_cleanups.push(pod);
        }
        self.start_next_cleanup();
    }
    /// The debug pod of the node shell, if one is running; the shell is then no longer tracked.
    fn take_debug_pod(&mut self) -> Option<DebugPod> {
        let node = self.debug_node.take()?;
        let context = std::mem::take(&mut self.debug_context);
        let config = std::mem::take(&mut self.debug_config);
        let aws = std::mem::take(&mut self.debug_aws);
        let name = self
            .terminal
            .as_ref()
            .and_then(terminal::Session::debug_pod);
        match name.filter(|name| is_node_debug_pod(&node, name)) {
            Some(name) => Some(DebugPod {
                name,
                context,
                config,
                aws,
            }),
            None => {
                self.fail(format!(
                    "kubectl did not report a debug pod for the node shell on {node}, so none was deleted; if one was created, remove the node-debugger-{node}-… pod in the {DEBUG_NAMESPACE} namespace."
                ));
                None
            }
        }
    }
    fn start_next_cleanup(&mut self) {
        if self.cleanup.is_some() || self.pending_cleanups.is_empty() {
            return;
        }
        let pod = self.pending_cleanups.remove(0);
        self.jobs.start(
            &self.ctx,
            JobKind::Cleanup,
            "kubectl",
            pod.delete_args(),
            None,
            pod.aws.clone(),
        );
        self.cleanup = Some(pod);
    }
    /// Each deletion is independent. Return the finished target for error reporting.
    fn finish_cleanup(&mut self) -> Option<DebugPod> {
        let finished = self.cleanup.take()?;
        self.start_next_cleanup();
        Some(finished)
    }
    fn start_forward(&mut self) {
        if self.demo {
            self.say("Port forwarding needs a live cluster.");
            return;
        }
        let (Ok(local), Ok(remote)) = (
            self.port_local.parse::<u16>(),
            self.port_remote.parse::<u16>(),
        ) else {
            self.fail("Ports must be numbers from 1 to 65535.");
            return;
        };
        if local == 0 || remote == 0 {
            self.fail("Port zero is not allowed.");
            return;
        }
        if let Some((name, _)) = self.selected_id() {
            let mut a = self.selected_base();
            a.extend([
                "port-forward".into(),
                format!("{}/{name}", self.page.resource()),
                format!("{local}:{remote}"),
                "--address=127.0.0.1".into(),
            ]);
            let aws = self.aws_env("kubectl", &a);
            match Stream::start("kubectl", a.clone(), &self.ctx, true, &aws) {
                Ok(mut stream) => {
                    stream.track(self.jobs.track(JobKind::PortForward, "kubectl", a));
                    self.forwards.push(Forward {
                        name,
                        context: if self.settings.context.is_empty() {
                            "(current context)".into()
                        } else {
                            self.settings.context.clone()
                        },
                        address: forward_address(local, remote),
                        stream,
                    });
                    self.say("Forward started; check its status under Port Forwards.");
                }
                Err(e) => self.fail(e),
            }
        }
    }
    /// Drops everything tied to the current cluster: detail window, shell, logs, forwards and
    /// cached metrics. Callers then set the new cluster or leave the workspace empty.
    fn reset_workspace(&mut self) {
        // Every pending command was built for the old cluster.
        if self.confirm.take().is_some() {
            self.typed_confirmation.clear();
            self.say("The pending confirmation was cancelled because the cluster changed.");
        }
        self.jobs.cancel_views();
        self.watch = None;
        self.watch_refused.clear();
        // The namespace list is not a view job, but it belongs to the cluster being left.
        self.jobs.cancel(|k| k == JobKind::Namespaces);
        self.close_detail();
        self.forwards.clear();
        self.demo = false;
        self.namespace = ALL_NAMESPACES.into();
        self.namespaces = default_namespaces();
        self.helm_namespace.clear();
        self.usage = metrics::Usage::default();
        self.search.clear();
        self.rows.clear();
        self.visible.clear();
        self.detail.clear();
        self.invalidate_preview();
        self.log_filter.clear();
        self.logs.clear();
        self.log_revision = self.log_revision.wrapping_add(1);
        self.logs_truncated = false;
        self.log_stream_ended = false;
    }
    /// Pure state transition used by tests and by [`cluster_open`].
    fn switch_cluster_state(&mut self, context: String) {
        // The console waiting for a sign-in or a browser choice was for the cluster left.
        self.cloud.console_after = None;
        self.browser_prompt = None;
        // Keep the reply channel only when opening the sign-in's own cluster.
        if self.cloud.resume.as_deref() != Some(&context)
            && (self.cloud.resume.is_some()
                || self.mfa_prompt.is_some()
                || self.mfa_requests.is_some())
        {
            self.mfa_prompt = None;
            self.mfa_requests = None;
            self.cloud.resume = None;
            self.jobs.cancel(JobKind::is_sign_in);
            self.cloud.status = "Sign-in cancelled: another cluster was opened.".into();
        }
        self.reset_workspace();
        self.settings.context = context;
        self.page = Page::Overview;
    }
    /// True when `context` was imported from AWS and the session is not for its profile.
    /// With `start`, signs in to that profile and comes back to `context` afterwards,
    /// instead of failing and sending the user to the Cloud page.
    fn sign_in_for(&mut self, context: &str, start: bool) -> bool {
        let wanted = self.settings.aws_profiles.get(context).map(String::as_str);
        let Some(profile) =
            cloud::login_needed(wanted, &aws_session_state(), &aws_session_profile())
        else {
            return false;
        };
        let waiting =
            self.cloud.resume.as_deref() == Some(context) && self.jobs.running(JobKind::AwsSignIn);
        if start && !waiting {
            self.cloud.profile = profile.clone();
            self.cloud.resume = Some(context.to_owned());
            // aws_sign_in says what the sign-in needs from the user.
            self.aws_sign_in();
        }
        true
    }
    fn cluster_open(&mut self, context: String) {
        if self.sign_in_for(&context, true) {
            return;
        }
        self.switch_cluster_state(context);
        self.save();
        self.refresh();
        self.load_namespaces();
    }
    /// Fetches the namespace selector's list for the open cluster.
    fn load_namespaces(&mut self) {
        let op = KubeOp::List {
            selector: None,
            target: self.target(),
            resource: "namespaces",
        };
        self.launch_op(JobKind::Namespaces, op);
    }
    /// Opens the settings dialog with a fresh draft, so closing without saving keeps the old path.
    fn open_settings(&mut self) {
        self.settings_config_draft = self.settings.config.clone();
        self.settings_tool_drafts = tools::TOOLS.map(|name| {
            self.settings
                .tool_paths
                .get(name)
                .cloned()
                .unwrap_or_default()
        });
        self.settings_open = true;
    }
    /// Global keys: Cmd/Ctrl+K palette, Cmd+, settings, `[` rail labels, Cmd/Ctrl+1..9 pages.
    /// Ignored while a confirmation is pending or when the settings dialog is open (so an
    /// unsaved draft is not discarded).
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.confirm.is_some() || self.settings_open {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)) {
            self.toggle_palette();
        }
        if self.palette.open {
            self.palette_keys(ctx);
            return;
        }
        let command_comma = ctx
            .input(|i| i.modifiers.command && !i.modifiers.alt && i.key_pressed(egui::Key::Comma));
        if command_comma {
            self.open_settings();
        }
        if !ctx.wants_keyboard_input()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::OpenBracket))
        {
            self.rail_expanded = !self.rail_expanded;
        }
        use egui::Key::*;
        for (n, key) in [Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9]
            .into_iter()
            .enumerate()
        {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, key)) {
                let page = Page::from_key(QUICK_PAGES[n]);
                if page != self.page {
                    self.select_page(page);
                }
            }
        }
    }
    /// Commits the connection draft. The workspace is reset because every resource in it belonged
    /// to the previous kubeconfig and must not be acted on against the new one.
    fn commit_settings(&mut self) {
        self.reset_workspace();
        self.settings.config = expand_path(self.settings_config_draft.trim());
        for (name, draft) in tools::TOOLS.iter().zip(&self.settings_tool_drafts) {
            match expand_path(draft) {
                path if path.is_empty() => self.settings.tool_paths.remove(*name),
                path => self.settings.tool_paths.insert((*name).into(), path),
            };
        }
        self.use_tool_paths();
        self.settings.context.clear();
        self.save();
        self.page = Page::Catalog;
    }
    /// Points kubectl and Helm at the paths saved in Settings and re-checks what is missing.
    fn use_tool_paths(&mut self) {
        for name in tools::TOOLS {
            let path = self
                .settings
                .tool_paths
                .get(name)
                .map_or("", |p| p.as_str());
            tools::choose(name, path);
        }
        self.tools = tools::status();
    }
    fn apply_settings(&mut self) {
        self.commit_settings();
        self.load_contexts();
    }
    fn title(&self) -> String {
        CATEGORIES
            .iter()
            .flat_map(|(_, items)| items.iter())
            .find(|(_, key)| Page::from_key(key) == self.page)
            .map(|(label, _)| (*label).into())
            .unwrap_or_else(|| "All clusters".into())
    }
    /// Pulls streamed output into the UI and reacts to finished child processes.
    fn pump_streams(&mut self) {
        if let Some(mut stream) = self.log_stream.take() {
            let before = self.logs.len();
            let (truncated, ended) = stream.drain_final(&mut self.logs, LOG_CAP);
            self.logs_truncated |= truncated;
            if self.logs.len() != before || truncated {
                self.log_revision = self.log_revision.wrapping_add(1);
            }
            if !ended {
                self.log_stream = Some(stream);
            } else {
                drop(stream);
                self.log_stream_ended = true;
                self.say("Log stream ended. Press Load logs to restart.");
            }
        }
        for forward in &mut self.forwards {
            forward.stream.discard();
            // Reaps a forward that died by itself, which ends its history entry.
            forward.stream.running();
        }
        if self.terminal.as_mut().is_some_and(|t| t.finished()) {
            self.queue_debug_cleanup();
        }
    }
}
impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frames += 1;
        let size = ctx.input(|i| i.screen_rect.size());
        if size.x > 0.0 && size.y > 0.0 {
            self.window_size = [size.x, size.y];
        }
        self.poll();
        self.pump_watch();
        self.pump_streams();
        self.expire_toasts();
        self.handle_shortcuts(ctx);
        if self.auto_refresh
            && self.last_refresh.elapsed() > Duration::from_secs(10)
            && !self.jobs.busy()
        {
            self.refresh()
        }
        self.top(ctx);
        self.sidebar(ctx);
        self.details(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG).inner_margin(22.))
            .show(ctx, |ui| {
                if self.confirm.is_some() {
                    ui.disable();
                }
                self.central(ui);
            });
        self.windows(ctx);
        self.command_history_window(ctx);
        self.tools_window(ctx);
        self.toasts_ui(ctx);
        self.palette_ui(ctx);
        if let Some(path) = self.screenshot.clone() {
            for event in ctx.input(|i| i.events.clone()) {
                if let egui::Event::Screenshot { image, .. } = event {
                    if let Some(parent) = std::path::Path::new(&path).parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let bytes: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                    if let Err(e) = image::save_buffer(
                        &path,
                        &bytes,
                        image.size[0] as u32,
                        image.size[1] as u32,
                        image::ColorType::Rgba8,
                    ) {
                        eprintln!("Screenshot failed: {e}");
                    }
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            if self.frames >= 120 {
                let started = match self.screenshot_started {
                    Some(started) => started,
                    None => {
                        let started = Instant::now();
                        self.screenshot_started = Some(started);
                        started
                    }
                };
                // Give the initial context/resource jobs a chance to finish, but never wait
                // forever for a cluster that is unreachable.
                if !self.shot_sent
                    && (!self.jobs.busy() || started.elapsed() > Duration::from_secs(10))
                {
                    self.shot_sent = true;
                    self.screenshot_deadline = Some(Instant::now() + Duration::from_secs(5));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                        egui::UserData::default(),
                    ));
                }
            }
            if self
                .screenshot_deadline
                .is_some_and(|deadline| Instant::now() > deadline)
            {
                eprintln!("Screenshot was not delivered by the platform; closing.");
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
        } else {
            // Job and stream threads wake the UI themselves; this covers timers only.
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}
impl Drop for App {
    fn drop(&mut self) {
        // Persist the last window size before tearing anything down. Tests never touch the
        // real profile (they run with cfg(test)).
        #[cfg(not(test))]
        {
            self.settings.window_size = Some(self.window_size);
            let _ = self.settings.save_to(&self.settings_path);
        }
        // A test may unwind with synthetic cleanup targets still queued.
        if cfg!(test) {
            return;
        }
        // Stop the shell before deleting its debug pod; fields would otherwise drop after this.
        let mut targets: Vec<DebugPod> = self.take_debug_pod().into_iter().collect();
        self.terminal = None;
        targets.extend(self.cleanup.take());
        targets.append(&mut self.pending_cleanups);
        targets.dedup();
        let never = std::sync::atomic::AtomicBool::new(false);
        // Best effort and quick: the UI is already closing.
        for pod in targets {
            let _ = run_config_with_timeout(
                "kubectl",
                &pod.delete_args(),
                None,
                &never,
                Some(6),
                &pod.aws,
            );
        }
    }
}
fn app_icon() -> egui::IconData {
    let img = image::load_from_memory(include_bytes!("../assets/icon.png"))
        .expect("bundled icon is a valid PNG")
        .resize(128, 128, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    egui::IconData {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    }
}
/// The Pesto "P" logo mark, drawn in the title bar and cluster rail.
fn load_mark(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(include_bytes!("../assets/mark.png"))
        .ok()?
        .into_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture("pesto-mark", color, egui::TextureOptions::LINEAR))
}
/// This executable's path, for the kubeconfig exec plugin.
fn pesto_exe() -> Result<String, String> {
    std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map(|path| path.to_string_lossy().into_owned())
        .map_err(|e| format!("Cannot find Pesto's own executable: {e}"))
}
/// Marks where the PATH starts in the login shell's output, after anything its rc files print.
const SHELL_PATH_MARK: &str = "__PESTO_PATH__";
/// PATH as the user's login shell sets it (rc files included), or nothing if the shell
/// cannot answer within a few seconds. Only needed when started outside a terminal.
fn login_shell_path() -> Option<String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let shell = std::env::var_os("SHELL").filter(|s| !s.is_empty())?;
    let mut child = Command::new(shell)
        .args([
            "-i",
            "-l",
            "-c",
            &format!("printf '{SHELL_PATH_MARK}%s' \"$PATH\""),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let started = Instant::now();
    while child.try_wait().ok()?.is_none() {
        if started.elapsed() > Duration::from_secs(3) {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    shell_path_from(&out)
}
fn shell_path_from(output: &str) -> Option<String> {
    let (_, path) = output.rsplit_once(SHELL_PATH_MARK)?;
    Some(path.trim_end_matches(['\n', '\r']).to_owned()).filter(|p| !p.is_empty())
}
/// Search order: the login shell's PATH, then the inherited one, then the usual install
/// folders as a fallback, and last the app's own tools so user installs always win.
fn merged_path(
    shell: Option<&str>,
    inherited: Option<&std::ffi::OsStr>,
) -> Vec<std::path::PathBuf> {
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    let mut extra: Vec<std::path::PathBuf> = shell
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    extra.extend(
        inherited
            .map(|p| std::env::split_paths(p).collect::<Vec<_>>())
            .unwrap_or_default(),
    );
    extra.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(Into::into));
    if let Some(home) = std::env::var_os("HOME") {
        let home = std::path::PathBuf::from(home);
        extra.push(home.join(".local/bin"));
        extra.push(home.join("bin"));
    }
    extra.extend(tools::tools_dir());
    for path in extra {
        if !path.as_os_str().is_empty() && !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}
fn extend_path() {
    // A terminal already handed us the shell's PATH; asking the shell again only costs time.
    let shell = std::env::var_os("TERM")
        .is_none()
        .then(login_shell_path)
        .flatten();
    let paths = merged_path(shell.as_deref(), std::env::var_os("PATH").as_deref());
    if let Ok(path) = std::env::join_paths(paths) {
        std::env::set_var("PATH", path);
    }
}
fn main() -> eframe::Result {
    // kubectl runs `pesto eks get-token …` for clusters Pesto imported: answer and exit,
    // without a window or the network.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("eks") {
        let code = match aws::exec_credential(&args[1..], |k| std::env::var(k).ok(), now_secs()) {
            Ok(credential) => {
                println!("{}", credential.as_str());
                0
            }
            Err(e) => {
                eprintln!("pesto: {e}");
                1
            }
        };
        std::process::exit(code);
    }
    // Finder does not inherit a Terminal's search paths.
    if cfg!(target_os = "macos") {
        extend_path();
    }
    let (startup_settings, startup_problem) = Settings::load_from(&Settings::path());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_decorations(true)
            .with_titlebar_buttons_shown(true)
            .with_title_shown(false)
            .with_fullsize_content_view(true)
            .with_inner_size(saved_window_size(&startup_settings))
            .with_min_inner_size([960., 640.])
            .with_icon(std::sync::Arc::new(app_icon())),
        ..Default::default()
    };
    eframe::run_native(
        "Pesto",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, startup_settings, startup_problem)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_reads_log_the_same_kubectl_commands() {
        let mut app = App::default();
        // A kubeconfig that does not exist, so the commands started here fail at once.
        app.settings.config = "/nonexistent/pesto-test-kubeconfig".into();
        app.settings.context = "prod".into();
        app.namespace = "web".into();
        app.page = Page::Resource("deployments");
        app.load_page(false);
        app.load_namespaces();
        let lines: Vec<String> = app.jobs.history().iter().map(|r| r.display()).collect();
        app.jobs.cancel(|_| true);
        let base = "kubectl --kubeconfig /nonexistent/pesto-test-kubeconfig --context prod -n web --request-timeout=15s";
        assert_eq!(
            lines,
            [
                format!("{base} get deployments -o json"),
                format!("{base} get namespaces -o json"),
            ]
        );
    }
    fn app_with_pod() -> App {
        let mut app = App::default();
        app.demo = true;
        app.page = Page::Resource("pods");
        app.open_detail(demo("pods")[0].clone());
        app
    }
    #[test]
    fn a_namespace_lists_its_pods_and_a_click_opens_one_on_the_pods_page() {
        let mut app = App::default();
        app.demo = true;
        app.namespace = "default".into();
        app.page = Page::Resource("namespaces");
        app.open_detail(serde_json::json!({"metadata":{"name":"production"}}));
        let tabs: Vec<Tab> = app.inspector_tabs().into_iter().map(|t| t.0).collect();
        assert!(tabs.contains(&Tab::Pods));
        assert!(!tabs.contains(&Tab::Shell) && !tabs.contains(&Tab::Logs));
        app.select_tab(Tab::Pods);
        assert_eq!(app.pod_list.len(), demo("pods").len());
        let pod = app.pod_list[1].clone();
        app.open_pod(pod.clone());
        assert!(app.page == Page::Resource("pods"));
        assert_eq!(app.namespace, "production");
        assert_eq!(app.selected.as_ref(), Some(&pod));
        assert!(app.detail_tab == Tab::Visual);
    }
    #[test]
    fn yaml_editor_is_visible_below_view_switch() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = app_with_pod();
        app.detail_tab = Tab::Yaml;
        app.fetch_yaml();
        let mut visible = false;
        for _ in 0..3 {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280., 820.),
                    )),
                    ..Default::default()
                },
                |ctx| app.details(ctx),
            );
            visible = output.shapes.iter().any(|shape| {
                if let egui::epaint::Shape::Text(text) = &shape.shape {
                    text.galley.text().contains("metadata")
                        && shape
                            .clip_rect
                            .intersects(text.galley.rect.translate(text.pos.to_vec2()))
                } else {
                    false
                }
            });
        }
        assert!(
            visible,
            "The manifest must be visible inside the dialog clip rectangle"
        );
    }
    #[test]
    fn a_restored_context_loads_its_namespaces() {
        let mut app = App::default();
        app.settings_path = std::env::temp_dir()
            .join(format!("pesto-test-ns-{}", std::process::id()))
            .join("settings.json");
        app.settings.context = "c".into();
        app.job_done(JobKind::Contexts, r#"{"contexts":[{"name":"c"}]}"#.into());
        assert!(app.jobs.running(JobKind::Namespaces));
        // Changing page while it loads must not drop it.
        app.select_page(Page::Resource("pods"));
        assert!(app.jobs.running(JobKind::Namespaces));
        // Leaving the cluster does, so its list cannot land on the next one.
        app.switch_cluster_state("other".into());
        assert!(!app.jobs.running(JobKind::Namespaces));
    }
    #[test]
    fn a_failed_secret_fetch_is_not_retried_by_itself() {
        let mut app = App::default();
        app.page = Page::Resource("secrets");
        app.open_detail(serde_json::json!({"kind":"Secret","metadata":{"name":"s"}}));
        assert!(app.secret_fetch_due());
        app.detail_loading = true;
        app.job_failed(JobKind::Detail, "Error from server (NotFound)\n".into());
        assert!(!app.detail_loading && !app.secret_fetch_due());
        assert_eq!(app.detail_error, "Error from server (NotFound)");
        // Selecting another resource allows a new fetch.
        app.open_detail(serde_json::json!({"kind":"Secret","metadata":{"name":"t"}}));
        assert!(app.secret_fetch_due());
    }
    #[test]
    fn cluster_scoped_selection_has_no_namespace() {
        let mut app = App::default();
        app.settings.context = "c".into();
        app.page = Page::Resource("nodes");
        app.selected = Some(serde_json::json!({"metadata":{"name":"n1"}}));
        assert!(!app.selected_base().contains(&"-n".into()));
        app.page = Page::Resource("pods");
        app.selected = Some(serde_json::json!({"metadata":{"name":"p","namespace":"web"}}));
        assert!(app.selected_base().windows(2).any(|w| w == ["-n", "web"]));
    }
    #[test]
    fn switching_cluster_resets_state_without_touching_disk() {
        let dir = std::env::temp_dir().join(format!("pesto-test-switch-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut app = App::default();
        app.settings_path = path.clone();
        app.settings.context = "old".into();
        app.namespace = "old-only".into();
        app.selected = Some(serde_json::json!({"metadata":{"name":"p"}}));
        app.switch_cluster_state("other".into());
        assert_eq!(app.namespace, ALL_NAMESPACES);
        assert_eq!(app.page, Page::Overview);
        assert_eq!(app.settings.context, "other");
        assert!(app.selected.is_none() && app.rows.is_empty());
        assert!(!path.exists(), "a state transition must not write settings");
        app.confirm(Pending::kubectl("first", vec!["get".into()]));
        app.confirm(Pending::kubectl("second", vec!["get".into()]));
        assert_eq!(app.confirm.as_ref().unwrap().label, "first");
        assert!(app.message_is_error);
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn applying_connection_settings_resets_the_workspace_and_saves() {
        let dir = std::env::temp_dir().join(format!("pesto-test-commit-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut app = App::default();
        app.settings_path = path.clone();
        app.settings.context = "old".into();
        app.settings_config_draft = "~/custom-kubeconfig".into();
        app.page = Page::Overview;
        app.selected = Some(serde_json::json!({"metadata":{"name":"p"}}));
        app.commit_settings();
        assert_eq!(app.page, Page::Catalog);
        assert!(app.settings.context.is_empty());
        assert!(app.selected.is_none());
        assert!(app.settings.config.ends_with("/custom-kubeconfig"));
        let saved: Settings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.config, app.settings.config);
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn leaving_a_page_stops_the_shell_and_log_stream() {
        let ctx = egui::Context::default();
        let mut app = app_with_pod();
        let sleep = || vec!["-c".to_owned(), "sleep 30".to_owned()];
        let aws = AwsEnv::default();
        app.terminal = Some(terminal::Session::start(&ctx, "/bin/sh", &sleep(), &aws).unwrap());
        app.log_stream = Some(Stream::start("/bin/sh", sleep(), &ctx, false, &aws).unwrap());
        app.select_page(Page::Cloud);
        assert!(app.terminal.is_none() && app.log_stream.is_none() && app.selected.is_none());
    }
    #[test]
    fn reloading_logs_clears_the_previous_answer_first() {
        let mut app = app_with_pod();
        app.demo = false;
        // A kubeconfig that does not exist, so the reload can only fail.
        app.settings.config = "/nonexistent/pesto-test-kubeconfig".into();
        app.settings.context = "c".into();
        app.logs = "current container logs".into();
        app.previous = true;
        app.fetch_logs();
        assert!(app.logs.is_empty());
        app.stop_logs();
    }
    #[test]
    fn creating_resources_does_not_force_the_toolbar_namespace() {
        let mut app = App::default();
        app.settings.context = "c".into();
        app.namespace = "production".into();
        let args = app.manifest_args();
        assert!(!args.contains(&"-n".into()));
        assert!(args.ends_with(&["apply".into(), "-f".into(), "-".into()]));
    }
    #[test]
    fn helm_uninstall_targets_the_selected_release_not_the_install_form() {
        let mut app = App::default();
        app.settings.context = "c".into();
        app.page = Page::Helm;
        app.selected = Some(serde_json::json!({"name":"web","namespace":"prod"}));
        app.helm_release = "typed-by-hand".into();
        app.helm_action("uninstall");
        let pending = app.confirm.as_ref().expect("a confirmation is requested");
        assert_eq!(pending.confirm_word.as_deref(), Some("web"));
        assert!(pending
            .args
            .starts_with(&["uninstall".into(), "web".into()]));
        assert_eq!(app.helm_release, "typed-by-hand");
    }
    #[test]
    fn settings_are_saved_through_a_temporary_file() {
        let dir = std::env::temp_dir().join(format!("pesto-test-save-{}", std::process::id()));
        let path = dir.join("settings.json");
        let settings = Settings {
            config: "/k".into(),
            context: "c".into(),
            favorites: vec!["c".into()],
            window_size: Some([1111., 777.]),
            aws_profiles: Default::default(),
            aws_accounts: Default::default(),
            api_reads: true,
            console_browser: Some("org.mozilla.firefox".into()),
            console_containers: true,
            container_addon: browser::ContainerAddon::OpenUrlInContainer,
            sso_browser: Some("com.apple.Safari".into()),
            sso_device_code: true,
            tool_paths: [("kubectl".into(), "/opt/kubectl".into())].into(),
        };
        settings.save_to(&path).unwrap();
        let loaded: Settings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((loaded.context.as_str(), loaded.favorites.len()), ("c", 1));
        assert!(loaded.api_reads);
        assert_eq!(loaded.tool_paths["kubectl"], "/opt/kubectl");
        // Settings saved before API reads existed load with them off.
        let old: Settings = serde_json::from_str(r#"{"config":"","context":"c"}"#).unwrap();
        assert!(!old.api_reads);
        assert!(old.tool_paths.is_empty());
        assert_eq!(loaded.window_size, Some([1111., 777.]));
        assert_eq!(
            (
                loaded.console_browser.as_deref(),
                loaded.console_containers,
                loaded.container_addon
            ),
            (
                Some("org.mozilla.firefox"),
                true,
                browser::ContainerAddon::OpenUrlInContainer
            )
        );
        assert_eq!(
            (loaded.sso_browser.as_deref(), loaded.sso_device_code),
            (Some("com.apple.Safari"), true)
        );
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn opening_another_cluster_cancels_the_pending_sign_in() {
        let mut app = App::default();
        app.cloud.resume = Some("eks-prod".into());
        app.switch_cluster_state("kind-dev".into());
        assert!(app.cloud.resume.is_none());
        assert_eq!(app.settings.context, "kind-dev");
        // Opening the very cluster the sign-in is for keeps it.
        app.cloud.resume = Some("eks-prod".into());
        app.switch_cluster_state("eks-prod".into());
        assert_eq!(app.cloud.resume.as_deref(), Some("eks-prod"));
    }
    #[test]
    fn switching_away_disconnects_the_pending_mfa_request() {
        let mut app = App::default();
        let (tx, rx) = std::sync::mpsc::channel();
        app.mfa_requests = Some(rx);
        app.cloud.resume = Some("eks-prod".into());
        app.switch_cluster_state("eks-prod".into());
        assert!(app.mfa_requests.is_some());
        app.switch_cluster_state("kind-dev".into());
        let (reply, _) = std::sync::mpsc::channel();
        assert!(tx
            .send(credentials::MfaRequest {
                serial: "device".into(),
                reply
            })
            .is_err());
    }
    #[test]
    fn an_aws_context_without_its_session_waits_for_sign_in() {
        let mut app = App::default();
        app.settings.context = "prod-main".into();
        app.settings
            .aws_profiles
            .insert("prod-main".into(), "prod".into());
        app.page = Page::Resource("pods");
        let _guard = backend::tests::AWS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        backend::clear_aws_session();
        // A timed refresh neither runs kubectl without credentials nor opens a sign-in.
        app.refresh();
        assert!(!app.jobs.running(JobKind::Resources));
        assert!(!app.jobs.running(JobKind::AwsSignIn) && app.cloud.resume.is_none());
        assert!(app.sign_in_for("prod-main", false));
        assert!(
            !app.sign_in_for("kind-dev", false),
            "contexts without a profile need nothing"
        );
    }
    #[test]
    fn a_second_debug_cleanup_waits_instead_of_consuming_the_new_shell() {
        let mut app = App::default();
        let running = DebugPod {
            name: "node-debugger-node-1-aaaaa".into(),
            context: "cluster".into(),
            config: "/k".into(),
            aws: AwsEnv::default(),
        };
        app.cleanup = Some(running.clone());
        let waiting = DebugPod {
            name: "node-debugger-node-1-bbbbb".into(),
            ..running.clone()
        };
        app.pending_cleanups.push(waiting.clone());
        app.start_next_cleanup();
        assert_eq!(
            app.cleanup,
            Some(running),
            "the running cleanup is untouched"
        );
        assert_eq!(app.pending_cleanups, vec![waiting]);
    }
    #[test]
    fn failed_debug_cleanup_advances_the_queue_and_keeps_the_error_visible() {
        let mut app = App::default();
        let failed = DebugPod {
            name: "node-debugger-node-1-aaaaa".into(),
            context: "first-cluster".into(),
            config: "/first".into(),
            aws: AwsEnv::default(),
        };
        let waiting = DebugPod {
            name: "node-debugger-node-2-bbbbb".into(),
            context: "second-cluster".into(),
            config: "/second".into(),
            aws: AwsEnv::default(),
        };
        app.cleanup = Some(failed.clone());
        app.pending_cleanups.push(waiting.clone());
        app.job_failed(JobKind::Cleanup, "Forbidden".into());
        assert_eq!(app.cleanup.as_ref(), Some(&waiting));
        assert!(app.pending_cleanups.is_empty());
        assert_eq!(app.jobs.history().len(), 1);
        assert_eq!(app.jobs.history()[0].args, waiting.delete_args());

        let start = Instant::now();
        while app.jobs.running(JobKind::Cleanup) && start.elapsed() < Duration::from_secs(5) {
            app.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.cleanup.is_none());
        assert_eq!(app.jobs.history().len(), 1);
        assert_eq!(app.jobs.history()[0].status, jobs::CommandStatus::Ok);
        assert!(app.toasts.iter().any(|t| t.error
            && t.text.contains(&failed.name)
            && t.text.contains(&failed.context)
            && t.text.contains(DEBUG_NAMESPACE)
            && t.text.contains("Forbidden")));
    }

    #[test]
    fn debug_cleanup_deletes_only_the_announced_pod_in_the_shells_cluster() {
        let pod = DebugPod {
            name: "node-debugger-minikube-x7k2q".into(),
            context: "a".into(),
            config: "/ka".into(),
            aws: AwsEnv::default(),
        };
        let a = pod.delete_args();
        assert_eq!(flag_value(&a, "--context").as_deref(), Some("a"));
        assert_eq!(flag_value(&a, "--kubeconfig").as_deref(), Some("/ka"));
        assert!(a.contains(&"pod/node-debugger-minikube-x7k2q".to_owned()));
        assert!(a.contains(&"--ignore-not-found".to_owned()));
        // Exactly one pod is named: no prefix matching.
        assert_eq!(a.iter().filter(|x| x.contains("node-debugger")).count(), 1);
        assert!(is_node_debug_pod(
            "minikube",
            "node-debugger-minikube-x7k2q"
        ));
        assert!(!is_node_debug_pod(
            "minikube",
            "node-debugger-minikube-m02-x7k2q"
        ));
        assert!(!is_node_debug_pod("minikube", "redis-primary-0"));
    }
    #[test]
    fn node_shell_cleanup_is_pinned_to_the_commands_cluster() {
        let mut app = App::default();
        app.settings.context = "b".into();
        app.settings.config = "/kb".into();
        let args = kube_args("a", "/ka", DEBUG_NAMESPACE);
        assert_eq!(flag_value(&args, "--context").as_deref(), Some("a"));
        assert_eq!(flag_value(&args, "--kubeconfig").as_deref(), Some("/ka"));
        // Without a shell that announced its pod, nothing is deleted and the user is told.
        app.debug_node = Some("minikube".into());
        app.debug_context = "a".into();
        app.queue_debug_cleanup();
        assert!(app.cleanup.is_none() && app.pending_cleanups.is_empty());
        assert!(app.message_is_error && app.message.contains("node-debugger-minikube-"));
    }
    #[test]
    fn switching_cluster_or_closing_the_window_drops_a_pending_shell() {
        let mut app = App::default();
        app.confirm = Some(Pending::kubectl("Open node shell", vec![]).terminal());
        app.close_detail();
        assert!(app.confirm.is_none());
        app.confirm = Some(Pending::kubectl("Scale", vec![]));
        app.close_detail();
        assert!(app.confirm.is_some(), "only shells are tied to the window");
        app.switch_cluster_state("b".into());
        assert!(
            app.confirm.is_none(),
            "commands built for the old cluster are dropped"
        );
    }
    #[test]
    fn unreadable_settings_are_backed_up_without_overwriting_the_previous_backup() {
        let dir = std::env::temp_dir().join(format!("pesto-test-bak-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{not json").unwrap();
        let (settings, problem) = Settings::load_from(&path);
        assert!(problem.is_some() && settings.context.is_empty());
        assert!(path.with_extension("json.bak").exists());
        std::fs::write(&path, "{not json again").unwrap();
        let _ = Settings::load_from(&path);
        assert!(path.with_extension("json.bak.1").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn login_shell_path_comes_first_and_the_fixed_folders_stay() {
        assert_eq!(
            shell_path_from("motd from .zshrc\n__PESTO_PATH__/Users/me/.krew/bin:/usr/bin\n")
                .as_deref(),
            Some("/Users/me/.krew/bin:/usr/bin")
        );
        assert_eq!(shell_path_from("no marker"), None);
        assert_eq!(shell_path_from("__PESTO_PATH__"), None);
        let merged = merged_path(
            Some("/opt/local/bin:/usr/bin"),
            Some(std::ffi::OsStr::new("/usr/bin:/bin")),
        );
        let at = |p: &str| {
            merged
                .iter()
                .position(|x| x == std::path::Path::new(p))
                .unwrap()
        };
        assert_eq!(at("/opt/local/bin"), 0);
        assert!(at("/usr/bin") < at("/opt/homebrew/bin"));
        assert_eq!(
            merged
                .iter()
                .filter(|p| p.as_os_str() == "/usr/bin")
                .count(),
            1
        );
        // Without a shell answer the fixed list is still there.
        assert!(merged_path(None, None)
            .iter()
            .any(|p| p.as_os_str() == "/opt/homebrew/bin"));
    }
    #[test]
    fn saved_window_size_is_sane() {
        let mut settings = Settings::default();
        assert_eq!(saved_window_size(&settings), [1280., 820.]);
        settings.window_size = Some([1100., 700.]);
        assert_eq!(saved_window_size(&settings), [1100., 700.]);
        settings.window_size = Some([10., f32::NAN]);
        assert_eq!(saved_window_size(&settings), [1280., 820.]);
    }
    #[test]
    fn command_comma_opens_settings() {
        let ctx = egui::Context::default();
        let mut app = App::default();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280., 820.),
                )),
                modifiers: egui::Modifiers {
                    command: true,
                    ..Default::default()
                },
                events: vec![egui::Event::Key {
                    key: egui::Key::Comma,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers {
                        command: true,
                        ..Default::default()
                    },
                }],
                ..Default::default()
            },
            |ctx| app.handle_shortcuts(ctx),
        );
        assert!(app.settings_open);
    }
    fn press(app: &mut App, key: egui::Key, command: bool) {
        let ctx = egui::Context::default();
        let modifiers = egui::Modifiers {
            command,
            ..Default::default()
        };
        let _ = ctx.run(
            egui::RawInput {
                modifiers,
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }],
                ..Default::default()
            },
            |ctx| app.handle_shortcuts(ctx),
        );
    }
    #[test]
    fn command_k_toggles_the_palette_and_escape_closes_it() {
        let mut app = App::default();
        press(&mut app, egui::Key::K, true);
        assert!(app.palette.open);
        press(&mut app, egui::Key::Escape, false);
        assert!(!app.palette.open);
        press(&mut app, egui::Key::K, true);
        press(&mut app, egui::Key::K, true);
        assert!(!app.palette.open);
    }
    #[test]
    fn bracket_toggles_rail_labels_but_not_while_the_palette_is_open() {
        let mut app = App::default();
        press(&mut app, egui::Key::OpenBracket, false);
        assert!(app.rail_expanded);
        app.toggle_palette();
        press(&mut app, egui::Key::OpenBracket, false);
        assert!(app.rail_expanded);
    }
    #[test]
    fn command_number_jumps_to_a_quick_page() {
        let mut app = App::default();
        app.demo = true;
        press(&mut app, egui::Key::Num3, true);
        assert_eq!(app.page, Page::Resource("deployments"));
    }
    #[test]
    fn info_toasts_expire_but_errors_stay_until_dismissed() {
        let mut app = App::default();
        app.say("hello");
        app.say("hello");
        app.fail("boom");
        assert_eq!(
            app.toasts.len(),
            2,
            "a repeated message refreshes instead of stacking"
        );
        let old = Instant::now() - Duration::from_secs(60);
        app.toasts.iter_mut().for_each(|t| t.born = old);
        app.expire_toasts();
        assert_eq!(app.toasts.len(), 1);
        assert!(app.toasts[0].error);
        app.note("12 resources loaded");
        assert_eq!(app.toasts.len(), 1, "routine status does not toast");
    }
    #[test]
    fn palette_enter_runs_the_selected_hit() {
        let mut app = App::default();
        app.demo = true;
        app.page = Page::Resource("pods");
        app.toggle_palette();
        app.palette.query = "statefulsets".into();
        press(&mut app, egui::Key::Enter, false);
        assert!(!app.palette.open);
        assert_eq!(app.page, Page::Resource("statefulsets"));
    }
    #[test]
    fn header_clicks_cycle_ascending_descending_and_original_order() {
        let mut app = App::default();
        let item = |name: &str, ns: &str| serde_json::json!({"kind":"Pod","metadata":{"name":name,"namespace":ns}});
        app.set_rows(vec![item("b", "z"), item("c", "a"), item("a", "m")], false);
        let names = |app: &App| {
            app.visible
                .iter()
                .map(|&i| app.rows[i].name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&app), ["b", "c", "a"]);
        app.toggle_sort(SortKey::Name);
        assert_eq!(names(&app), ["a", "b", "c"]);
        app.toggle_sort(SortKey::Name);
        assert_eq!(names(&app), ["c", "b", "a"]);
        app.toggle_sort(SortKey::Name);
        assert_eq!(names(&app), ["b", "c", "a"]);
        app.toggle_sort(SortKey::Namespace);
        assert_eq!(names(&app), ["c", "a", "b"]);
        app.search = "b".into();
        app.refilter();
        assert_eq!(names(&app), ["b"]);
    }
    #[test]
    fn search_filters_precomputed_rows() {
        let mut app = App::default();
        app.set_rows(demo("pods"), false);
        app.search = "redis".into();
        app.refilter();
        assert_eq!(app.visible.len(), 1);
    }
}
