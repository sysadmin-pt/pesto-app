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
        selector: None,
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
    match prepare(op)?.run(&AtomicBool::new(false), &AwsEnv::default())? {
        JobOutput::Text(text) => Ok(text),
        _ => panic!("expected a resource list"),
    }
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
fn overview_reads_native_metrics_and_joins_allocatable_by_node_name() {
    let dir = Dir::new("overview-metrics");
    let (url, seen) = serve(|line, _| {
        let items = if line.starts_with("GET /api/v1/nodes?") {
            json!([
                {"metadata":{"name":"new"}},
                {"metadata":{"name":"worker"},"status":{
                    "capacity":{"cpu":"8","memory":"8Gi"},
                    "allocatable":{"cpu":"2","memory":"4Gi"}
                }}
            ])
        } else if line.starts_with("GET /apis/metrics.k8s.io/v1beta1/nodes?") {
            json!([{"metadata":{"name":"worker"},"usage":{"cpu":"501000000n","memory":"1Gi"}}])
        } else if line.starts_with("GET /apis/metrics.k8s.io/v1beta1/namespaces/web/pods?") {
            json!([{"metadata":{"namespace":"web","name":"api"},"containers":[
                {"usage":{"cpu":"500u","memory":"512Ki"}},
                {"usage":{"cpu":"500000n","memory":"1536Ki"}}
            ]}])
        } else {
            json!([])
        };
        Some((200, json!({"items":items}).to_string()))
    });
    let config = kubeconfig(&dir, &url, "    token: t");
    let mut app = app_on(&config);
    app.refresh_usage();
    let start = Instant::now();
    while app.jobs.busy() && start.elapsed() < Duration::from_secs(5) {
        app.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(app.usage.loaded);
    assert_eq!(app.usage.nodes.len(), 2, "{:?}", app.usage.error);
    assert_eq!(app.usage.nodes[0].cpu_pct, None);
    let worker = &app.usage.nodes[1];
    assert_eq!(worker.cpu_millis, Some(501.));
    assert_eq!(worker.cpu_pct, Some(25.));
    assert_eq!(worker.mem_pct, Some(25.));
    assert_eq!(app.usage.pods.len(), 1, "{:?}", app.usage.pods_error);
    let pod = &app.usage.pods[0];
    assert_eq!(pod.namespace, "web");
    assert_eq!((pod.cpu_millis, pod.mem_mib), (1., 2.));
    assert_eq!(lock(&seen).len(), 3);
    let history = app.jobs.history();
    assert!(history[0].display().contains("top nodes --no-headers"));
    assert_eq!(
        history[0].api.as_deref(),
        Some("GET /apis/metrics.k8s.io/v1beta1/nodes\nGET /api/v1/nodes")
    );
    assert!(history[1].display().contains("top pods --no-headers"));
    assert_eq!(
        history[1].api.as_deref(),
        Some("GET /apis/metrics.k8s.io/v1beta1/namespaces/web/pods")
    );
}

#[test]
fn native_metrics_keep_namespace_scope_and_distinguish_missing_from_forbidden() {
    let dir = Dir::new("metrics-errors");
    let (url, _) = serve(|line, _| {
        let code = if line.contains("/namespaces/") {
            403
        } else if line.contains("/nodes?") {
            503
        } else {
            404
        };
        Some((
            code,
            json!({"kind":"Status","apiVersion":"v1","status":"Failure","code":code,
            "reason":"Forbidden","message":"access denied"})
            .to_string(),
        ))
    });
    let config = kubeconfig(&dir, &url, "    token: t");
    let top = |ns: &str, nodes| {
        prepare(&KubeOp::Top {
            target: Target {
                context: "dev".into(),
                config: config.clone(),
                namespace: ns.into(),
            },
            nodes,
        })
        .unwrap()
    };
    let error = |p: Prepared| {
        p.run(&AtomicBool::new(false), &AwsEnv::default())
            .unwrap_err()
    };
    let all = top(ALL_NAMESPACES, false);
    assert_eq!(all.request_line(), "GET /apis/metrics.k8s.io/v1beta1/pods");
    assert_eq!(error(all), "error: Metrics API not available");
    assert_eq!(error(top("web", true)), "error: Metrics API not available");
    let default = top("", false);
    assert_eq!(
        default.request_line(),
        "GET /apis/metrics.k8s.io/v1beta1/namespaces/default/pods"
    );
    assert_eq!(
        error(default),
        "Error from server (Forbidden): access denied"
    );
}

#[test]
fn metrics_fall_back_to_top_when_disabled_or_unsupported() {
    let dir = Dir::new("top-fallback");
    let config = dir.0.join("missing").to_string_lossy().into_owned();
    for enabled in [false, true] {
        let mut app = app_on(&config);
        app.settings.api_reads = enabled;
        app.namespace = ALL_NAMESPACES.into();
        app.refresh_usage();
        app.jobs.cancel_views();
        let history = app.jobs.history();
        assert_eq!(history.len(), 2);
        assert!(history.iter().all(|r| r.api.is_none()));
        assert!(history[0].display().ends_with("top nodes --no-headers"));
        assert!(history[1].display().ends_with("top pods --no-headers -A"));
        assert_eq!(app.api_fallback_noted.contains("dev"), enabled);
    }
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
fn missing_aws_shows_the_pesto_hint_only_for_aws_cli_contexts() {
    let dir = Dir::new("missing-aws");
    let plugin = dir.0.join("aws");
    let config = kubeconfig(
        &dir,
        "http://127.0.0.1:9",
        &exec_user(plugin.to_str().unwrap(), ""),
    );
    let op = list(&config, "web", "pods");
    let mut app = app_on(&config);
    let hint = "Use Pesto credentials";
    let missing = run(&op).unwrap_err();
    app.job_failed(crate::JobKind::Resources, missing.clone());
    assert!(!app.message.contains(hint));

    app.cloud.aws_cli_contexts.push("dev".into());
    app.job_failed(crate::JobKind::Resources, missing);
    assert!(app.message.contains(hint), "{}", app.message);

    // An installed CLI can still fail for reasons unrelated to installation.
    dir.script("aws", "echo 'SSO session expired' >&2\nexit 1");
    app.job_failed(crate::JobKind::Resources, run(&op).unwrap_err());
    assert!(app.message.contains("SSO session expired"));
    assert!(!app.message.contains(hint));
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

fn get(config: &str, namespace: &str, resource: &'static str, name: &str) -> KubeOp {
    KubeOp::Get {
        target: Target {
            config: config.into(),
            context: "dev".into(),
            namespace: namespace.into(),
        },
        resource,
        name: name.into(),
    }
}

#[test]
fn yaml_tab_uses_selected_namespace_and_kubectl_order() {
    let dir = Dir::new("yaml");
    let (url, seen) = serve(|_, _| {
        let body = r#"{
            "kind":"ConfigMap",
            "metadata":{"name":"demo","namespace":"web","managedFields":[{"manager":"test"}],
                        "creationTimestamp":"2026-01-01T00:00:00Z"},
            "apiVersion":"v1",
            "data":{"key10":"ok","key2":"yes","date":"2026-01-01",
                    "lines":"one\ntwo\n","number":"010","on":"false"}
        }"#;
        Some((200, body.into()))
    });
    let config = kubeconfig(&dir, &url, "    token: t");
    let mut app = app_on(&config);
    app.namespace = ALL_NAMESPACES.into();
    app.page = crate::Page::Resource("configmaps");
    app.selected = Some(json!({"metadata":{"name":"demo","namespace":"web"}}));
    app.fetch_yaml();
    let start = Instant::now();
    while app.detail_loading && start.elapsed() < Duration::from_secs(5) {
        app.poll();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.detail_error.is_empty(), "{}", app.detail_error);
    // kubectl get configmaps/demo -o yaml against the same fixture.
    assert_eq!(
        app.detail,
        r#"apiVersion: v1
data:
  date: "2026-01-01"
  key2: "yes"
  key10: ok
  lines: |
    one
    two
  number: "010"
  "on": "false"
kind: ConfigMap
metadata:
  creationTimestamp: "2026-01-01T00:00:00Z"
  name: demo
  namespace: web
"#
    );
    let record = app.jobs.history()[0].clone();
    assert!(record
        .display()
        .contains("-n web get configmaps/demo -o yaml"));
    let path = "GET /api/v1/namespaces/web/configmaps/demo";
    assert_eq!(record.api.as_deref(), Some(path));
    let calls = lock(&seen);
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.starts_with(path));
    assert_eq!(calls[0].1, "Bearer t");
}

#[test]
fn object_yaml_round_trips_in_the_editor() {
    let object = json!({
        "apiVersion":"v1", "kind":"Pod", "metadata":{"name":"demo"},
        "spec":{
            "containers":[{
                "name":"web",
                "args":["0b11","off","a: b","*alias","", "true","a\n\n","  indented\n","é",
                        "one\ntwo","a\nb\n","x\r\ny","x\u{2028}z"],
                "env":[], "resources":{}
            }],
            "enabled":false, "count":3, "empty":null, "metadata":{"managedFields":"keep"}
        }
    });
    let yaml = yaml::render(&object.to_string()).unwrap();
    assert_eq!(crate::manifest::parse(&yaml).unwrap(), object, "{yaml}");
    for bad in ["not-json", r#"{"data":{"secret":"private"}}"#] {
        assert!(!yaml::render(bad).unwrap_err().contains("private"));
    }
}

#[test]
fn pods_tab_keeps_scope_and_selectors_on_every_page() {
    let dir = Dir::new("pods-tab");
    let (url, seen) = serve(|line, _| {
        Some(if line.contains("continue=") {
            (200, pod_list(&["second"], ""))
        } else {
            (200, pod_list(&["first"], "more"))
        })
    });
    let config = kubeconfig(&dir, &url, "    token: t");
    let mut app = app_on(&config);
    for (resource, selected, path, selector, flag) in [
        (
            "namespaces",
            json!({"metadata":{"name":"other"}}),
            "/api/v1/namespaces/other/pods",
            "",
            "",
        ),
        (
            "nodes",
            json!({"metadata":{"name":"worker-01"}}),
            "/api/v1/pods",
            "fieldSelector=spec.nodeName%3Dworker-01",
            "--field-selector=spec.nodeName=worker-01",
        ),
        (
            "services",
            json!({"metadata":{"namespace":"other"},"spec":{"selector":{"app":"api"}}}),
            "/api/v1/namespaces/other/pods",
            "labelSelector=app%3Dapi",
            "--selector=app=api",
        ),
        (
            "deployments",
            json!({"metadata":{"namespace":"other"},"spec":{"selector":{"matchExpressions":[{"key":"tier","operator":"In","values":["a","b"]}]}}}),
            "/api/v1/namespaces/other/pods",
            "labelSelector=tier+in+%28a%2Cb%29",
            "--selector=tier in (a,b)",
        ),
    ] {
        app.page = crate::Page::Resource(resource);
        app.selected = Some(selected);
        app.fetch_pods();
        let record = app.jobs.history().last().unwrap();
        let api = record.api.as_deref().expect("native request");
        assert!(
            api.starts_with(&format!("GET {path}")) && api.contains(selector),
            "{api}"
        );
        let mut expected = backend::resource_args(
            "dev",
            &config,
            if resource == "nodes" {
                ALL_NAMESPACES
            } else {
                "other"
            },
            "pods",
        );
        if !flag.is_empty() {
            expected.push(flag.to_owned());
        }
        assert_eq!(record.args, expected);
        let start = Instant::now();
        while app.pod_list_loading && start.elapsed() < Duration::from_secs(5) {
            app.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!app.pod_list_loading);
        assert_eq!(app.pod_list.len(), 2, "{}", app.pod_list_error);
        let requests = std::mem::take(&mut *lock(&seen));
        assert_eq!(requests.len(), 2);
        for (line, _) in requests {
            assert!(line.starts_with(&format!("GET {path}?")), "{line}");
            assert!(line.contains(selector), "{line}");
            assert_eq!(line.contains("Selector="), !selector.is_empty());
        }
    }
}

#[test]
fn single_object_paths_and_setup_fallback() {
    let dir = Dir::new("get");
    let config = kubeconfig(&dir, "http://127.0.0.1:9", "    token: t");
    assert_eq!(
        prepare(&get(&config, "web", "clusterroles", "system:node"))
            .unwrap()
            .request_line(),
        "GET /apis/rbac.authorization.k8s.io/v1/clusterroles/system:node"
    );
    for name in ["", ".", "..", "a/b", "a?b", "a#b", "%20"] {
        assert!(prepare(&get(&config, "web", "pods", name)).is_err());
    }
    assert!(prepare(&get(&config, ALL_NAMESPACES, "pods", "a")).is_err());
    let config = kubeconfig(
        &dir,
        "http://127.0.0.1:9",
        "    auth-provider:\n      name: oidc",
    );
    assert!(prepare(&get(&config, "web", "pods", "a"))
        .err()
        .unwrap()
        .contains("auth-provider"));
}

#[test]
fn missing_object_returns_the_server_error_once() {
    let dir = Dir::new("missing-object");
    let (url, seen) = serve(|_, _| {
        let body = json!({"apiVersion":"v1","kind":"Status","status":"Failure",
            "reason":"NotFound","message":"node missing","code":404});
        Some((404, body.to_string()))
    });
    let config = kubeconfig(&dir, &url, "    token: t");
    assert_eq!(
        run(&get(&config, "web", "nodes", "node-1")).unwrap_err(),
        "Error from server (NotFound): node missing"
    );
    let calls = lock(&seen);
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.starts_with("GET /api/v1/nodes/node-1 "));
}

#[test]
fn pods_tab_keeps_the_kubectl_filter_when_native_reads_are_off_or_unavailable() {
    // An explicit missing file prevents kubectl from using the user's own context.
    let dir = Dir::new("pods-fallback");
    let config = dir.0.join("missing").to_string_lossy().into_owned();
    for enabled in [false, true] {
        let mut app = app_on(&config);
        app.settings.api_reads = enabled;
        app.page = crate::Page::Resource("services");
        app.selected =
            Some(json!({"metadata":{"namespace":"other"},"spec":{"selector":{"app":"api"}}}));
        app.fetch_pods();
        app.jobs.cancel_views();
        let record = &app.jobs.history()[0];
        assert!(record.api.is_none());
        let mut expected = backend::resource_args("dev", &config, "other", "pods");
        expected.push("--selector=app=api".into());
        assert_eq!(record.args, expected);
        assert_eq!(app.api_fallback_noted.contains("dev"), enabled);
    }
}

// ---- Pod logs (issue #9) ----

/// Answers each request with (status, body chunks, keep the stream open afterwards). Bodies
/// are sent chunked with a short pause between chunks, like a followed log.
type Chunks = (u16, Vec<String>, bool);
fn serve_chunks(answer: impl Fn(&str) -> Chunks + Send + Sync + 'static) -> (String, Seen) {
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
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        if header.trim().is_empty() {
                            break;
                        }
                    }
                    let line = line.trim().to_owned();
                    lock(&log).push((line.clone(), String::new()));
                    let (code, chunks, hang) = answer(&line);
                    let head = format!(
                        "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n"
                    );
                    if stream.write_all(head.as_bytes()).is_err() {
                        return;
                    }
                    for chunk in chunks {
                        let _ = write!(stream, "{:x}\r\n{chunk}\r\n", chunk.len());
                        let _ = stream.flush();
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if hang {
                        std::thread::sleep(Duration::from_secs(30));
                        return;
                    }
                    let _ = write!(stream, "0\r\n\r\n");
                }
            });
        }
    });
    (url, seen)
}

fn logs_op(config: &str, container: &str, previous: bool, follow: bool) -> KubeOp {
    KubeOp::Logs {
        target: Target {
            config: config.into(),
            context: "dev".into(),
            namespace: "web".into(),
        },
        pod: "api-1".into(),
        container: container.into(),
        previous,
        follow,
    }
}

fn log_pod(default: Option<&str>) -> Value {
    let mut pod = json!({
        "metadata": {"name": "api-1", "namespace": "web"},
        "spec": {
            "initContainers": [{"name": "init"}],
            "containers": [{"name": "app"}, {"name": "sidecar"}],
            "ephemeralContainers": [{"name": "debugger"}]
        }
    });
    if let Some(name) = default {
        pod["metadata"]["annotations"] = json!({"kubectl.kubernetes.io/default-container": name});
    }
    pod
}

/// The fake log server: the pod object, and per container a few lines.
fn log_server(default: Option<&'static str>, hang: bool) -> (String, Seen) {
    serve_chunks(move |line| {
        let path = line.split_whitespace().nth(1).unwrap_or_default();
        if path == "/api/v1/namespaces/web/pods/api-1" {
            return (200, vec![log_pod(default).to_string()], false);
        }
        let container = path
            .split(['?', '&'])
            .find_map(|p| p.strip_prefix("container="))
            .unwrap_or_default()
            .to_owned();
        let body = match container.as_str() {
            "app" => vec!["a1\n".into(), "a2".into()],
            other => vec![format!("{other} 1\n")],
        };
        (200, body, hang)
    })
}

fn paths(seen: &Seen) -> Vec<String> {
    lock(seen)
        .iter()
        .map(|(line, _)| {
            let path = line.split_whitespace().nth(1).unwrap_or_default();
            // kube-core sends `log?&container=…`; compare without the empty pair.
            path.replacen("?&", "?", 1)
        })
        .collect()
}

#[test]
fn log_containers_follow_kubectl_choice() {
    assert_eq!(
        log_containers(&log_pod(None), ALL_CONTAINERS).unwrap(),
        ["init", "app", "sidecar", "debugger"]
    );
    assert_eq!(log_containers(&log_pod(None), "").unwrap(), ["app"]);
    assert_eq!(
        log_containers(&log_pod(Some("sidecar")), "").unwrap(),
        ["sidecar"]
    );
    // An annotation naming a container the pod lacks is ignored, as kubectl does.
    assert_eq!(log_containers(&log_pod(Some("gone")), "").unwrap(), ["app"]);
    let empty = json!({"metadata": {"name": "p"}, "spec": {}});
    assert!(log_containers(&empty, "")
        .unwrap_err()
        .contains("no containers"));
    assert!(log_containers(&empty, ALL_CONTAINERS).is_err());
}

#[test]
fn one_shot_logs_match_kubectl_for_each_container_choice() {
    let dir = Dir::new("logs");
    let (url, seen) = log_server(Some("sidecar"), false);
    let config = kubeconfig(&dir, &url, "    token: t");

    // One named container: its raw text, with --tail and --previous as query parameters.
    let op = logs_op(&config, "app", true, false);
    assert_eq!(
        prepare(&op).unwrap().request_line(),
        "GET /api/v1/namespaces/web/pods/api-1/log?container=app&previous=true&tailLines=500"
    );
    assert_eq!(run(&op).unwrap(), "a1\na2");
    assert_eq!(
        paths(&seen),
        ["/api/v1/namespaces/web/pods/api-1/log?container=app&previous=true&tailLines=500"]
    );

    // No container chosen: the pod's default container, read from its annotation.
    lock(&seen).clear();
    let op = logs_op(&config, "", false, false);
    assert_eq!(run(&op).unwrap(), "sidecar 1\n");
    assert_eq!(
        paths(&seen),
        [
            "/api/v1/namespaces/web/pods/api-1",
            "/api/v1/namespaces/web/pods/api-1/log?container=sidecar&tailLines=500"
        ]
    );

    // All containers: one after another with kubectl's --prefix, a newline closing each.
    lock(&seen).clear();
    let op = logs_op(&config, ALL_CONTAINERS, false, false);
    assert_eq!(
        prepare(&op).unwrap().request_line(),
        "GET /api/v1/namespaces/web/pods/api-1\n\
         GET /api/v1/namespaces/web/pods/api-1/log?tailLines=500&container=<each container>"
    );
    assert_eq!(
        run(&op).unwrap(),
        "[pod/api-1/init] init 1\n[pod/api-1/app] a1\n[pod/api-1/app] a2\n\
         [pod/api-1/sidecar] sidecar 1\n[pod/api-1/debugger] debugger 1\n"
    );
    assert_eq!(paths(&seen).len(), 5);
}

#[test]
fn log_errors_use_kubectl_wording_and_odd_names_go_to_kubectl() {
    let dir = Dir::new("logs-errors");
    let (url, _) = serve_chunks(|_| {
        let status = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
            "message": "previous terminated container \"app\" in pod \"api-1\" not found",
            "reason": "BadRequest", "code": 400});
        (400, vec![status.to_string()], false)
    });
    let config = kubeconfig(&dir, &url, "    token: t");
    assert_eq!(
        run(&logs_op(&config, "app", true, false)).unwrap_err(),
        "Error from server (BadRequest): previous terminated container \"app\" in pod \"api-1\" not found"
    );
    let error = prepare(&logs_op(&config, "app", true, true))
        .unwrap()
        .follow(&AtomicBool::new(false), &AwsEnv::default(), &|_| true)
        .unwrap_err();
    assert!(
        error.starts_with("Error from server (BadRequest)"),
        "{error}"
    );
    assert!(prepare(&logs_op(&config, "Not_A_Label", false, false))
        .err()
        .unwrap()
        .contains("container name"));
    let mut all = logs_op(&config, "app", false, false);
    if let KubeOp::Logs { target, .. } = &mut all {
        target.namespace = ALL_NAMESPACES.into();
    }
    assert!(prepare(&all).is_err());
}

/// Follows `op` and returns every emitted line.
fn follow_all(op: &KubeOp) -> Result<Vec<String>, String> {
    let lines = Mutex::new(Vec::new());
    prepare(op)?.follow(&AtomicBool::new(false), &AwsEnv::default(), &|line| {
        lock(&lines).push(line);
        true
    })?;
    Ok(lines.into_inner().unwrap())
}

#[test]
fn followed_logs_stream_each_line_until_the_server_ends_them() {
    let dir = Dir::new("follow");
    let (url, seen) = log_server(None, false);
    let config = kubeconfig(&dir, &url, "    token: t");
    let op = logs_op(&config, "app", false, true);
    assert_eq!(
        prepare(&op).unwrap().request_line(),
        "GET /api/v1/namespaces/web/pods/api-1/log?container=app&follow=true&tailLines=500"
    );
    assert_eq!(follow_all(&op).unwrap(), ["a1\n", "a2"]);
    assert_eq!(
        paths(&seen),
        ["/api/v1/namespaces/web/pods/api-1/log?container=app&follow=true&tailLines=500"]
    );

    // All containers are followed at once; each line keeps its prefix.
    let mut lines = follow_all(&logs_op(&config, ALL_CONTAINERS, false, true)).unwrap();
    lines.sort();
    assert_eq!(
        lines,
        [
            "[pod/api-1/app] a1\n",
            "[pod/api-1/app] a2\n",
            "[pod/api-1/debugger] debugger 1\n",
            "[pod/api-1/init] init 1\n",
            "[pod/api-1/sidecar] sidecar 1\n",
        ]
    );
}

#[test]
fn a_followed_log_stops_on_cancel_or_when_nobody_reads() {
    let dir = Dir::new("follow-stop");
    let (url, _) = log_server(None, true);
    let config = kubeconfig(&dir, &url, "    token: t");
    let op = logs_op(&config, "sidecar", false, true);

    // An open stream is not cut by the request timeout once it is streaming.
    let mut prepared = prepare(&op).unwrap();
    prepared.timeout = Duration::from_millis(200);
    let flag = Arc::new(AtomicBool::new(false));
    let setter = flag.clone();
    let start = Instant::now();
    let error = prepared
        .follow(&flag, &AwsEnv::default(), &|line| {
            assert_eq!(line, "sidecar 1\n");
            let setter = setter.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                setter.store(true, Ordering::Relaxed);
            });
            true
        })
        .unwrap_err();
    assert_eq!(error, "cancelled");
    let took = start.elapsed();
    assert!(
        took >= Duration::from_millis(450) && took < Duration::from_secs(3),
        "{took:?}"
    );

    // The reader went away: stop at once, without an error.
    let start = Instant::now();
    prepare(&op)
        .unwrap()
        .follow(&AtomicBool::new(false), &AwsEnv::default(), &|_| false)
        .unwrap();
    assert!(start.elapsed() < Duration::from_secs(3));
}

fn logs_app(config: &str, follow: bool) -> crate::App {
    let mut app = app_on(config);
    app.selected = Some(json!({"metadata": {"name": "api-1", "namespace": "web"}}));
    app.container = "app".into();
    app.follow = follow;
    app
}

#[test]
fn the_app_follows_logs_through_the_api_and_logs_the_kubectl_command() {
    let dir = Dir::new("app-follow");
    let (url, _) = log_server(None, false);
    let config = kubeconfig(&dir, &url, "    token: t");
    let mut app = logs_app(&config, true);
    app.fetch_logs();
    assert!(app.log_stream.is_some());
    let record = app.jobs.history()[0].clone();
    assert_eq!(
        record.display(),
        format!("kubectl --kubeconfig {config} --context dev -n web logs api-1 --tail=500 -c app --follow")
    );
    assert_eq!(
        record.api.as_deref(),
        Some("GET /api/v1/namespaces/web/pods/api-1/log?container=app&follow=true&tailLines=500")
    );
    let start = Instant::now();
    while !app.log_stream_ended && start.elapsed() < Duration::from_secs(5) {
        app.pump_streams();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.log_stream_ended);
    assert_eq!(app.logs, "a1\na2");
    app.poll();
    assert_eq!(app.jobs.history()[0].status, crate::jobs::CommandStatus::Ok);
}

#[test]
fn the_app_reads_one_shot_logs_through_the_api() {
    let dir = Dir::new("app-logs");
    let (url, _) = log_server(None, false);
    let config = kubeconfig(&dir, &url, "    token: t");
    let mut app = logs_app(&config, false);
    app.fetch_logs();
    let record = app.jobs.history()[0].clone();
    assert_eq!(
        record.display(),
        format!("kubectl --kubeconfig {config} --context dev -n web logs api-1 --tail=500 -c app")
    );
    assert!(record.api.is_some());
    let start = Instant::now();
    while app.logs.is_empty() && start.elapsed() < Duration::from_secs(5) {
        app.poll();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(app.logs, "a1\na2");
}

#[test]
fn logs_stay_on_kubectl_when_api_reads_are_off() {
    let dir = Dir::new("app-logs-off");
    let config = kubeconfig(&dir, "http://127.0.0.1:9", "    token: t");
    let mut app = logs_app(&config, false);
    app.settings.api_reads = false;
    app.fetch_logs();
    app.jobs.cancel(|_| true);
    let record = &app.jobs.history()[0];
    assert!(record.api.is_none());
    assert!(record.display().ends_with("logs api-1 --tail=500 -c app"));
}
