//! Shells and port forwards against a local server that answers plain HTTP reads and speaks
//! the Kubernetes WebSocket channel protocol for `exec` and `portforward`. No cluster is used.
use super::*;
use crate::kube_op::Target;
use futures::{SinkExt, StreamExt};
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{handshake::derive_accept_key, protocol::Role, Message};
use tokio_tungstenite::WebSocketStream;

/// A temp directory removed when the test ends.
struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("pesto-stream-{name}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    /// A kubeconfig whose only context `dev` reaches `server` with a static token.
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

fn target(config: &str, namespace: &str) -> Target {
    Target {
        config: config.into(),
        context: "dev".into(),
        namespace: namespace.into(),
    }
}

/// What the fake server saw: request lines, and the frames each WebSocket received.
#[derive(Default)]
struct Seen {
    requests: Vec<String>,
    frames: Vec<Vec<u8>>,
}
type Log = Arc<Mutex<Seen>>;

/// How the fake answers: a plain read gets `(status, body)`; an upgrade request gets either
/// an HTTP error `(status, body)` or a WebSocket session.
type Reads = Arc<dyn Fn(&str) -> (u16, String) + Send + Sync>;
type Session = Arc<
    dyn Fn(
            String,
            WebSocketStream<TcpStream>,
            Log,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

fn serve(reads: Reads, upgrade_error: Option<(u16, String)>, session: Session) -> (String, Log) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let log = Log::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            while let Ok((stream, _)) = listener.accept().await {
                let (reads, upgrade_error, session, log) = (
                    reads.clone(),
                    upgrade_error.clone(),
                    session.clone(),
                    log.clone(),
                );
                tokio::spawn(async move {
                    handle(stream, reads, upgrade_error, session, log).await;
                });
            }
        });
    });
    (url, seen)
}

async fn handle(
    stream: TcpStream,
    reads: Reads,
    upgrade_error: Option<(u16, String)>,
    session: Session,
    log: Log,
) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let line = line.trim().to_owned();
        let (mut key, mut upgrade, mut length) = (String::new(), false, 0usize);
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).await.unwrap();
            let header = header.trim();
            if header.is_empty() {
                break;
            }
            let (name, value) = header.split_once(':').unwrap_or((header, ""));
            match name.to_ascii_lowercase().as_str() {
                "sec-websocket-key" => key = value.trim().into(),
                "upgrade" => upgrade = value.trim().eq_ignore_ascii_case("websocket"),
                "content-length" => length = value.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
        let mut body = vec![0; length];
        if length > 0 {
            tokio::io::AsyncReadExt::read_exact(&mut reader, &mut body)
                .await
                .unwrap();
        }
        lock(&log).requests.push(line.clone());
        let reply = |code: u16, body: String| {
            format!(
                "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        if upgrade {
            if let Some((code, body)) = &upgrade_error {
                let text = reply(*code, body.clone());
                tokio::io::AsyncWriteExt::write_all(reader.get_mut(), text.as_bytes())
                    .await
                    .unwrap();
                continue;
            }
            let text = format!(
                "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\n\
                 sec-websocket-accept: {}\r\nsec-websocket-protocol: v5.channel.k8s.io\r\n\r\n",
                derive_accept_key(key.as_bytes())
            );
            let mut stream = reader.into_inner();
            tokio::io::AsyncWriteExt::write_all(&mut stream, text.as_bytes())
                .await
                .unwrap();
            let ws = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
            session(line, ws, log).await;
            return;
        }
        let (code, body) = reads(&line);
        let text = reply(code, body);
        tokio::io::AsyncWriteExt::write_all(reader.get_mut(), text.as_bytes())
            .await
            .unwrap();
    }
}

fn no_reads() -> Reads {
    Arc::new(|_| {
        (
            404,
            r#"{"kind":"Status","code":404,"reason":"NotFound","message":"not found"}"#.into(),
        )
    })
}

/// A shell that echoes stdin as stdout, and exits with `exit_code` when it reads "exit".
fn shell_session(exit_code: u8) -> Session {
    Arc::new(move |_, mut ws, log| {
        Box::pin(async move {
            while let Some(Ok(message)) = ws.next().await {
                let Message::Binary(frame) = message else {
                    continue;
                };
                lock(&log).frames.push(frame.to_vec());
                if frame.first() != Some(&0) {
                    continue;
                }
                let text = String::from_utf8_lossy(&frame[1..]).into_owned();
                if text.contains("exit") {
                    let status = if exit_code == 0 {
                        json!({"metadata": {}, "status": "Success"})
                    } else {
                        json!({"metadata": {}, "status": "Failure", "reason": "NonZeroExitCode",
                            "message": "command terminated with non-zero exit code",
                            "details": {"causes": [{"reason": "ExitCode", "message": exit_code.to_string()}]}})
                    };
                    let mut out = vec![3];
                    out.extend(status.to_string().bytes());
                    let _ = ws.send(Message::binary(out)).await;
                    let _ = ws.close(None).await;
                    return;
                }
                let mut out = vec![1];
                out.extend(format!("you said {text}").bytes());
                let _ = ws.send(Message::binary(out)).await;
            }
        })
    })
}

/// A port forward whose pod side echoes every byte back, or fails with `error`.
fn forward_session(error: Option<&'static str>) -> Session {
    Arc::new(move |line, mut ws, log| {
        Box::pin(async move {
            let port: u16 = line
                .split("ports=")
                .nth(1)
                .and_then(|p| p.split([' ', '&']).next())
                .and_then(|p| p.parse().ok())
                .unwrap_or(0);
            let [lo, hi] = port.to_le_bytes();
            let _ = ws.send(Message::binary(vec![0, lo, hi])).await;
            let _ = ws.send(Message::binary(vec![1, lo, hi])).await;
            if let Some(error) = error {
                let mut out = vec![1];
                out.extend(error.bytes());
                let _ = ws.send(Message::binary(out)).await;
                let _ = ws.close(None).await;
                return;
            }
            while let Some(Ok(message)) = ws.next().await {
                let Message::Binary(frame) = message else {
                    continue;
                };
                lock(&log).frames.push(frame.to_vec());
                if frame.first() == Some(&0) && frame.len() > 1 {
                    let _ = ws.send(Message::binary(frame.to_vec())).await;
                }
            }
        })
    })
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn shell_op(config: &str, container: &str) -> KubeOp {
    KubeOp::Shell {
        target: target(config, "web"),
        pod: "api-1".into(),
        container: container.into(),
    }
}

/// Collects a remote shell's output until `needle` shows up.
fn read_until(shell: &RemoteShell, text: &mut String, needle: &str) {
    wait_for(needle, || {
        for bytes in shell.output.try_iter() {
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
        text.contains(needle)
    });
}

#[test]
fn shell_runs_over_the_exec_websocket_and_ends_with_its_status() {
    let dir = Dir::new("shell");
    let (url, log) = serve(no_reads(), None, shell_session(0));
    let config = dir.kubeconfig(&url);
    let plan = prepare_shell(&shell_op(&config, "app")).unwrap();
    let request = plan.request_line();
    assert!(
        request.starts_with("GET /api/v1/namespaces/web/pods/api-1/exec?"),
        "{request}"
    );
    assert!(
        request.contains("container=app") && request.contains("tty=true"),
        "{request}"
    );
    let shell = plan.start(AwsEnv::default(), || {});
    shell.resize.send((120, 40)).unwrap();
    shell.input.send(b"ls\n".to_vec()).unwrap();
    let mut text = String::new();
    read_until(&shell, &mut text, "you said ls");
    shell.input.send(b"exit\n".to_vec()).unwrap();
    let end = shell.exit.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(end, Ok(()));
    let seen = lock(&log);
    let exec = &seen.requests[0];
    assert!(
        exec.contains("/pods/api-1/exec?") && exec.contains("command=%2Fbin%2Fsh"),
        "{exec}"
    );
    assert!(
        exec.contains("stdin=true") && !exec.contains("stderr=true"),
        "{exec}"
    );
    let resize = seen
        .frames
        .iter()
        .find(|f| f.first() == Some(&4))
        .expect("a resize frame");
    let size: Value = serde_json::from_slice(&resize[1..]).unwrap();
    assert_eq!(size, json!({"Width": 120, "Height": 40}));
}

#[test]
fn shell_reports_a_non_zero_exit_like_kubectl() {
    let dir = Dir::new("shell-exit");
    let (url, _) = serve(no_reads(), None, shell_session(3));
    let plan = prepare_shell(&shell_op(&dir.kubeconfig(&url), "")).unwrap();
    assert!(!plan.request_line().contains("container="));
    let shell = plan.start(AwsEnv::default(), || {});
    shell.input.send(b"exit\n".to_vec()).unwrap();
    let end = shell.exit.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(end, Err("command terminated with exit code 3".into()));
    let mut text = String::new();
    read_until(&shell, &mut text, "command terminated with exit code 3");
}

#[test]
fn shell_refused_by_the_server_prints_the_error_in_the_terminal() {
    let dir = Dir::new("shell-forbidden");
    let forbidden = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","code":403,"reason":"Forbidden","message":"pods \"api-1\" is forbidden: cannot create resource \"pods/exec\""}"#;
    let (url, _) = serve(no_reads(), Some((403, forbidden.into())), shell_session(0));
    let plan = prepare_shell(&shell_op(&dir.kubeconfig(&url), "app")).unwrap();
    let shell = plan.start(AwsEnv::default(), || {});
    let end = shell.exit.recv_timeout(Duration::from_secs(10)).unwrap();
    let reason = end.unwrap_err();
    assert!(
        reason.starts_with("Error from server (Forbidden): pods \"api-1\" is forbidden"),
        "{reason}"
    );
    let mut text = String::new();
    read_until(&shell, &mut text, "Error from server (Forbidden)");
}

#[test]
fn shell_stops_when_the_session_goes_away() {
    let dir = Dir::new("shell-stop");
    let (url, _) = serve(no_reads(), None, shell_session(0));
    let plan = prepare_shell(&shell_op(&dir.kubeconfig(&url), "app")).unwrap();
    let shell = plan.start(AwsEnv::default(), || {});
    shell.input.send(b"hello\n".to_vec()).unwrap();
    let mut text = String::new();
    read_until(&shell, &mut text, "you said hello");
    shell.stop.store(true, Ordering::Relaxed);
    let end = shell.exit.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(end, Err("cancelled".into()));
}

#[test]
fn shells_and_forwards_fall_back_where_the_api_path_cannot_follow_kubectl() {
    let dir = Dir::new("fallback");
    let config = dir.kubeconfig("http://127.0.0.1:9");
    let all = KubeOp::Shell {
        target: target(&config, ALL_NAMESPACES),
        pod: "api-1".into(),
        container: String::new(),
    };
    assert!(prepare_shell(&all).is_err());
    let odd = KubeOp::Shell {
        target: target(&config, "web"),
        pod: "a/b".into(),
        container: String::new(),
    };
    assert_eq!(
        prepare_shell(&odd).err().as_deref(),
        Some("unsupported resource name")
    );
    let forward = |resource: &'static str, local: u16| KubeOp::PortForward {
        target: target(&config, "web"),
        resource,
        name: "api".into(),
        local,
        remote: 80,
    };
    assert!(prepare_forward(&forward("statefulsets", 8080)).is_err());
    assert!(prepare_forward(&forward("pods", 0)).is_err());
    for resource in ["pods", "services", "deployments"] {
        let plan = prepare_forward(&forward(resource, 8080)).unwrap();
        assert!(
            plan.request_line().contains("portforward?ports="),
            "{resource}"
        );
    }
    let missing = KubeOp::PortForward {
        target: Target {
            context: "nope".into(),
            ..target(&config, "web")
        },
        resource: "pods",
        name: "api".into(),
        local: 8080,
        remote: 80,
    };
    assert_eq!(
        prepare_forward(&missing).err().as_deref(),
        Some("context nope is not in the kubeconfig")
    );
}

fn running_pod(name: &str, ready: bool, created: &str) -> Value {
    json!({
        "metadata": {"name": name, "creationTimestamp": created},
        "spec": {"containers": [{"name": "app", "ports": [{"name": "http", "containerPort": 8080}]}]},
        "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": if ready {"True"} else {"False"}}]}
    })
}

/// Reads for a namespace with a service `api` (port 80 → named port `http`), a deployment
/// `api`, and pods `api-old` (ready) and `api-new` (not ready).
fn cluster_reads() -> Reads {
    Arc::new(|line: &str| {
        let path = line.split(' ').nth(1).unwrap_or_default();
        let ok = |v: Value| (200, v.to_string());
        if path.starts_with("/api/v1/namespaces/web/pods/api-1") {
            ok(running_pod("api-1", true, "2026-12-01T00:00:00Z"))
        } else if path.starts_with("/api/v1/namespaces/web/pods/pending") {
            ok(json!({"metadata": {"name": "pending"}, "status": {"phase": "Pending"}}))
        } else if path.starts_with("/api/v1/namespaces/web/services/api") {
            ok(
                json!({"spec": {"selector": {"app": "api"}, "ports": [{"port": 80, "targetPort": "http"}]}}),
            )
        } else if path.starts_with("/apis/apps/v1/namespaces/web/deployments/api") {
            ok(json!({"spec": {"selector": {"matchLabels": {"app": "api"}}}}))
        } else if path.starts_with("/api/v1/namespaces/web/pods?")
            && path.contains("labelSelector=app%3Dapi")
        {
            ok(json!({"items": [
                running_pod("api-new", false, "2026-12-02T00:00:00Z"),
                running_pod("api-old", true, "2026-12-01T00:00:00Z"),
            ], "metadata": {}}))
        } else {
            (
                404,
                r#"{"kind":"Status","code":404,"reason":"NotFound","message":"not found"}"#.into(),
            )
        }
    })
}

fn forward_op(config: &str, resource: &'static str, name: &str) -> KubeOp {
    KubeOp::PortForward {
        target: target(config, "web"),
        resource,
        name: name.into(),
        local: 8080,
        remote: 80,
    }
}

/// Starts `op` on a free local port and returns the forward with its address.
fn start(op: &KubeOp) -> NativeForward {
    prepare_forward(op)
        .unwrap()
        .start_on(0, AwsEnv::default(), || {})
        .unwrap()
}

/// Sends `bytes` through the forward and returns what came back.
fn round_trip(forward: &NativeForward, bytes: &[u8]) -> Vec<u8> {
    let mut tcp = std::net::TcpStream::connect(forward.addr).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    tcp.write_all(bytes).unwrap();
    let mut back = vec![0; bytes.len()];
    tcp.read_exact(&mut back).unwrap();
    back
}

#[test]
fn pod_forward_carries_bytes_and_logs_like_kubectl() {
    let dir = Dir::new("forward-pod");
    let (url, log) = serve(cluster_reads(), None, forward_session(None));
    let mut forward = start(&forward_op(&dir.kubeconfig(&url), "pods", "api-1"));
    wait_for("the forward to start", || {
        forward.tail().contains("Forwarding from")
    });
    assert_eq!(round_trip(&forward, b"ping"), b"ping");
    assert!(forward.running());
    let tail = forward.tail();
    assert!(
        tail.contains("Forwarding from 127.0.0.1:8080 -> 80"),
        "{tail}"
    );
    assert!(tail.contains("Handling connection for 8080"), "{tail}");
    let requests = lock(&log).requests.clone();
    assert!(
        requests
            .iter()
            .any(|r| r.contains("/pods/api-1/portforward?") && r.contains("ports=80")),
        "{requests:?}"
    );
    // Each local connection gets its own WebSocket.
    assert_eq!(round_trip(&forward, b"again"), b"again");
    let sockets = lock(&log)
        .requests
        .iter()
        .filter(|r| r.contains("portforward"))
        .count();
    assert_eq!(sockets, 2);
}

#[test]
fn service_forward_picks_a_ready_pod_and_its_named_target_port() {
    let dir = Dir::new("forward-svc");
    let (url, log) = serve(cluster_reads(), None, forward_session(None));
    let forward = start(&forward_op(&dir.kubeconfig(&url), "services", "api"));
    wait_for("the forward to start", || {
        forward.tail().contains("Forwarding from")
    });
    assert_eq!(round_trip(&forward, b"svc"), b"svc");
    let requests = lock(&log).requests.clone();
    assert!(
        requests
            .iter()
            .any(|r| r.contains("/pods/api-old/portforward?") && r.contains("ports=8080")),
        "{requests:?}"
    );
}

#[test]
fn deployment_forward_uses_the_selector_and_the_port_as_given() {
    let dir = Dir::new("forward-deploy");
    let (url, log) = serve(cluster_reads(), None, forward_session(None));
    let forward = start(&forward_op(&dir.kubeconfig(&url), "deployments", "api"));
    wait_for("the forward to start", || {
        forward.tail().contains("Forwarding from")
    });
    assert_eq!(round_trip(&forward, b"dep"), b"dep");
    let requests = lock(&log).requests.clone();
    assert!(
        requests
            .iter()
            .any(|r| r.contains("/pods/api-old/portforward?") && r.contains("ports=80")),
        "{requests:?}"
    );
}

#[test]
fn forward_to_a_pod_that_is_not_running_stops_with_kubectls_message() {
    let dir = Dir::new("forward-pending");
    let (url, _) = serve(cluster_reads(), None, forward_session(None));
    let mut forward = start(&forward_op(&dir.kubeconfig(&url), "pods", "pending"));
    wait_for("the forward to stop", || !forward.running());
    let tail = forward.tail();
    assert!(
        tail.contains("unable to forward port because pod is not running. Current status=Pending"),
        "{tail}"
    );
}

#[test]
fn port_error_from_the_pod_is_logged_and_the_forward_keeps_running() {
    let dir = Dir::new("forward-error");
    let (url, _) = serve(
        cluster_reads(),
        None,
        forward_session(Some("connection refused")),
    );
    let mut forward = start(&forward_op(&dir.kubeconfig(&url), "pods", "api-1"));
    wait_for("the forward to start", || {
        forward.tail().contains("Forwarding from")
    });
    let mut tcp = std::net::TcpStream::connect(forward.addr).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut buf = [0u8; 8];
    // The pod side closes; the local connection sees end of stream.
    let _ = tcp.read(&mut buf);
    wait_for("the error line", || {
        forward.tail().contains("connection refused")
    });
    assert!(forward
        .tail()
        .contains("an error occurred forwarding 8080 -> 80: connection refused"));
    assert!(forward.running());
}

#[test]
fn a_busy_local_port_fails_at_once_and_dropping_a_forward_frees_its_port() {
    let dir = Dir::new("forward-busy");
    let (url, _) = serve(cluster_reads(), None, forward_session(None));
    let config = dir.kubeconfig(&url);
    let forward = start(&forward_op(&config, "pods", "api-1"));
    let port = forward.addr.port();
    let busy = prepare_forward(&forward_op(&config, "pods", "api-1"))
        .unwrap()
        .start_on(port, AwsEnv::default(), || {});
    assert!(busy
        .err()
        .unwrap()
        .starts_with("Unable to listen on 127.0.0.1:8080"));
    drop(forward);
    wait_for("the port to be released", || {
        std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
    });
}

#[test]
fn selectors_and_ports_resolve_like_kubectl() {
    let service = json!({"spec": {"selector": {"tier": "web", "app": "api"}, "ports": [
        {"port": 80, "targetPort": 8080},
        {"port": 443, "targetPort": "https"},
        {"port": 9000},
        {"port": 9100, "targetPort": "9101"},
    ]}});
    assert_eq!(
        service_selector(&service).as_deref(),
        Some("app=api,tier=web")
    );
    assert_eq!(service_selector(&json!({"spec": {}})), None);
    assert_eq!(service_target(&service, 80), Some(PortRef::Number(8080)));
    assert_eq!(
        service_target(&service, 443),
        Some(PortRef::Name("https".into()))
    );
    assert_eq!(service_target(&service, 9000), Some(PortRef::Number(9000)));
    assert_eq!(service_target(&service, 9100), Some(PortRef::Number(9101)));
    assert_eq!(service_target(&service, 81), None);
    let selector = json!({
        "matchLabels": {"app": "api"},
        "matchExpressions": [
            {"key": "env", "operator": "In", "values": ["prod", "stage"]},
            {"key": "canary", "operator": "DoesNotExist"},
            {"key": "zone", "operator": "NotIn", "values": ["a"]},
            {"key": "team", "operator": "Exists"},
        ]
    });
    assert_eq!(
        label_selector(&selector).as_deref(),
        Some("app=api,env in (prod,stage),!canary,zone notin (a),team")
    );
    assert_eq!(label_selector(&json!({})), None);
    let pod = running_pod("p", true, "");
    assert_eq!(
        container_port(&pod, &PortRef::Name("http".into())),
        Some(8080)
    );
    assert_eq!(container_port(&pod, &PortRef::Name("grpc".into())), None);
    assert_eq!(container_port(&pod, &PortRef::Number(1234)), Some(1234));
    let mut deleting = running_pod("going", true, "2026-12-09T00:00:00Z");
    deleting["metadata"]["deletionTimestamp"] = json!("2026-12-10T00:00:00Z");
    let picked = best_pod(vec![
        json!({"metadata": {"name": "pending", "creationTimestamp": "2026-12-08T00:00:00Z"}, "status": {"phase": "Pending"}}),
        deleting,
        running_pod("old-ready", true, "2026-12-01T00:00:00Z"),
        running_pod("new-ready", true, "2026-12-05T00:00:00Z"),
        running_pod("newest-unready", false, "2026-12-07T00:00:00Z"),
    ]);
    assert_eq!(picked.unwrap()["metadata"]["name"], "new-ready");
}

#[test]
fn exit_statuses_read_like_kubectl() {
    let status = |v: Value| Some(serde_json::from_value::<Status>(v).unwrap());
    assert_eq!(exit_of(status(json!({"status": "Success"}))), Ok(()));
    assert_eq!(
        exit_of(status(
            json!({"status": "Failure", "reason": "NonZeroExitCode", "message": "x",
            "details": {"causes": [{"reason": "ExitCode", "message": "127"}]}})
        )),
        Err("command terminated with exit code 127".into())
    );
    assert_eq!(
        exit_of(status(
            json!({"status": "Failure", "message": "container not found (\"x\")"})
        )),
        Err("container not found (\"x\")".into())
    );
    assert!(exit_of(None).is_err());
}
