//! Native list path against a local HTTP server standing in for the API server, a temp
//! kubeconfig and shell-script exec plugins. No cluster or network is used.
use super::*;
use crate::kube_op::Target;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{atomic::AtomicUsize, Arc};
use std::time::Instant;

/// A temp directory removed when the test ends.
struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("pesto-native-{name}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str, text: &str) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }
    fn script(&self, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = self.file(name, &format!("#!/bin/sh\n{body}\n"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Requests the fake API server saw: request line and Authorization header.
type Seen = Arc<Mutex<Vec<(String, String)>>>;
/// Serves `answer(request line, authorization)` → (status code, body). `None` keeps the
/// connection open without answering, like a stuck API server.
fn serve(
    answer: impl Fn(&str, &str) -> Option<(u16, String)> + Send + Sync + 'static,
) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let (log, answer) = (seen.clone(), Arc::new(answer));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (log, answer) = (log.clone(), answer.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut stream = stream;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut auth = String::new();
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        if header.trim().is_empty() {
                            break;
                        }
                        if let Some(v) = header.strip_prefix("authorization: ") {
                            auth = v.trim().into();
                        }
                    }
                    let line = line.trim().to_owned();
                    lock(&log).push((line.clone(), auth.clone()));
                    let Some((code, body)) = answer(&line, &auth) else {
                        std::thread::sleep(Duration::from_secs(30));
                        return;
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
        }
    });
    (url, seen)
}

fn kubeconfig(dir: &Dir, server: &str, user: &str) -> String {
    dir.file(
        "config",
        &format!(
            "apiVersion: v1\nkind: Config\ncurrent-context: dev\n\
             clusters:\n- name: dev\n  cluster:\n    server: {server}\n\
             contexts:\n- name: dev\n  context:\n    cluster: dev\n    user: dev\n\
             users:\n- name: dev\n  user:\n{user}\n"
        ),
    )
}
fn list(config: &str, namespace: &str, resource: &'static str) -> KubeOp {
    KubeOp::List {
        target: Target {
            config: config.into(),
            context: "dev".into(),
            namespace: namespace.into(),
        },
        resource,
    }
}
fn pod_list(names: &[&str], next: &str) -> String {
    let items: Vec<Value> = names
        .iter()
        .map(|n| json!({"metadata": {"name": n, "namespace": "web"}, "status": {"phase": "Running"}}))
        .collect();
    json!({"kind": "PodList", "apiVersion": "v1", "metadata": {"continue": next}, "items": items})
        .to_string()
}
fn run(op: &KubeOp) -> Result<String, String> {
    prepare(op)?.run(&AtomicBool::new(false), &AwsEnv::default())
}

#[test]
fn table_covers_every_page() {
    let pages: Vec<&str> = crate::CATEGORIES
        .iter()
        .flat_map(|(_, items)| items.iter().map(|(_, resource)| *resource))
        .filter(|r| !["overview", "forwards", "helm"].contains(r))
        .collect();
    assert_eq!(pages.len(), RESOURCES.len());
    for page in pages {
        let entry = RESOURCES.iter().find(|(plural, ..)| *plural == page);
        let &(_, _, _, namespaced) = entry.unwrap_or_else(|| panic!("{page} missing"));
        assert_eq!(namespaced, !backend::cluster_scoped(page), "{page}");
    }
}

#[test]
fn lists_every_page_with_the_token_and_kubectl_shape() {
    let dir = Dir::new("list");
    let (url, seen) = serve(|line, _| {
        Some(if line.contains("continue=") {
            (200, pod_list(&["b"], ""))
        } else {
            (200, pod_list(&["a"], "next-page"))
        })
    });
    let config = kubeconfig(&dir, &url, "    token: secret-token");
    let out: Value = serde_json::from_str(&run(&list(&config, "web", "pods")).unwrap()).unwrap();
    let names: Vec<&str> = out["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["metadata"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(out["kind"], "List");
    // kubectl sets these on every item; status and rows read `kind`.
    assert!(out["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["kind"] == "Pod" && i["apiVersion"] == "v1"));
    let seen = lock(&seen).clone();
    assert_eq!(seen.len(), 2);
    // kube writes the query as `?&limit=500`; the server reads it the same way.
    assert!(
        seen[0].0.starts_with("GET /api/v1/namespaces/web/pods?"),
        "{seen:?}"
    );
    assert!(seen[0].0.contains("limit=500"), "{seen:?}");
    assert!(seen[1].0.contains("continue=next-page"));
    assert!(seen.iter().all(|(_, auth)| auth == "Bearer secret-token"));
}

#[test]
fn paths_follow_namespace_and_scope() {
    let dir = Dir::new("paths");
    let config = kubeconfig(&dir, "http://127.0.0.1:9", "    token: t");
    let path =
        |namespace: &str, resource| prepare(&list(&config, namespace, resource)).unwrap().path;
    assert_eq!(
        path(ALL_NAMESPACES, "deployments"),
        "/apis/apps/v1/deployments"
    );
    assert_eq!(
        path("web", "ingresses"),
        "/apis/networking.k8s.io/v1/namespaces/web/ingresses"
    );
    // Cluster-scoped resources ignore the namespace, as kubectl does.
    assert_eq!(path("web", "nodes"), "/api/v1/nodes");
    assert!(prepare(&list(&config, "../x", "pods")).is_err());
    let line = prepare(&list(&config, "web", "pods"))
        .unwrap()
        .request_line();
    assert_eq!(line, "GET /api/v1/namespaces/web/pods");
}

#[test]
fn normalised_items_get_kubectl_status() {
    let node = json!({"metadata": {"name": "n1"}, "spec": {"unschedulable": true},
        "status": {"conditions": [{"type": "Ready", "status": "True"}]}});
    let from_kubectl = {
        let mut v = node.clone();
        v["kind"] = "Node".into();
        v
    };
    let native: Value = serde_json::from_str(&as_kubectl_list(vec![node], "Node", "v1")).unwrap();
    assert_eq!(
        backend::status(&native["items"][0]),
        backend::status(&from_kubectl)
    );
    assert_eq!(backend::status(&from_kubectl), "Ready,SchedulingDisabled");
}

#[test]
fn api_errors_use_kubectl_wording() {
    let dir = Dir::new("errors");
    let (url, _) = serve(|_, _| {
        Some((
            403,
            json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
            "message": "pods is forbidden: User \"dev\" cannot list resource \"pods\"",
            "reason": "Forbidden", "code": 403})
            .to_string(),
        ))
    });
    let config = kubeconfig(&dir, &url, "    token: t");
    assert_eq!(
        run(&list(&config, "web", "pods")).unwrap_err(),
        "Error from server (Forbidden): pods is forbidden: User \"dev\" cannot list resource \"pods\""
    );
    let closed = kubeconfig(&dir, "http://127.0.0.1:9", "    token: t");
    let error = run(&list(&closed, "web", "pods")).unwrap_err();
    assert!(
        error.starts_with("Unable to connect to the server: "),
        "{error}"
    );
}

#[test]
fn a_stuck_server_times_out_and_cancel_stops_at_once() {
    let dir = Dir::new("stuck");
    let (url, _) = serve(|_, _| None);
    let config = kubeconfig(&dir, &url, "    token: t");
    let mut prepared = prepare(&list(&config, "web", "pods")).unwrap();
    prepared.timeout = Duration::from_millis(300);
    let error = prepared
        .run(&AtomicBool::new(false), &AwsEnv::default())
        .unwrap_err();
    assert!(error.contains("no answer within"), "{error}");

    let prepared = prepare(&list(&config, "web", "pods")).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let setter = flag.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        setter.store(true, Ordering::Relaxed);
    });
    let start = Instant::now();
    assert_eq!(
        prepared.run(&flag, &AwsEnv::default()).unwrap_err(),
        "cancelled"
    );
    assert!(
        start.elapsed() < Duration::from_millis(600),
        "{:?}",
        start.elapsed()
    );
}

/// An exec plugin that counts its runs in `runs` and prints a token named after the count.
fn counting_plugin(dir: &Dir, expires: &str) -> String {
    let runs = dir.0.join("runs").to_string_lossy().into_owned();
    dir.script(
        "plugin",
        &format!(
            "echo x >> '{runs}'\nn=$(wc -l < '{runs}' | tr -d ' ')\n\
             printf '{{\"apiVersion\":\"client.authentication.k8s.io/v1\",\"kind\":\"ExecCredential\",\"status\":{{\"token\":\"t%s\",\"expirationTimestamp\":\"{expires}\"}}}}' \"$n\""
        ),
    )
}
fn exec_user(plugin: &str, env: &str) -> String {
    format!(
        "    exec:\n      apiVersion: client.authentication.k8s.io/v1\n      command: {plugin}\n      args: [\"token\"]\n{env}"
    )
}
/// Cached tokens are tied to the AWS session, which other tests change.
fn session_guard() -> std::sync::MutexGuard<'static, ()> {
    lock(&backend::tests::AWS_TEST_LOCK)
}
fn runs(dir: &Dir) -> usize {
    std::fs::read_to_string(dir.0.join("runs")).map_or(0, |t| t.lines().count())
}

#[test]
fn exec_tokens_are_cached_until_they_expire() {
    let _guard = session_guard();
    let dir = Dir::new("exec-cache");
    let (url, seen) = serve(|_, _| Some((200, pod_list(&["a"], ""))));
    let plugin = counting_plugin(&dir, "2999-01-01T00:00:00Z");
    let config = kubeconfig(&dir, &url, &exec_user(&plugin, ""));
    run(&list(&config, "web", "pods")).unwrap();
    run(&list(&config, "web", "pods")).unwrap();
    assert_eq!(runs(&dir), 1);
    assert!(lock(&seen).iter().all(|(_, auth)| auth == "Bearer t1"));

    // A token that expires within a minute is renewed before use.
    let soon = Dir::new("exec-soon");
    let plugin = counting_plugin(&soon, "2000-01-01T00:00:00Z");
    let config = kubeconfig(&soon, &url, &exec_user(&plugin, ""));
    run(&list(&config, "web", "pods")).unwrap();
    run(&list(&config, "web", "pods")).unwrap();
    assert_eq!(runs(&soon), 2);
}

#[test]
fn a_rejected_cached_token_is_renewed_once() {
    let _guard = session_guard();
    let dir = Dir::new("exec-401");
    let (url, _) = serve(|_, auth| {
        Some(if auth == "Bearer t1" {
            (401, json!({"kind":"Status","status":"Failure","message":"Unauthorized","reason":"Unauthorized","code":401}).to_string())
        } else {
            (200, pod_list(&["a"], ""))
        })
    });
    let plugin = counting_plugin(&dir, "2999-01-01T00:00:00Z");
    let config = kubeconfig(&dir, &url, &exec_user(&plugin, ""));
    // First call: a fresh token is rejected; that is the server's answer.
    assert_eq!(
        run(&list(&config, "web", "pods")).unwrap_err(),
        "Error from server (Unauthorized): Unauthorized"
    );
    // Second call: the cached token is rejected, so a new one is fetched and used.
    run(&list(&config, "web", "pods")).unwrap();
    assert_eq!(runs(&dir), 2);
}

#[test]
fn an_aws_session_change_drops_cached_tokens() {
    let _guard = session_guard();
    let dir = Dir::new("exec-session");
    let (url, _) = serve(|_, _| Some((200, pod_list(&[], ""))));
    let plugin = counting_plugin(&dir, "2999-01-01T00:00:00Z");
    let config = kubeconfig(&dir, &url, &exec_user(&plugin, ""));
    run(&list(&config, "web", "pods")).unwrap();
    backend::clear_aws_session();
    run(&list(&config, "web", "pods")).unwrap();
    assert_eq!(runs(&dir), 2);
}

#[test]
fn plugin_failures_never_show_its_environment() {
    let dir = Dir::new("exec-fail");
    let plugin = dir.script("plugin", "echo 'SSO session expired' >&2\nexit 255");
    let env = "      env:\n      - name: AWS_SECRET_ACCESS_KEY\n        value: SECRETVALUE\n";
    let config = kubeconfig(&dir, "http://127.0.0.1:9", &exec_user(&plugin, env));
    let error = run(&list(&config, "web", "pods")).unwrap_err();
    assert!(
        error.starts_with("Unable to connect to the server: getting credentials: "),
        "{error}"
    );
    assert!(error.contains("SSO session expired"), "{error}");
    assert!(!error.contains("SECRETVALUE"), "{error}");
}

#[test]
fn plugins_get_their_env_and_a_closed_stdin() {
    let dir = Dir::new("exec-env");
    let (url, seen) = serve(|_, _| Some((200, pod_list(&[], ""))));
    // Prints the kubeconfig env value and what stdin holds as the token.
    let plugin = dir.script(
        "plugin",
        "input=$(cat)\nprintf '{\"status\":{\"token\":\"%s-%s-%s\"}}' \"$PESTO_TEST\" \"${input:-closed}\" \"$(echo \"$KUBERNETES_EXEC_INFO\" | grep -c '\"interactive\":false')\"",
    );
    let env = "      env:\n      - name: PESTO_TEST\n        value: fromconfig\n";
    let config = kubeconfig(&dir, &url, &exec_user(&plugin, env));
    run(&list(&config, "web", "pods")).unwrap();
    assert_eq!(lock(&seen)[0].1, "Bearer fromconfig-closed-1");
}

#[test]
fn a_hanging_plugin_is_stopped_by_cancel() {
    let dir = Dir::new("exec-hang");
    let plugin = dir.script("plugin", "sleep 30");
    let config = kubeconfig(&dir, "http://127.0.0.1:9", &exec_user(&plugin, ""));
    let prepared = prepare(&list(&config, "web", "pods")).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let setter = flag.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        setter.store(true, Ordering::Relaxed);
    });
    let start = Instant::now();
    assert_eq!(
        prepared.run(&flag, &AwsEnv::default()).unwrap_err(),
        "cancelled"
    );
    // `stop` sends SIGTERM to the process group; sh and sleep exit at once.
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn unsupported_setups_fall_back_to_kubectl() {
    let dir = Dir::new("fallback");
    let reason = |user: &str| {
        let config = kubeconfig(&dir, "http://127.0.0.1:9", user);
        prepare(&list(&config, "web", "pods"))
            .err()
            .unwrap_or_default()
    };
    assert!(reason("    auth-provider:\n      name: oidc").contains("auth-provider"));
    assert!(reason("    token: t\n    as: admin").contains("impersonates"));
    let always = "    exec:\n      command: x\n      interactiveMode: Always";
    assert!(reason(always).contains("terminal"));
    let config = kubeconfig(&dir, "http://127.0.0.1:9", "    token: t");
    let get = KubeOp::Get {
        target: Target {
            config: config.clone(),
            context: "dev".into(),
            namespace: "web".into(),
        },
        resource: "pods",
        name: "a".into(),
    };
    assert!(prepare(&get).is_err());
    assert!(prepare(&list("/a:/b", "web", "pods")).is_err());
    assert!(prepare(&list(
        &dir.0.join("missing").to_string_lossy(),
        "web",
        "pods"
    ))
    .is_err());
    let mut other = list(&config, "web", "pods");
    if let KubeOp::List { target, .. } = &mut other {
        target.context = "nope".into();
    }
    assert!(prepare(&other)
        .err()
        .unwrap()
        .contains("not in the kubeconfig"));
}

fn app_on(config: &str) -> crate::App {
    let mut app = crate::App::default();
    app.settings.config = config.into();
    app.settings.context = "dev".into();
    app.settings.api_reads = true;
    app.namespace = "web".into();
    app.page = crate::Page::Resource("pods");
    app
}

#[test]
fn the_app_reads_pages_through_the_api_and_logs_the_kubectl_command() {
    let dir = Dir::new("app");
    let (url, seen) = serve(|_, _| Some((200, pod_list(&["api-1", "api-2"], ""))));
    let config = kubeconfig(&dir, &url, "    token: t");
    let mut app = app_on(&config);
    app.load_page(false);
    let record = app.jobs.history()[0].clone();
    assert_eq!(
        record.display(),
        format!("kubectl --kubeconfig {config} --context dev -n web --request-timeout=15s get pods -o json")
    );
    assert_eq!(
        record.api.as_deref(),
        Some("GET /api/v1/namespaces/web/pods")
    );
    let start = Instant::now();
    while app.rows.is_empty() && start.elapsed() < Duration::from_secs(5) {
        app.poll();
        std::thread::sleep(Duration::from_millis(20));
    }
    let names: Vec<&str> = app.rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["api-1", "api-2"]);
    assert_eq!(app.jobs.history()[0].status, crate::jobs::CommandStatus::Ok);
    assert_eq!(lock(&seen).len(), 1);
}

#[test]
fn the_app_falls_back_to_kubectl_and_says_why_once() {
    let dir = Dir::new("app-fallback");
    let config = kubeconfig(
        &dir,
        "http://127.0.0.1:9",
        "    auth-provider:\n      name: oidc",
    );
    let mut app = app_on(&config);
    app.load_page(false);
    app.load_page(false);
    app.jobs.cancel(|_| true);
    assert!(app.jobs.history().iter().all(|r| r.api.is_none()));
    let notes = app
        .toasts
        .iter()
        .filter(|t| t.text.contains("with kubectl instead of the API"))
        .count();
    assert_eq!(notes, 1);
}

#[test]
fn pesto_eks_tokens_are_accepted() {
    // What `pesto eks get-token` prints for contexts Pesto imported (AWS example keys).
    let vars = |k: &str| {
        match k {
            "AWS_ACCESS_KEY_ID" => Some("AKIAIOSFODNN7EXAMPLE"),
            "AWS_SECRET_ACCESS_KEY" => Some("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
            _ => None,
        }
        .map(String::from)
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
    let output = crate::aws::exec_credential(&args, vars, 1_795_512_673).unwrap();
    let issued = parse_credential(&output).unwrap();
    assert!(issued.token.unwrap().starts_with("k8s-aws-v1."));
    assert_eq!(issued.expires, Some(1_795_512_673 + 14 * 60));
}
