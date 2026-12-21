//! Pod shells and port forwards over the Kubernetes API's WebSocket subresources
//! (`pods/exec`, `pods/portforward`) instead of `kubectl exec` and `kubectl port-forward`
//! (issue #13). kube's `ws` feature speaks the channel protocol (v5, falling back to v4).
//!
//! Both start at once and connect in the background, so a slow exec plugin never blocks the
//! UI. Credentials come from the same [`Connection`] as the reads: the context's exec plugin
//! runs through Pesto, and its cached token is renewed as it expires.
use super::*;
use crate::terminal::RemoteShell;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Status;
use kube::api::{Api, AttachParams, TerminalSize};
use std::sync::mpsc;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The command `kubectl exec -it … -- /bin/sh` runs; kept identical to the kubectl path.
const SHELL: &str = "/bin/sh";

/// A namespace and an object name that can go into an API path literally.
fn checked(conn: &Connection, name: &str) -> Result<String, String> {
    let namespace = conn.namespace.clone();
    if namespace == ALL_NAMESPACES || !is_dns_label(&namespace) {
        return Err(format!("{namespace:?} is not a single valid namespace"));
    }
    if matches!(name, "" | "." | "..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
    {
        return Err("unsupported resource name".into());
    }
    Ok(namespace)
}

/// Gets a client off the async workers: the exec plugin (if any) blocks while it runs.
async fn client_for(
    conn: &Connection,
    stop: &Arc<AtomicBool>,
    aws: &AwsEnv,
) -> Result<(kube::Client, bool), String> {
    let (conn, stop, aws) = (conn.clone(), stop.clone(), aws.clone());
    tokio::task::spawn_blocking(move || conn.client(&stop, &aws))
        .await
        .map_err(|e| format!("Unable to connect to the server: {e}"))?
}

/// Whether a kube error is the server refusing the credential.
fn unauthorized(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(status) if status.code == 401)
}

fn message(e: kube::Error) -> String {
    Failure::from(e).into_message()
}

// ---------------------------------------------------------------------------------------------
// Shells

/// `kubectl exec -it <pod> [-c <container>] -- /bin/sh`, ready to run over the API.
pub struct ShellPlan {
    conn: Connection,
    namespace: String,
    pod: String,
    container: String,
}

/// Whether the shell in `op` can run over the API, and if not, why kubectl must run it.
pub fn prepare_shell(op: &KubeOp) -> Result<ShellPlan, String> {
    let KubeOp::Shell {
        target,
        pod,
        container,
    } = op
    else {
        return Err("not a pod shell".into());
    };
    let conn = connect(target, true)?;
    let namespace = checked(&conn, pod)?;
    if container == backend::ALL_CONTAINERS {
        return Err("no container is selected".into());
    }
    Ok(ShellPlan {
        conn,
        namespace,
        pod: pod.clone(),
        container: container.clone(),
    })
}

impl ShellPlan {
    fn params(&self) -> AttachParams {
        let params = AttachParams::interactive_tty();
        if self.container.is_empty() {
            params
        } else {
            params.container(self.container.clone())
        }
    }
    /// The upgrade request, for the history tooltip.
    pub fn request_line(&self) -> String {
        match Request::new(format!("/api/v1/namespaces/{}/pods", self.namespace)).exec(
            &self.pod,
            [SHELL],
            &self.params(),
        ) {
            Ok(request) => format!("GET {} (WebSocket)", request.uri()),
            Err(_) => format!(
                "GET /api/v1/namespaces/{}/pods/{}/exec (WebSocket)",
                self.namespace, self.pod
            ),
        }
    }
    /// Starts the shell in the background and returns the channels the terminal uses. Errors
    /// (no permission, no such container, no /bin/sh) are printed into the terminal the way
    /// kubectl prints them, and end the session as failed.
    pub fn start(self, aws: AwsEnv, wake: impl Fn() + Send + Sync + 'static) -> RemoteShell {
        let (input, input_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize, resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (out_tx, output) = mpsc::channel();
        let (exit_tx, exit) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let wake = Arc::new(wake);
        std::thread::spawn(move || {
            let end = match runtime() {
                Ok(rt) => rt.block_on(self.run(&aws, &flag, input_rx, resize_rx, &out_tx, &wake)),
                Err(e) => Err(e),
            };
            if let Err(reason) = &end {
                // kubectl writes its error to the terminal before it exits.
                let _ = out_tx.send(format!("\r\n{reason}\r\n").into_bytes());
            }
            let _ = exit_tx.send(end);
            wake();
        });
        RemoteShell {
            input,
            resize,
            output,
            exit,
            stop,
        }
    }

    async fn run(
        self,
        aws: &AwsEnv,
        stop: &Arc<AtomicBool>,
        mut input: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
        mut resize: tokio::sync::mpsc::UnboundedReceiver<(u16, u16)>,
        output: &mpsc::Sender<Vec<u8>>,
        wake: &Arc<impl Fn() + Send + Sync + 'static>,
    ) -> Result<(), String> {
        let params = self.params();
        let attach = async {
            let (client, cached) = client_for(&self.conn, stop, aws).await?;
            let pods: Api<Pod> = Api::namespaced(client, &self.namespace);
            match pods.exec(&self.pod, [SHELL], &params).await {
                // A cached token the server no longer accepts: get a new one, once.
                Err(e) if cached && unauthorized(&e) => {
                    self.conn.forget();
                    let (client, _) = client_for(&self.conn, stop, aws).await?;
                    let pods: Api<Pod> = Api::namespaced(client, &self.namespace);
                    pods.exec(&self.pod, [SHELL], &params)
                        .await
                        .map_err(message)
                }
                other => other.map_err(message),
            }
        };
        let mut attached = tokio::select! {
            attached = tokio::time::timeout(REQUEST_TIMEOUT, attach) => attached.unwrap_or_else(|_| Err(format!(
                "Unable to connect to the server: no answer within {} seconds",
                REQUEST_TIMEOUT.as_secs()
            )))?,
            () = cancelled(stop) => return Err("cancelled".into()),
        };
        let (Some(mut stdin), Some(mut stdout), Some(mut sizes), Some(status)) = (
            attached.stdin(),
            attached.stdout(),
            attached.terminal_size(),
            attached.take_status(),
        ) else {
            return Err("the API server did not open the terminal streams".into());
        };
        let to_pod = async {
            loop {
                tokio::select! {
                    bytes = input.recv() => match bytes {
                        Some(bytes) => if stdin.write_all(&bytes).await.is_err() { break },
                        None => break, // The session went away.
                    },
                    size = resize.recv() => if let Some((width, height)) = size {
                        // A full queue only drops an intermediate size; the next one wins.
                        let _ = sizes.try_send(TerminalSize { width, height });
                    },
                }
            }
        };
        let from_pod = async {
            let mut buf = vec![0u8; 8192];
            while let Ok(n) = stdout.read(&mut buf).await {
                if n == 0 || output.send(buf[..n].to_vec()).is_err() {
                    break;
                }
                wake();
            }
        };
        tokio::select! {
            () = from_pod => {}
            () = to_pod => {}
            () = cancelled(stop) => {
                attached.abort();
                return Err("cancelled".into());
            }
        }
        let status = tokio::time::timeout(Duration::from_secs(5), status)
            .await
            .ok()
            .flatten();
        attached.abort();
        exit_of(status)
    }
}

/// The shell's end as kubectl reports it: nothing for success, `command terminated with exit
/// code N` for a non-zero exit, the server's message otherwise.
fn exit_of(status: Option<Status>) -> Result<(), String> {
    let Some(status) = status else {
        return Err("the connection to the pod closed without an exit status".into());
    };
    if status.status.as_deref() == Some("Success") {
        return Ok(());
    }
    if status.reason.as_deref() == Some("NonZeroExitCode") {
        if let Some(code) = status
            .details
            .iter()
            .flat_map(|d| d.causes.iter().flatten())
            .find(|c| c.reason.as_deref() == Some("ExitCode"))
            .and_then(|c| c.message.clone())
        {
            return Err(format!("command terminated with exit code {code}"));
        }
    }
    Err(status
        .message
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "the shell failed".into()))
}

// ---------------------------------------------------------------------------------------------
// Port forwards

/// `kubectl port-forward <resource>/<name> L:R --address=127.0.0.1`, ready to run over the API.
pub struct ForwardPlan {
    conn: Connection,
    namespace: String,
    resource: &'static str,
    name: String,
    local: u16,
    remote: u16,
}

/// Whether the forward in `op` can run over the API, and if not, why kubectl must run it.
pub fn prepare_forward(op: &KubeOp) -> Result<ForwardPlan, String> {
    let KubeOp::PortForward {
        target,
        resource,
        name,
        local,
        remote,
    } = op
    else {
        return Err("not a port forward".into());
    };
    if !["pods", "services", "deployments"].contains(resource) {
        return Err(format!("{resource} cannot be forwarded through the API"));
    }
    if *local == 0 || *remote == 0 {
        return Err("port zero is not allowed".into());
    }
    let conn = connect(target, true)?;
    let namespace = checked(&conn, name)?;
    Ok(ForwardPlan {
        conn,
        namespace,
        resource,
        name: name.clone(),
        local: *local,
        remote: *remote,
    })
}

/// What a running forward has printed and whether it has stopped (`Some(ok)`).
#[derive(Default)]
struct ForwardState {
    tail: String,
    ended: Option<bool>,
}
impl ForwardState {
    fn say(&mut self, line: &str) {
        self.tail.push_str(line);
        self.tail.push('\n');
        if self.tail.len() > 4096 {
            let cut = self.tail.len() - 4096;
            let cut = (cut..self.tail.len())
                .find(|i| self.tail.is_char_boundary(*i))
                .unwrap_or(0);
            self.tail.drain(..cut);
        }
    }
}

/// A forward served by Pesto: a listener on 127.0.0.1, one WebSocket per accepted connection.
/// Dropping it closes the listener and every open connection.
pub struct NativeForward {
    state: Arc<Mutex<ForwardState>>,
    stop: Arc<AtomicBool>,
    record: Option<crate::jobs::LiveRecord>,
    /// Ended the history record already.
    reported: bool,
    #[cfg(test)]
    addr: std::net::SocketAddr,
}

impl ForwardPlan {
    /// The request each connection makes, for the history tooltip. For a service or a
    /// deployment the pod is only known once the forward starts.
    pub fn request_line(&self) -> String {
        let base = format!("/api/v1/namespaces/{}", self.namespace);
        let pods = format!("GET {base}/pods/{{pod}}/portforward?ports={{port}} (WebSocket)");
        match self.resource {
            "pods" => format!(
                "GET {base}/pods/{}\nGET {base}/pods/{}/portforward?ports={} (WebSocket)",
                self.name, self.name, self.remote
            ),
            "services" => format!(
                "GET {base}/services/{}\nGET {base}/pods?labelSelector=…\n{pods}",
                self.name
            ),
            _ => format!(
                "GET /apis/apps/v1/namespaces/{}/deployments/{}\nGET {base}/pods?labelSelector=…\n{pods}",
                self.namespace, self.name
            ),
        }
    }

    /// Binds 127.0.0.1:`local` now (so a busy port fails at once) and serves in the background.
    pub fn start(
        self,
        aws: AwsEnv,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<NativeForward, String> {
        let local = self.local;
        self.start_on(local, aws, wake)
    }

    fn start_on(
        self,
        bind: u16,
        aws: AwsEnv,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<NativeForward, String> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", bind))
            .map_err(|e| format!("Unable to listen on 127.0.0.1:{}: {e}", self.local))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        #[cfg(test)]
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let state = Arc::new(Mutex::new(ForwardState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, flag) = (state.clone(), stop.clone());
        std::thread::spawn(move || {
            let result = runtime().and_then(|rt| {
                rt.block_on(async {
                    tokio::select! {
                        r = self.serve(listener, &aws, &flag, &shared, &wake) => r,
                        () = cancelled(&flag) => Ok(()),
                    }
                })
            });
            let mut state = lock(&shared);
            if let Err(e) = &result {
                state.say(&format!("error: {e}"));
            }
            state.ended = Some(result.is_ok());
            drop(state);
            wake();
        });
        Ok(NativeForward {
            state,
            stop,
            record: None,
            reported: false,
            #[cfg(test)]
            addr,
        })
    }

    async fn serve(
        &self,
        listener: std::net::TcpListener,
        aws: &AwsEnv,
        stop: &Arc<AtomicBool>,
        state: &Arc<Mutex<ForwardState>>,
        wake: &(impl Fn() + Send + Sync + 'static),
    ) -> Result<(), String> {
        let listener = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
        let (client, _) = client_for(&self.conn, stop, aws).await?;
        let (pod, port) = tokio::time::timeout(REQUEST_TIMEOUT, self.resolve(&client))
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "Unable to connect to the server: no answer within {} seconds",
                    REQUEST_TIMEOUT.as_secs()
                ))
            })?;
        lock(state).say(&format!(
            "Forwarding from 127.0.0.1:{} -> {}",
            self.local, self.remote
        ));
        wake();
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (tcp, _) = accepted.map_err(|e| e.to_string())?;
                    lock(state).say(&format!("Handling connection for {}", self.local));
                    wake();
                    let job = Connect {
                        conn: self.conn.clone(),
                        fallback: client.clone(),
                        namespace: self.namespace.clone(),
                        pod: pod.clone(),
                        port,
                        local: self.local,
                        remote: self.remote,
                        aws: aws.clone(),
                        stop: stop.clone(),
                        state: state.clone(),
                    };
                    connections.spawn(job.run(tcp));
                }
                Some(done) = connections.join_next() => {
                    // A connection that found the pod gone ends the forward, like kubectl.
                    if let Ok(Err(fatal)) = done {
                        return Err(fatal);
                    }
                }
            }
        }
    }

    /// The pod and container port to forward to, the way kubectl picks them.
    async fn resolve(&self, client: &kube::Client) -> Result<(String, u16), String> {
        let base = format!("/api/v1/namespaces/{}", self.namespace);
        let get = |collection: String, name: String| async move {
            let text = client
                .request_text(
                    Request::new(collection)
                        .get(&name, &Default::default())
                        .map_err(|e| e.to_string())?,
                )
                .await
                .map_err(message)?;
            serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("Invalid cluster response: {e}"))
        };
        let (pod, port) = match self.resource {
            "pods" => (
                get(format!("{base}/pods"), self.name.clone()).await?,
                PortRef::Number(self.remote),
            ),
            "services" => {
                let service = get(format!("{base}/services"), self.name.clone()).await?;
                let selector = service_selector(&service).ok_or_else(|| {
                    format!(
                        "invalid service '{}': Service is defined without a selector",
                        self.name
                    )
                })?;
                let port = service_target(&service, self.remote).ok_or_else(|| {
                    format!(
                        "Service {} does not have a service port {}",
                        self.name, self.remote
                    )
                })?;
                (self.first_pod(client, &selector).await?, port)
            }
            _ => {
                let deployment = get(
                    format!("/apis/apps/v1/namespaces/{}/deployments", self.namespace),
                    self.name.clone(),
                )
                .await?;
                let selector = label_selector(&deployment["spec"]["selector"])
                    .ok_or("the deployment has no selector")?;
                (
                    self.first_pod(client, &selector).await?,
                    PortRef::Number(self.remote),
                )
            }
        };
        let name = pod["metadata"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let phase = pod["status"]["phase"].as_str().unwrap_or("Unknown");
        if phase != "Running" {
            return Err(format!(
                "unable to forward port because pod is not running. Current status={phase}"
            ));
        }
        let port = container_port(&pod, &port).ok_or_else(|| match &port {
            PortRef::Name(n) => format!("Pod '{name}' does not have a named port '{n}'"),
            PortRef::Number(n) => format!("Pod '{name}' has no port {n}"),
        })?;
        Ok((name, port))
    }

    async fn first_pod(&self, client: &kube::Client, selector: &str) -> Result<Value, String> {
        let path = format!("/api/v1/namespaces/{}/pods", self.namespace);
        let params = ListParams::default().labels(selector);
        let items = pages(client, &path, &params)
            .await
            .map_err(Failure::into_message)?;
        best_pod(items).ok_or_else(|| format!("no pods found for {}/{}", self.resource, self.name))
    }
}

/// One accepted local connection and the WebSocket that carries it.
struct Connect {
    conn: Connection,
    /// The client the forward started with; used when the context has no exec plugin.
    fallback: kube::Client,
    namespace: String,
    pod: String,
    port: u16,
    local: u16,
    remote: u16,
    aws: AwsEnv,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<ForwardState>>,
}
impl Connect {
    /// `Err` only when the forward as a whole must stop (the pod is gone).
    async fn run(self, mut tcp: tokio::net::TcpStream) -> Result<(), String> {
        let report = |e: String| {
            lock(&self.state).say(&format!(
                "an error occurred forwarding {} -> {}: {e}",
                self.local, self.remote
            ));
        };
        let (client, cached) = if self.conn.exec.is_some() {
            // Each connection renews an expiring plugin token through the cache.
            match client_for(&self.conn, &self.stop, &self.aws).await {
                Ok(c) => c,
                Err(e) => {
                    report(e);
                    return Ok(());
                }
            }
        } else {
            (self.fallback.clone(), false)
        };
        let pods: Api<Pod> = Api::namespaced(client, &self.namespace);
        let forwarder = match pods.portforward(&self.pod, &[self.port]).await {
            Err(e) if cached && unauthorized(&e) => {
                self.conn.forget();
                match client_for(&self.conn, &self.stop, &self.aws).await {
                    Ok((client, _)) => {
                        Api::<Pod>::namespaced(client, &self.namespace)
                            .portforward(&self.pod, &[self.port])
                            .await
                    }
                    Err(e) => {
                        report(e);
                        return Ok(());
                    }
                }
            }
            other => other,
        };
        let mut forwarder = match forwarder {
            Ok(f) => f,
            Err(kube::Error::Api(status)) if status.code == 404 => {
                return Err(format!("lost connection to pod {}", self.pod));
            }
            Err(e) => {
                report(message(e));
                return Ok(());
            }
        };
        let (Some(mut upstream), Some(error)) = (
            forwarder.take_stream(self.port),
            forwarder.take_error(self.port),
        ) else {
            report("the API server did not open the port stream".into());
            return Ok(());
        };
        tokio::select! {
            copied = tokio::io::copy_bidirectional(&mut tcp, &mut upstream) => {
                if let Err(e) = copied {
                    if e.kind() != std::io::ErrorKind::ConnectionReset {
                        report(e.to_string());
                    }
                }
            }
            Some(e) = error => report(e),
        }
        drop(upstream);
        let _ = tcp.shutdown().await;
        let _ = forwarder.join().await;
        Ok(())
    }
}

impl NativeForward {
    /// Ties a command-history entry to this forward's lifetime.
    pub fn track(&mut self, record: crate::jobs::LiveRecord) {
        self.record = Some(record);
    }
    pub fn running(&mut self) -> bool {
        let ended = lock(&self.state).ended;
        match ended {
            None => true,
            Some(ok) => {
                if !self.reported {
                    self.reported = true;
                    if let Some(record) = &self.record {
                        record.end(ok);
                    }
                }
                false
            }
        }
    }
    pub fn tail(&self) -> String {
        lock(&self.state).tail.trim().to_owned()
    }
}
impl Drop for NativeForward {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// A port as a service's `targetPort` names it.
#[derive(Debug, PartialEq)]
enum PortRef {
    Number(u16),
    Name(String),
}

/// `spec.selector` of a service as a label selector; `None` without one.
fn service_selector(service: &Value) -> Option<String> {
    let map = service["spec"]["selector"].as_object()?;
    let mut pairs: Vec<String> = map
        .iter()
        .filter_map(|(k, v)| Some(format!("{k}={}", v.as_str()?)))
        .collect();
    pairs.sort();
    (!pairs.is_empty()).then(|| pairs.join(","))
}

/// The container port behind service port `port`: its `targetPort` (a number or a name),
/// or the same number when none is set.
fn service_target(service: &Value, port: u16) -> Option<PortRef> {
    let entry = service["spec"]["ports"]
        .as_array()?
        .iter()
        .find(|p| p["port"].as_u64() == Some(port as u64))?;
    Some(match &entry["targetPort"] {
        Value::Number(n) => PortRef::Number(n.as_u64().and_then(|n| u16::try_from(n).ok())?),
        Value::String(s) => match s.parse::<u16>() {
            Ok(n) => PortRef::Number(n),
            Err(_) => PortRef::Name(s.clone()),
        },
        _ => PortRef::Number(port),
    })
}

/// A `LabelSelector` (matchLabels and matchExpressions) in the `labelSelector` query syntax.
fn label_selector(selector: &Value) -> Option<String> {
    let mut parts: Vec<String> = selector["matchLabels"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some(format!("{k}={}", v.as_str()?)))
        .collect();
    parts.sort();
    for e in selector["matchExpressions"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let key = e["key"].as_str()?;
        let values: Vec<&str> = e["values"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        parts.push(match e["operator"].as_str()? {
            "In" => format!("{key} in ({})", values.join(",")),
            "NotIn" => format!("{key} notin ({})", values.join(",")),
            "Exists" => key.to_owned(),
            "DoesNotExist" => format!("!{key}"),
            _ => return None,
        });
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

/// The pod kubectl would pick among a selector's pods: running and ready first, then
/// running, then the newest.
fn best_pod(mut pods: Vec<Value>) -> Option<Value> {
    let rank = |p: &Value| {
        let running = p["status"]["phase"] == "Running";
        let ready = p["status"]["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["type"] == "Ready" && c["status"] == "True");
        let deleting = p["metadata"]["deletionTimestamp"].is_string();
        (
            !deleting,
            running && ready,
            running,
            p["metadata"]["creationTimestamp"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    };
    pods.sort_by_key(|p| std::cmp::Reverse(rank(p)));
    pods.into_iter().next()
}

/// The port number to open on the pod. Numbers pass through (kubectl forwards to any port,
/// declared or not); names are looked up in the containers' ports.
fn container_port(pod: &Value, port: &PortRef) -> Option<u16> {
    match port {
        PortRef::Number(n) => Some(*n),
        PortRef::Name(name) => pod["spec"]["containers"]
            .as_array()?
            .iter()
            .flat_map(|c| c["ports"].as_array().into_iter().flatten())
            .find(|p| p["name"].as_str() == Some(name))
            .and_then(|p| p["containerPort"].as_u64())
            .and_then(|n| u16::try_from(n).ok()),
    }
}

#[cfg(test)]
mod tests;
