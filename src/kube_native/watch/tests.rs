//! Page watches against a local HTTP server that streams watch events like the API server.
//! No cluster or network is used.
use super::*;
use crate::kube_native::prepare;
use crate::kube_op::{KubeOp, Target};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;

/// What the fake API server answers to one request.
enum Reply {
    /// A plain JSON answer.
    Body(u16, String),
    /// A watch stream: these lines, then the server closes the watch, or keeps it open
    /// without sending anything more when `hold` is set.
    Stream(Vec<String>, bool),
}

type Seen = Arc<Mutex<Vec<String>>>;

/// Serves `answer(request line, request number counting from 1)`.
fn serve(answer: impl Fn(&str, usize) -> Reply + Send + Sync + 'static) -> (String, Seen) {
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
                        if reader.read_line(&mut header).unwrap_or(0) == 0
                            || header.trim().is_empty()
                        {
                            break;
                        }
                    }
                    let line = line.trim().to_owned();
                    let n = {
                        let mut log = lock(&log);
                        log.push(line.clone());
                        log.len()
                    };
                    match answer(&line, n) {
                        Reply::Body(code, body) => {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                                body.len()
                            );
                        }
                        Reply::Stream(lines, hold) => {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n"
                            );
                            for l in lines {
                                let l = format!("{l}\n");
                                let _ = write!(stream, "{:x}\r\n{l}\r\n", l.len());
                                let _ = stream.flush();
                            }
                            if hold {
                                // Ends when the client closes the connection.
                                let mut rest = String::new();
                                let _ = reader.read_line(&mut rest);
                                return;
                            }
                            let _ = write!(stream, "0\r\n\r\n");
                        }
                    }
                }
            });
        }
    });
    (url, seen)
}

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("pesto-watch-{name}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn kubeconfig(&self, server: &str) -> String {
        let path = self.0.join("config");
        std::fs::write(
            &path,
            format!(
                "apiVersion: v1\nkind: Config\ncurrent-context: dev\n\
                 clusters:\n- name: dev\n  cluster:\n    server: {server}\n\
                 contexts:\n- name: dev\n  context:\n    cluster: dev\n    user: dev\n\
                 users:\n- name: dev\n  user:\n    token: t\n"
            ),
        )
        .unwrap();
        path.to_string_lossy().into_owned()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn op(config: &str, resource: &'static str) -> KubeOp {
    KubeOp::List {
        selector: None,
        target: Target {
            config: config.into(),
            context: "dev".into(),
            namespace: "web".into(),
        },
        resource,
    }
}
fn pod(name: &str, version: &str, phase: &str) -> Value {
    json!({"metadata": {"name": name, "namespace": "web", "resourceVersion": version},
           "status": {"phase": phase}})
}
fn list(items: &[Value], version: &str) -> String {
    json!({"kind": "PodList", "apiVersion": "v1",
           "metadata": {"resourceVersion": version}, "items": items})
    .to_string()
}
fn event(kind: &str, object: Value) -> String {
    json!({"type": kind, "object": object}).to_string()
}
fn bookmark(version: &str) -> String {
    event(
        "BOOKMARK",
        json!({"kind": "Pod", "apiVersion": "v1", "metadata": {"resourceVersion": version}}),
    )
}
fn gone() -> String {
    event(
        "ERROR",
        json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
               "message": "too old resource version", "reason": "Expired", "code": 410}),
    )
}

/// Waits for an update matching `want`, returning every update seen up to it.
fn wait_for(watch: &Watch, want: impl Fn(&Update) -> bool) -> Vec<Update> {
    let start = Instant::now();
    let mut all = Vec::new();
    while start.elapsed() < Duration::from_secs(10) {
        for u in watch.updates() {
            let done = want(&u);
            all.push(u);
            if done {
                return all;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("no matching update; saw {all:?}");
}
fn names(update: &Update) -> Vec<String> {
    match update {
        Update::Rows(items) => items
            .iter()
            .map(|i| {
                format!(
                    "{}:{}",
                    i["metadata"]["name"].as_str().unwrap(),
                    i["status"]["phase"].as_str().unwrap_or("")
                )
            })
            .collect(),
        _ => vec![],
    }
}
fn rows_are(want: &'static [&'static str]) -> impl Fn(&Update) -> bool {
    move |u| names(u) == want
}
fn parse(line: &str) -> WatchEvent<Value> {
    serde_json::from_str(line).unwrap()
}

#[test]
fn cache_applies_events_and_tracks_the_version() {
    let mut cache = Cache::new("Pod", "v1");
    cache.reset(
        vec![pod("b", "1", "Running"), pod("a", "1", "Running")],
        "5".into(),
    );
    assert_eq!(cache.version, "5");
    // Kept in list order, with what kubectl adds to each item.
    let rows = cache.rows();
    assert_eq!(rows[0]["metadata"]["name"], "a");
    assert!(rows
        .iter()
        .all(|r| r["kind"] == "Pod" && r["apiVersion"] == "v1"));

    assert!(matches!(
        cache.apply(parse(&event("ADDED", pod("c", "6", "Pending")))),
        Ok(true)
    ));
    assert!(matches!(
        cache.apply(parse(&event("MODIFIED", pod("c", "7", "Running")))),
        Ok(true)
    ));
    assert!(matches!(
        cache.apply(parse(&event("DELETED", pod("a", "8", "Running")))),
        Ok(true)
    ));
    assert_eq!(cache.version, "8");
    // A delete for something never seen changes nothing on the page.
    assert!(matches!(
        cache.apply(parse(&event("DELETED", pod("zz", "9", "Running")))),
        Ok(false)
    ));
    assert!(matches!(cache.apply(parse(&bookmark("12"))), Ok(false)));
    assert_eq!(cache.version, "12");
    assert_eq!(
        names(&Update::Rows(cache.rows())),
        ["b:Running", "c:Running"]
    );
    assert!(matches!(cache.apply(parse(&gone())), Err(End::Gone)));
}

#[test]
fn cache_never_keeps_secret_payloads() {
    let mut cache = Cache::new("Secret", "v1");
    let secret = json!({"metadata": {"name": "s", "namespace": "web", "annotations": {
        "kubectl.kubernetes.io/last-applied-configuration": "{\"data\":{\"k\":\"djE=\"}}"}},
        "data": {"k": "djE="}});
    cache.apply(parse(&event("ADDED", secret))).unwrap();
    let text = serde_json::to_string(&cache.rows()).unwrap();
    assert!(!text.contains("djE="), "{text}");
}

#[test]
fn lists_then_watches_from_the_list_version_and_resumes_after_close() {
    let dir = Dir::new("follow");
    let (url, seen) = serve(|line, _| {
        if !line.contains("watch=true") {
            Reply::Body(200, list(&[pod("a", "10", "Pending")], "10"))
        } else if line.contains("resourceVersion=10") {
            // Closed by the server after a few events, as it does every few minutes.
            Reply::Stream(
                vec![
                    event("ADDED", pod("b", "11", "Running")),
                    event("MODIFIED", pod("a", "12", "Running")),
                    bookmark("15"),
                ],
                false,
            )
        } else if line.contains("resourceVersion=15") {
            Reply::Stream(vec![event("DELETED", pod("a", "16", "Running"))], true)
        } else {
            Reply::Body(500, "{}".into())
        }
    });
    let config = dir.kubeconfig(&url);
    let prepared = prepare(&op(&config, "pods")).unwrap();
    assert!(prepared.watchable());
    let line = prepared.watch_request_line();
    assert!(
        line.starts_with("GET /api/v1/namespaces/web/pods\nGET /api/v1/namespaces/web/pods?"),
        "{line}"
    );
    assert!(line.contains("watch=true") && line.contains("allowWatchBookmarks=true"));
    let watch = prepared.watch(AwsEnv::default(), || {});
    // Updates the UI has not taken yet collapse into the newest list.
    wait_for(&watch, rows_are(&["b:Running"]));
    let seen = lock(&seen).clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen[0].contains("limit=500") && !seen[0].contains("watch="));
    assert!(seen[1].contains("resourceVersion=10"));
    assert!(seen[1].contains("timeoutSeconds=290"));
    // Resumed from the bookmark, without listing again.
    assert!(seen[2].contains("resourceVersion=15"));
}

#[test]
fn an_expired_version_lists_again() {
    let dir = Dir::new("gone");
    let (url, seen) = serve(|line, n| {
        if !line.contains("watch=true") {
            if n == 1 {
                Reply::Body(200, list(&[pod("old", "10", "Running")], "10"))
            } else {
                Reply::Body(200, list(&[pod("new", "40", "Running")], "40"))
            }
        } else if line.contains("resourceVersion=10") {
            Reply::Stream(vec![gone()], false)
        } else {
            Reply::Stream(vec![], true)
        }
    });
    let watch = prepare(&op(&dir.kubeconfig(&url), "pods"))
        .unwrap()
        .watch(AwsEnv::default(), || {});
    wait_for(&watch, rows_are(&["new:Running"]));
    std::thread::sleep(Duration::from_millis(200));
    let seen = lock(&seen).clone();
    assert!(!seen[2].contains("watch="), "{seen:?}");
    assert!(seen[3].contains("resourceVersion=40"), "{seen:?}");
}

fn forbidden(verb: &str) -> String {
    json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "Forbidden",
           "message": format!("pods is forbidden: cannot {verb} pods"), "code": 403})
    .to_string()
}

#[test]
fn a_refused_watch_goes_back_to_polling() {
    let dir = Dir::new("refused");
    let (url, _) = serve(move |line, _| {
        if line.contains("watch=true") {
            Reply::Body(403, forbidden("watch"))
        } else {
            Reply::Body(200, list(&[pod("a", "1", "Running")], "1"))
        }
    });
    let watch = prepare(&op(&dir.kubeconfig(&url), "pods"))
        .unwrap()
        .watch(AwsEnv::default(), || {});
    let all = wait_for(&watch, |u| matches!(u, Update::Refused(_)));
    let Some(Update::Refused(message)) = all.last() else {
        unreachable!()
    };
    assert_eq!(
        message,
        "Error from server (Forbidden): pods is forbidden: cannot watch pods"
    );
}

#[test]
fn a_refused_list_stops_without_retrying() {
    let dir = Dir::new("list-refused");
    let (url, seen) = serve(move |_, _| Reply::Body(403, forbidden("list")));
    let watch = prepare(&op(&dir.kubeconfig(&url), "pods"))
        .unwrap()
        .watch(AwsEnv::default(), || {});
    wait_for(
        &watch,
        |u| matches!(u, Update::Failed(m) if m.contains("cannot list")),
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(lock(&seen).len(), 1);
}

#[test]
fn errors_are_reported_once_and_retried_with_backoff() {
    let dir = Dir::new("retry");
    let (url, seen) = serve(|line, n| {
        if !line.contains("watch=true") {
            Reply::Body(200, list(&[pod("a", "1", "Running")], "1"))
        } else if n <= 3 {
            Reply::Body(
                400,
                json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
                       "reason": "BadRequest", "message": "etcd is down", "code": 400})
                .to_string(),
            )
        } else {
            Reply::Stream(vec![event("ADDED", pod("b", "2", "Running"))], true)
        }
    });
    let watch = prepare(&op(&dir.kubeconfig(&url), "pods"))
        .unwrap()
        .watch(AwsEnv::default(), || {});
    let start = Instant::now();
    let all = wait_for(&watch, rows_are(&["a:Running", "b:Running"]));
    let retries = all
        .iter()
        .filter(|u| matches!(u, Update::Retrying(m) if m.contains("etcd is down")))
        .count();
    assert_eq!(retries, 1, "{all:?}");
    // Two failed watches: retried after 1 s, then after 2 s.
    assert!(
        start.elapsed() >= Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(lock(&seen).len(), 4);
}

#[test]
fn dropping_the_watch_closes_it() {
    let dir = Dir::new("drop");
    let (url, seen) = serve(|line, _| {
        if line.contains("watch=true") {
            // Closes at once every time: a live watch keeps coming back.
            Reply::Stream(vec![event("ADDED", pod("b", "2", "Running"))], false)
        } else {
            Reply::Body(200, list(&[], "1"))
        }
    });
    let watch = prepare(&op(&dir.kubeconfig(&url), "pods"))
        .unwrap()
        .watch(AwsEnv::default(), || {});
    wait_for(&watch, rows_are(&["b:Running"]));
    drop(watch);
    std::thread::sleep(Duration::from_millis(300));
    let before = lock(&seen).len();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(lock(&seen).len(), before);
}

fn app_on(config: &str) -> crate::App {
    let mut app = crate::App::default();
    app.settings.config = config.into();
    app.settings.context = "dev".into();
    app.settings.api_reads = true;
    app.auto_refresh = true;
    app.namespace = "web".into();
    app.page = crate::Page::Resource("pods");
    app
}

#[test]
fn the_app_follows_the_page_and_logs_one_kubectl_watch() {
    use crate::jobs::CommandStatus;
    let dir = Dir::new("app");
    let (url, seen) = serve(|line, _| {
        if line.contains("watch=true") {
            Reply::Stream(vec![event("ADDED", pod("api-2", "2", "Running"))], true)
        } else {
            Reply::Body(200, list(&[pod("api-1", "1", "Running")], "1"))
        }
    });
    let config = dir.kubeconfig(&url);
    let mut app = app_on(&config);
    app.load_page(false);
    assert!(
        !app.jobs.busy(),
        "a watch is not a job: the timer and other reads go on"
    );
    let record = app.jobs.history()[0].clone();
    assert_eq!(
        record.display(),
        format!("kubectl --kubeconfig {config} --context dev -n web get pods -o json --watch")
    );
    assert!(record.api.unwrap().contains("watch=true"));
    let start = Instant::now();
    while app.rows.len() < 2 && start.elapsed() < Duration::from_secs(5) {
        app.pump_watch();
        std::thread::sleep(Duration::from_millis(20));
    }
    let names: Vec<&str> = app.rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["api-1", "api-2"]);
    // A timed refresh of the same page keeps the watch: no new list, no new history entry.
    app.refresh();
    assert_eq!(app.jobs.history().len(), 1);
    assert_eq!(lock(&seen).len(), 2);
    // Leaving the page closes the watch and ends its entry.
    app.select_page(crate::Page::Overview);
    app.jobs.cancel(|_| true);
    app.jobs.finished();
    assert_eq!(app.jobs.history()[0].status, CommandStatus::Cancelled);

    // Auto refresh off: the page is listed once, as before.
    let mut app = app_on(&config);
    app.auto_refresh = false;
    app.load_page(false);
    assert!(app.watch.is_none());
    assert!(!app.jobs.history()[0].display().contains("--watch"));
    app.jobs.cancel(|_| true);
}

#[test]
fn the_app_polls_lists_whose_watch_is_refused() {
    let dir = Dir::new("app-refused");
    let (url, _) = serve(|line, _| {
        if line.contains("watch=true") {
            Reply::Body(
                405,
                json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
                       "reason": "MethodNotAllowed", "message": "watch is not supported",
                       "code": 405})
                .to_string(),
            )
        } else {
            Reply::Body(200, list(&[pod("api-1", "1", "Running")], "1"))
        }
    });
    let mut app = app_on(&dir.kubeconfig(&url));
    app.load_page(false);
    let start = Instant::now();
    while app.watch.is_some() && start.elapsed() < Duration::from_secs(5) {
        app.pump_watch();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.watch.is_none());
    app.jobs.finished();
    assert_eq!(
        app.jobs.history()[0].status,
        crate::jobs::CommandStatus::Failed
    );
    app.refresh();
    assert!(app.watch.is_none());
    let last = app.jobs.history().last().unwrap().display();
    assert!(last.ends_with("get pods -o json"), "{last}");
    assert!(app
        .toasts
        .iter()
        .any(|t| t.text.contains("refreshes every 10 s")));
    app.jobs.cancel(|_| true);
}
