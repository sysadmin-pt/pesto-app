//! Native writes against a local HTTP server standing in for the API server. No cluster or
//! network is used.
use super::*;
use crate::kube_op::Target;
use std::io::{BufRead, BufReader, Read, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("pesto-write-{name}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the server saw: request line, content type and body.
#[derive(Clone, Debug)]
struct Seen {
    line: String,
    content_type: String,
    body: String,
}
type Log = Arc<Mutex<Vec<Seen>>>;

/// Serves `answer(request line, body)` → (status, body).
fn serve(answer: impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static) -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = Log::default();
    let (seen, answer) = (log.clone(), Arc::new(answer));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (seen, answer) = (seen.clone(), answer.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut stream = stream;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let (mut length, mut content_type) = (0, String::new());
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        if header.trim().is_empty() {
                            break;
                        }
                        let lower = header.to_lowercase();
                        if let Some(v) = lower.strip_prefix("content-length: ") {
                            length = v.trim().parse().unwrap();
                        }
                        if let Some(v) = lower.strip_prefix("content-type: ") {
                            content_type = v.trim().into();
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let body = String::from_utf8(body).unwrap();
                    let line = line.trim().to_owned();
                    let (code, reply) = answer(&line, &body);
                    seen.lock().unwrap().push(Seen {
                        line,
                        content_type,
                        body,
                    });
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{reply}",
                        reply.len()
                    );
                }
            });
        }
    });
    (url, log)
}

fn config(dir: &Dir, server: &str) -> String {
    let path = dir.0.join("config");
    std::fs::write(
        &path,
        format!(
            "apiVersion: v1\nkind: Config\ncurrent-context: dev\n\
             clusters:\n- name: dev\n  cluster:\n    server: {server}\n\
             contexts:\n- name: dev\n  context:\n    cluster: dev\n    user: dev\n    namespace: team\n\
             users:\n- name: dev\n  user:\n    token: t\n"
        ),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}
fn target(config: &str, namespace: &str) -> Target {
    Target {
        config: config.into(),
        context: "dev".into(),
        namespace: namespace.into(),
    }
}
fn run(op: &KubeWrite) -> Result<String, String> {
    match prepare_write(op)?.run(&AtomicBool::new(false), &AwsEnv::default())? {
        JobOutput::Text(t) => Ok(t),
        _ => panic!("expected text"),
    }
}
fn status(code: u16, reason: &str, message: &str) -> String {
    serde_json::json!({"kind":"Status","apiVersion":"v1","status":"Failure","code":code,"reason":reason,"message":message}).to_string()
}

const TWO: &str = "# web tier\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: api\n  namespace: web\nspec:\n  replicas: 0755\n---\n\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: settings\ndata:\n  on: yes\n";

#[test]
fn apply_sends_each_document_as_written_with_server_side_apply() {
    let dir = Dir::new("apply");
    let (url, log) = serve(|_, _| {
        (
            200,
            r#"{"kind":"X","apiVersion":"v1","metadata":{}}"#.into(),
        )
    });
    let cfg = config(&dir, &url);
    let op = KubeWrite::Apply {
        target: target(&cfg, ""),
        manifest: TWO.into(),
        dry_run: false,
    };
    let lines = prepare_write(&op).unwrap().request_lines();
    assert_eq!(
        lines,
        "PATCH /apis/apps/v1/namespaces/web/deployments/api?&fieldManager=kubectl&fieldValidation=Strict\n\
         PATCH /api/v1/namespaces/team/configmaps/settings?&fieldManager=kubectl&fieldValidation=Strict"
    );
    assert_eq!(
        run(&op).unwrap(),
        "deployment.apps/api serverside-applied\nconfigmap/settings serverside-applied"
    );
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert!(seen[0]
        .line
        .starts_with("PATCH /apis/apps/v1/namespaces/web/deployments/api?"));
    assert!(seen
        .iter()
        .all(|s| s.content_type == "application/apply-patch+yaml"));
    // The server parses the YAML itself: `0755` and `yes` reach it untouched, so they mean
    // what they mean to kubectl, not what a YAML 1.2 parser would make of them.
    assert!(seen[0].body.contains("replicas: 0755"));
    assert!(seen[0].body.starts_with("# web tier\n"));
    assert!(seen[1].body.contains("on: yes"));
    assert!(!seen[1].body.contains("---"));
}

#[test]
fn dry_run_says_so_and_never_saves() {
    let dir = Dir::new("dry");
    let (url, log) = serve(|_, _| (200, "{}".into()));
    let cfg = config(&dir, &url);
    let op = KubeWrite::Apply {
        target: target(&cfg, "web"),
        manifest: "apiVersion: v1\nkind: Service\nmetadata:\n  name: s\n".into(),
        dry_run: true,
    };
    assert_eq!(
        run(&op).unwrap(),
        "service/s serverside-applied (server dry run)"
    );
    let seen = log.lock().unwrap().clone();
    assert!(seen[0].line.contains("dryRun=All"), "{seen:?}");
    assert!(!seen[0].line.contains("force"), "{seen:?}");
}

#[test]
fn apply_goes_on_after_a_failure_and_reports_both_like_kubectl() {
    let dir = Dir::new("partial");
    let (url, _) = serve(|line, _| {
        if line.contains("/deployments/") {
            (409, status(409, "Conflict", "Apply failed with 1 conflict: conflict with \"kubectl-client-side-apply\" using apps/v1: .spec.replicas"))
        } else {
            (200, "{}".into())
        }
    });
    let cfg = config(&dir, &url);
    let err = run(&KubeWrite::Apply {
        target: target(&cfg, ""),
        manifest: TWO.into(),
        dry_run: false,
    })
    .unwrap_err();
    assert!(
        err.starts_with("configmap/settings serverside-applied\n"),
        "{err}"
    );
    assert!(
        err.contains("Error from server (Conflict): Apply failed with 1 conflict"),
        "{err}"
    );
    assert!(err.contains("never forces"), "{err}");
}

#[test]
fn delete_uses_background_propagation_and_kubectl_output() {
    let dir = Dir::new("delete");
    let (url, log) = serve(|_, _| (200, "{}".into()));
    let cfg = config(&dir, &url);
    let op = KubeWrite::Delete {
        target: target(&cfg, "web"),
        resource: "deployments".into(),
        name: "api".into(),
    };
    assert_eq!(
        prepare_write(&op).unwrap().request_lines(),
        "DELETE /apis/apps/v1/namespaces/web/deployments/api?"
    );
    assert_eq!(run(&op).unwrap(), "deployment.apps \"api\" deleted");
    let seen = log.lock().unwrap().clone();
    assert!(seen[0]
        .line
        .starts_with("DELETE /apis/apps/v1/namespaces/web/deployments/api"));
    let body: Value = serde_json::from_str(&seen[0].body).unwrap();
    assert_eq!(body["propagationPolicy"], "Background");

    let cluster = KubeWrite::Delete {
        target: target(&cfg, ""),
        resource: "clusterroles".into(),
        name: "system:x".into(),
    };
    assert_eq!(
        prepare_write(&cluster).unwrap().request_lines(),
        "DELETE /apis/rbac.authorization.k8s.io/v1/clusterroles/system:x?"
    );
}

#[test]
fn delete_errors_use_kubectl_wording_and_are_not_retried() {
    let dir = Dir::new("forbidden");
    let (url, log) = serve(|_, _| (503, status(503, "ServiceUnavailable", "try later")));
    let cfg = config(&dir, &url);
    let err = run(&KubeWrite::Delete {
        target: target(&cfg, "web"),
        resource: "pods".into(),
        name: "a".into(),
    })
    .unwrap_err();
    assert_eq!(err, "Error from server (ServiceUnavailable): try later");
    assert_eq!(log.lock().unwrap().len(), 1, "a change is sent once");
}

#[test]
fn diff_compares_live_with_the_dry_run_and_masks_secrets() {
    let dir = Dir::new("diff");
    let (url, log) = serve(|line, _| {
        let secret = |value: &str, extra: bool| {
            let mut data = serde_json::json!({"password": value, "user": "YWRtaW4="});
            if extra {
                data["token"] = "eA==".into();
            }
            serde_json::json!({"kind":"Secret","apiVersion":"v1","metadata":{"name":"db","namespace":"web","managedFields":[{"manager":"x"}]},"data":data}).to_string()
        };
        if line.starts_with("GET /api/v1/namespaces/web/secrets/db") {
            (200, secret("b2xk", false))
        } else if line.starts_with("PATCH /api/v1/namespaces/web/secrets/db") {
            (200, secret("bmV3", true))
        } else if line.starts_with("GET /api/v1/namespaces/web/configmaps/new") {
            (404, status(404, "NotFound", "configmaps \"new\" not found"))
        } else {
            (200, r#"{"kind":"ConfigMap","apiVersion":"v1","metadata":{"name":"new","namespace":"web"},"data":{"a":"1"}}"#.into())
        }
    });
    let cfg = config(&dir, &url);
    let out = run(&KubeWrite::Diff {
        target: target(&cfg, "web"),
        manifest: "apiVersion: v1\nkind: Secret\nmetadata:\n  name: db\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: new\n".into(),
    })
    .unwrap();
    assert!(
        out.contains("diff -u -N LIVE/v1.Secret.web.db MERGED/v1.Secret.web.db\n"),
        "{out}"
    );
    assert!(
        out.contains("-  password: '*** (before)'")
            || out.contains("-  password: \"*** (before)\""),
        "{out}"
    );
    assert!(out.contains("*** (after)"), "{out}");
    assert!(
        !out.contains("b2xk") && !out.contains("bmV3") && !out.contains("YWRtaW4="),
        "{out}"
    );
    assert!(!out.contains("managedFields"), "{out}");
    // An object that does not exist yet is all additions.
    assert!(
        out.contains("--- LIVE/v1.ConfigMap.web.new\n+++ MERGED/v1.ConfigMap.web.new\n@@ -0,0 +1,"),
        "{out}"
    );
    let seen = log.lock().unwrap().clone();
    assert!(seen
        .iter()
        .filter(|s| s.line.starts_with("PATCH"))
        .all(|s| s.line.contains("dryRun=All")));
}

#[test]
fn diff_of_an_unchanged_object_is_empty() {
    let dir = Dir::new("same");
    let object = r#"{"kind":"ConfigMap","apiVersion":"v1","metadata":{"name":"c","namespace":"web"},"data":{"a":"1"}}"#;
    let (url, _) = serve(move |_, _| (200, object.into()));
    let cfg = config(&dir, &url);
    let out = run(&KubeWrite::Diff {
        target: target(&cfg, "web"),
        manifest: "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: c\n".into(),
    })
    .unwrap();
    assert_eq!(out, "");
}

#[test]
fn manifests_kubectl_must_handle_fall_back_with_a_reason() {
    let dir = Dir::new("fallback");
    let cfg = config(&dir, "http://127.0.0.1:1");
    let apply = |manifest: &str, namespace: &str| {
        prepare_write(&KubeWrite::Apply {
            target: target(&cfg, namespace),
            manifest: manifest.into(),
            dry_run: false,
        })
        .err()
        .unwrap_or_default()
    };
    let custom = "apiVersion: example.com/v1\nkind: Widget\nmetadata:\n  name: w\n";
    assert!(apply(custom, "").contains("not in the API table"));
    assert!(apply("apiVersion: v1\nkind: List\nitems: []\n", "").contains("List"));
    assert!(apply("a: &x 1\nb: *x\n", "").contains("aliases"));
    assert!(apply("%YAML 1.1\n---\nkind: Pod\n", "").contains("directives"));
    assert!(apply("--- {apiVersion: v1}\n", "").contains("---"));
    assert!(apply(
        "apiVersion: v1\nkind: Pod\nmetadata:\n  generateName: x-\n",
        ""
    )
    .contains("metadata.name"));
    assert!(apply("# nothing\n---\n", "").contains("no resources"));
    let elsewhere = "apiVersion: v1\nkind: Pod\nmetadata:\n  name: p\n  namespace: other\n";
    assert!(apply(elsewhere, "web").contains("names namespace other"));
    assert!(
        apply(elsewhere, "").is_empty(),
        "no -n: the manifest's namespace wins"
    );
    assert!(prepare_write(&KubeWrite::Delete {
        target: target(&cfg, "web"),
        resource: "widgets".into(),
        name: "w".into(),
    })
    .is_err());
    assert!(prepare_write(&KubeWrite::Delete {
        target: target(&cfg, "web"),
        resource: "pods".into(),
        name: "a/b".into(),
    })
    .is_err());
}

#[test]
fn split_respects_markers_only_at_line_start() {
    let docs = split("a: 1\n---\nb: |\n  ---\n  text\n----\n...\nc: 3\n").unwrap();
    assert_eq!(docs, ["a: 1\n", "b: |\n  ---\n  text\n----\n", "c: 3\n"]);
}

#[test]
fn unified_diff_matches_diff_u() {
    // Checked against `diff -u` (macOS).
    let before = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n";
    let after = "a\nb\nc\nD\ne\nf\ng\nh\ni\nj\nk\nl\nm\n";
    assert_eq!(
        unified(before, after, "L", "M"),
        "diff -u -N L M\n--- L\n+++ M\n@@ -1,7 +1,7 @@\n a\n b\n c\n-d\n+D\n e\n f\n g\n@@ -10,3 +10,4 @@\n j\n k\n l\n+m\n"
    );
    // Six unchanged lines between two changes stay in one hunk, as in diff -u.
    assert!(unified(
        "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n",
        "a\nb\nc\nD\ne\nf\ng\nh\ni\nj\nk\n",
        "L",
        "M"
    )
    .contains("@@ -1,10 +1,11 @@"));
    assert_eq!(unified("x\n", "x\n", "L", "M"), "");
    assert_eq!(
        unified("x\n", "", "L", "M"),
        "diff -u -N L M\n--- L\n+++ M\n@@ -1 +0,0 @@\n-x\n"
    );
}

fn app_on(config: &str, api_writes: bool) -> crate::App {
    let mut app = crate::App::default();
    app.settings.config = config.into();
    app.settings.context = "dev".into();
    app.settings.api_writes = api_writes;
    app
}

#[test]
fn the_app_confirms_the_kubectl_line_then_deletes_through_the_api() {
    let dir = Dir::new("app-delete");
    let (url, log) = serve(|_, _| (200, "{}".into()));
    let cfg = config(&dir, &url);
    let legacy = || {
        crate::backend::kube_args("dev", &cfg, "web")
            .into_iter()
            .chain(["delete", "--wait=false", "pods/a"].map(String::from))
            .collect::<Vec<_>>()
    };
    let op = KubeWrite::Delete {
        target: target(&cfg, "web"),
        resource: "pods".into(),
        name: "a".into(),
    };
    // Setting off: exactly today's command, nothing native.
    let mut off = app_on(&cfg, false);
    let pending = off.pending_write("Delete", &op, legacy());
    assert_eq!(pending.args, legacy());
    assert!(pending.native.is_none());

    let mut app = app_on(&cfg, true);
    let pending = app.pending_write("Delete", &op, legacy());
    // Delete's kubectl line does not change; the API request is shown with it.
    assert_eq!(pending.args, legacy());
    assert_eq!(
        pending.native.as_ref().unwrap().request_lines(),
        "DELETE /api/v1/namespaces/web/pods/a?"
    );
    app.run_confirmed(pending);
    let record = app.jobs.history()[0].clone();
    assert_eq!(record.display(), format!("kubectl {}", legacy().join(" ")));
    assert_eq!(
        record.api.as_deref(),
        Some("DELETE /api/v1/namespaces/web/pods/a?")
    );
    let start = std::time::Instant::now();
    while app.jobs.history()[0].status == crate::jobs::CommandStatus::Running
        && start.elapsed() < Duration::from_secs(5)
    {
        app.poll();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(app.jobs.history()[0].status, crate::jobs::CommandStatus::Ok);
    assert!(log.lock().unwrap()[0]
        .line
        .starts_with("DELETE /api/v1/namespaces/web/pods/a"));
}

#[test]
fn apply_falls_back_to_the_same_server_side_command_and_says_why_once() {
    let dir = Dir::new("app-fallback");
    let cfg = config(&dir, "http://127.0.0.1:9");
    let mut app = app_on(&cfg, true);
    let op = KubeWrite::Apply {
        target: target(&cfg, ""),
        manifest: "apiVersion: example.com/v1\nkind: Widget\nmetadata:\n  name: w\n".into(),
        dry_run: false,
    };
    let pending = app.pending_write("Apply", &op, vec!["apply".into()]);
    assert!(pending.native.is_none());
    // kubectl runs the very line shown, still server-side.
    assert_eq!(pending.args, op.kubectl_args());
    assert!(pending.args.contains(&"--server-side".to_owned()));
    assert!(pending.input.is_some());
    assert_eq!(app.toasts.len(), 1);
    assert!(app.toasts[0].text.contains("not in the API table"));
    app.pending_write("Apply", &op, vec![]);
    assert_eq!(app.toasts.len(), 1, "told once per context");
}
