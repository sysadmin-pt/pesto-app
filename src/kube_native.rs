//! Resource-page and namespace lists over the Kubernetes API instead of `kubectl get`
//! (issue #3, first slice; see docs/design/native-kube-client.md).
//!
//! [`prepare`] runs on the UI thread and decides whether a [`KubeOp`] can be answered
//! natively; anything it cannot handle the way kubectl does falls back to kubectl with a
//! reason. [`Prepared::run`] runs on the job's thread and answers with the same JSON shape
//! `kubectl get -o json` prints, so the rest of the app cannot tell the paths apart.
//!
//! Credentials: exec plugins (`aws eks get-token`, …) are run by Pesto through
//! [`backend::run_plugin`], never by kube, so they keep the app's timeout, cancellation and
//! process-group stop, get the context's in-memory AWS session, and their environment never
//! reaches an error message. kube only ever sees the resulting token or client certificate.
use crate::backend::{self, AwsEnv, ALL_NAMESPACES};
use crate::kube_op::KubeOp;
use base64::Engine as _;
use kube::config::{ExecConfig, ExecInteractiveMode, KubeConfigOptions, Kubeconfig};
use kube::core::{params::ListParams, Request};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use zeroize::Zeroizing;

/// Matches `--request-timeout=15s` on the kubectl path.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// kubectl's default `--chunk-size`.
const PAGE_SIZE: u32 = 500;
/// A cached exec credential is renewed this long before it expires.
const RENEW_BEFORE_SECS: u64 = 60;

/// API location of every resource a page lists: (plural, API path prefix, kind, namespaced).
const RESOURCES: &[(&str, &str, &str, bool)] = &[
    ("pods", "/api/v1", "Pod", true),
    ("namespaces", "/api/v1", "Namespace", false),
    ("nodes", "/api/v1", "Node", false),
    ("events", "/api/v1", "Event", true),
    ("services", "/api/v1", "Service", true),
    ("configmaps", "/api/v1", "ConfigMap", true),
    ("secrets", "/api/v1", "Secret", true),
    ("resourcequotas", "/api/v1", "ResourceQuota", true),
    (
        "persistentvolumeclaims",
        "/api/v1",
        "PersistentVolumeClaim",
        true,
    ),
    ("persistentvolumes", "/api/v1", "PersistentVolume", false),
    ("serviceaccounts", "/api/v1", "ServiceAccount", true),
    ("deployments", "/apis/apps/v1", "Deployment", true),
    ("daemonsets", "/apis/apps/v1", "DaemonSet", true),
    ("statefulsets", "/apis/apps/v1", "StatefulSet", true),
    ("replicasets", "/apis/apps/v1", "ReplicaSet", true),
    ("jobs", "/apis/batch/v1", "Job", true),
    ("cronjobs", "/apis/batch/v1", "CronJob", true),
    ("ingresses", "/apis/networking.k8s.io/v1", "Ingress", true),
    (
        "networkpolicies",
        "/apis/networking.k8s.io/v1",
        "NetworkPolicy",
        true,
    ),
    (
        "storageclasses",
        "/apis/storage.k8s.io/v1",
        "StorageClass",
        false,
    ),
    ("roles", "/apis/rbac.authorization.k8s.io/v1", "Role", true),
    (
        "rolebindings",
        "/apis/rbac.authorization.k8s.io/v1",
        "RoleBinding",
        true,
    ),
    (
        "clusterroles",
        "/apis/rbac.authorization.k8s.io/v1",
        "ClusterRole",
        false,
    ),
    (
        "clusterrolebindings",
        "/apis/rbac.authorization.k8s.io/v1",
        "ClusterRoleBinding",
        false,
    ),
    (
        "customresourcedefinitions",
        "/apis/apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        false,
    ),
];

/// A list the API can answer, with everything read from the kubeconfig.
pub struct Prepared {
    kubeconfig: Kubeconfig,
    context: String,
    /// Exec plugin of the context's user, run by Pesto before the request.
    exec: Option<ExecConfig>,
    /// Identifies the plugin and its inputs, for the credential cache.
    cache_key: String,
    path: String,
    kind: &'static str,
    api_version: &'static str,
    /// [`REQUEST_TIMEOUT`]; shorter in tests.
    timeout: Duration,
}
impl Prepared {
    /// `GET <path>`, for the history tooltip.
    pub fn request_line(&self) -> String {
        format!("GET {}", self.path)
    }
}

/// Whether `op` can be answered through the API, and if not, why kubectl must answer it.
pub fn prepare(op: &KubeOp) -> Result<Prepared, String> {
    let KubeOp::List { target, resource } = op else {
        return Err("only lists are read through the API so far".into());
    };
    let &(_, prefix, kind, namespaced) =
        RESOURCES
            .iter()
            .find(|(plural, ..)| plural == resource)
            .ok_or_else(|| format!("{resource} is not in the API table"))?;
    if std::env::vars().any(|(k, v)| {
        ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"].contains(&k.to_uppercase().as_str())
            && !v.is_empty()
    }) {
        return Err("a proxy is set in the environment".into());
    }
    let kubeconfig = load(&target.config)?;
    let context = if target.context.is_empty() {
        kubeconfig
            .current_context
            .clone()
            .filter(|c| !c.is_empty())
            .ok_or("the kubeconfig has no current context")?
    } else {
        target.context.clone()
    };
    let named = kubeconfig
        .contexts
        .iter()
        .find(|c| c.name == context)
        .and_then(|c| c.context.as_ref())
        .ok_or_else(|| format!("context {context} is not in the kubeconfig"))?;
    let cluster = kubeconfig
        .clusters
        .iter()
        .find(|c| c.name == named.cluster)
        .and_then(|c| c.cluster.as_ref())
        .ok_or_else(|| format!("cluster {} is not in the kubeconfig", named.cluster))?;
    if cluster.proxy_url.is_some() {
        return Err("the cluster uses proxy-url".into());
    }
    let user = named.user.as_deref().and_then(|name| {
        kubeconfig
            .auth_infos
            .iter()
            .find(|a| a.name == name)
            .and_then(|a| a.auth_info.as_ref())
    });
    let exec = user.and_then(|u| u.exec.clone());
    if let Some(user) = user {
        if user.auth_provider.is_some() {
            return Err("the user uses an auth-provider plugin".into());
        }
        if user.impersonate.is_some() || user.impersonate_groups.is_some() {
            return Err("the user impersonates another user".into());
        }
    }
    if exec
        .as_ref()
        .is_some_and(|e| e.interactive_mode == Some(ExecInteractiveMode::Always))
    {
        return Err("the credential plugin needs a terminal".into());
    }
    let namespace = if target.namespace.is_empty() {
        named.namespace.clone().unwrap_or_else(|| "default".into())
    } else {
        target.namespace.clone()
    };
    let path = if !namespaced || namespace == ALL_NAMESPACES {
        format!("{prefix}/{resource}")
    } else if is_dns_label(&namespace) {
        format!("{prefix}/namespaces/{namespace}/{resource}")
    } else {
        return Err(format!("{namespace:?} is not a valid namespace name"));
    };
    let api_version = prefix
        .strip_prefix("/apis/")
        .or_else(|| prefix.strip_prefix("/api/"))
        .unwrap_or(prefix);
    Ok(Prepared {
        cache_key: format!("{}\u{0}{context}\u{0}{exec:?}", target.config),
        kubeconfig,
        context,
        exec,
        path,
        kind,
        api_version,
        timeout: REQUEST_TIMEOUT,
    })
}

/// The merged kubeconfig, read the way kubectl reads it. A list of files in the setting is
/// left to kubectl, which owns those rules for `--kubeconfig`.
fn load(setting: &str) -> Result<Kubeconfig, String> {
    if setting.contains(':') {
        return Err("the kubeconfig setting lists several files".into());
    }
    let explicit = !setting.trim().is_empty();
    let mut merged: Option<Kubeconfig> = None;
    for path in crate::kubeconfig::files(setting) {
        // kubectl skips missing files in KUBECONFIG, but not an explicit --kubeconfig.
        if !explicit && !path.exists() {
            continue;
        }
        let next = Kubeconfig::read_from(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        merged = Some(match merged {
            Some(first) => first.merge(next).map_err(|e| e.to_string())?,
            None => next,
        });
    }
    merged.ok_or_else(|| "no kubeconfig file was found".into())
}

/// A DNS-1123 label, the form of every namespace name; anything else never reaches a URL.
fn is_dns_label(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// Credentials an exec plugin returned, with a client built from them.
struct Credential {
    client: kube::Client,
    /// Unix seconds; `None` when the plugin gave no expiry (reused until the session changes).
    expires: Option<u64>,
    aws_generation: u64,
}
fn credentials() -> &'static Mutex<HashMap<String, Credential>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Credential>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}
fn runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    if let Some(rt) = RUNTIME.get() {
        return Ok(rt);
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("pesto-kube")
        .enable_all()
        .build()
        .map_err(|e| format!("Cannot start the Kubernetes client: {e}"))?;
    Ok(RUNTIME.get_or_init(|| rt))
}

impl Prepared {
    /// Answers the list like `kubectl get <resource> -o json` would, or fails with
    /// kubectl's wording. Runs on the job's thread and stops when `cancel` is set.
    pub fn run(self, cancel: &AtomicBool, aws: &AwsEnv) -> Result<String, String> {
        let (client, cached) = self.client(cancel, aws)?;
        match self.list(&client, cancel) {
            // A cached token the server no longer accepts: get a new one, once, like kubectl.
            Err(Failure::Unauthorized(_)) if cached => {
                lock(credentials()).remove(&self.cache_key);
                let (client, _) = self.client(cancel, aws)?;
                self.list(&client, cancel).map_err(Failure::into_message)
            }
            other => other.map_err(Failure::into_message),
        }
    }

    /// A client for the context, and whether it came from the credential cache.
    fn client(&self, cancel: &AtomicBool, aws: &AwsEnv) -> Result<(kube::Client, bool), String> {
        let generation = backend::aws_session_generation();
        if self.exec.is_some() {
            let cache = lock(credentials());
            if let Some(c) = cache.get(&self.cache_key) {
                let fresh = c
                    .expires
                    .is_none_or(|at| backend::now_secs() + RENEW_BEFORE_SECS < at);
                if fresh && c.aws_generation == generation {
                    return Ok((c.client.clone(), true));
                }
            }
        }
        let mut kubeconfig = self.kubeconfig.clone();
        let mut expires = None;
        if let Some(exec) = &self.exec {
            let user = kubeconfig
                .contexts
                .iter()
                .find(|c| c.name == self.context)
                .and_then(|c| c.context.as_ref()?.user.clone());
            let issued = run_exec(exec, cancel, aws)?;
            expires = issued.expires;
            if let Some(auth) = kubeconfig
                .auth_infos
                .iter_mut()
                .find(|a| Some(&a.name) == user.as_ref())
                .and_then(|a| a.auth_info.as_mut())
            {
                auth.exec = None;
                auth.token = issued.token.map(|t| t.as_str().to_owned().into());
                if let Some((cert, key)) = issued.certificate {
                    let b64 = base64::engine::general_purpose::STANDARD;
                    auth.client_certificate_data = Some(b64.encode(cert.as_bytes()));
                    auth.client_key_data = Some(b64.encode(key.as_bytes()).into());
                }
            }
        }
        let options = KubeConfigOptions {
            context: Some(self.context.clone()),
            ..Default::default()
        };
        let rt = runtime()?;
        let config = rt
            .block_on(kube::Config::from_custom_kubeconfig(kubeconfig, &options))
            .map_err(|e| format!("Unable to connect to the server: {e}"))?;
        // Building the client starts its connection pool, which needs the runtime.
        let client = {
            let _inside = rt.enter();
            kube::Client::try_from(config)
                .map_err(|e| format!("Unable to connect to the server: {e}"))?
        };
        if self.exec.is_some() {
            lock(credentials()).insert(
                self.cache_key.clone(),
                Credential {
                    client: client.clone(),
                    expires,
                    aws_generation: generation,
                },
            );
        }
        Ok((client, false))
    }

    /// Every page of the list, as one `kubectl get -o json` document.
    fn list(&self, client: &kube::Client, cancel: &AtomicBool) -> Result<String, Failure> {
        let rt = runtime().map_err(Failure::Other)?;
        let work = async {
            let mut items = Vec::new();
            let mut params = ListParams::default().limit(PAGE_SIZE);
            loop {
                let request = Request::new(&self.path)
                    .list(&params)
                    .map_err(|e| Failure::Other(e.to_string()))?;
                let text = client.request_text(request).await.map_err(Failure::from)?;
                let mut page: Value = serde_json::from_str(&text)
                    .map_err(|e| Failure::Other(format!("Invalid cluster response: {e}")))?;
                if let Some(list) = page["items"].as_array_mut() {
                    items.append(list);
                }
                match page.pointer("/metadata/continue").and_then(Value::as_str) {
                    Some(token) if !token.is_empty() => {
                        params = params.continue_token(token);
                    }
                    _ => break,
                }
            }
            Ok(items)
        };
        let items = rt.block_on(async {
            tokio::select! {
                result = tokio::time::timeout(self.timeout, work) => result.unwrap_or_else(|_| {
                    Err(Failure::Other(format!(
                        "Unable to connect to the server: no answer within {} seconds",
                        self.timeout.as_secs()
                    )))
                }),
                () = cancelled(cancel) => Err(Failure::Other("cancelled".into())),
            }
        })?;
        Ok(as_kubectl_list(items, self.kind, self.api_version))
    }
}

/// `kubectl get -o json` sets `kind` and `apiVersion` on every item; the API leaves them
/// out of list items, and `backend::status` and the rows read `kind`.
fn as_kubectl_list(mut items: Vec<Value>, kind: &str, api_version: &str) -> String {
    for item in &mut items {
        if let Some(object) = item.as_object_mut() {
            object.insert("kind".into(), kind.into());
            object.insert("apiVersion".into(), api_version.into());
        }
    }
    json!({"apiVersion": "v1", "kind": "List", "items": items, "metadata": {"resourceVersion": ""}})
        .to_string()
}

async fn cancelled(flag: &AtomicBool) {
    while !flag.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Failure {
    Unauthorized(String),
    Other(String),
}
impl Failure {
    fn into_message(self) -> String {
        match self {
            Self::Unauthorized(m) | Self::Other(m) => m,
        }
    }
}
impl From<kube::Error> for Failure {
    /// kubectl's wording: `Error from server (Reason): message`, or `Unable to connect to
    /// the server: …` when no answer came back.
    fn from(e: kube::Error) -> Self {
        match e {
            kube::Error::Api(status) => {
                let reason = if status.reason.is_empty() {
                    status.code.to_string()
                } else {
                    status.reason.clone()
                };
                let message = format!("Error from server ({reason}): {}", status.message);
                if status.code == 401 {
                    Self::Unauthorized(message)
                } else {
                    Self::Other(message)
                }
            }
            other => Self::Other(format!("Unable to connect to the server: {other}")),
        }
    }
}

/// What an exec plugin issued; secret values are wiped when dropped.
struct Issued {
    token: Option<Zeroizing<String>>,
    certificate: Option<(Zeroizing<String>, Zeroizing<String>)>,
    expires: Option<u64>,
}

/// Runs the user's exec plugin like kubectl: kubeconfig `env` on top of the AWS session,
/// `KUBERNETES_EXEC_INFO` describing a non-interactive call, stdin closed.
fn run_exec(exec: &ExecConfig, cancel: &AtomicBool, aws: &AwsEnv) -> Result<Issued, String> {
    let program = exec
        .command
        .as_deref()
        .filter(|c| !c.is_empty())
        .ok_or("Unable to connect to the server: the kubeconfig exec plugin has no command")?;
    let api_version = exec
        .api_version
        .clone()
        .unwrap_or_else(|| "client.authentication.k8s.io/v1".into());
    let mut spec = json!({"interactive": false});
    if exec.provide_cluster_info {
        if let Some(cluster) = &exec.cluster {
            spec["cluster"] = serde_json::to_value(cluster).unwrap_or(Value::Null);
        }
    }
    let info = json!({"apiVersion": api_version, "kind": "ExecCredential", "spec": spec});
    let mut env: Vec<(String, String)> = exec
        .env
        .iter()
        .flatten()
        .filter_map(|e| Some((e.get("name")?.clone(), e.get("value")?.clone())))
        .collect();
    env.push(("KUBERNETES_EXEC_INFO".into(), info.to_string()));
    let args = exec.args.clone().unwrap_or_default();
    let drop_env = exec.drop_env.clone().unwrap_or_default();
    let output = Zeroizing::new(
        backend::run_plugin(program, &args, &env, &drop_env, cancel, aws).map_err(|e| {
            if e == "cancelled" {
                e
            } else {
                format!(
                    "Unable to connect to the server: getting credentials: {program}: {}",
                    e.trim()
                )
            }
        })?,
    );
    parse_credential(&output).map_err(|e| {
        format!("Unable to connect to the server: getting credentials: {program}: {e}")
    })
}

fn parse_credential(output: &str) -> Result<Issued, String> {
    let value: Value =
        serde_json::from_str(output).map_err(|_| "the plugin did not print an ExecCredential")?;
    let status = &value["status"];
    let text = |key: &str| {
        status[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| Zeroizing::new(s.to_owned()))
    };
    let token = text("token");
    let certificate = text("clientCertificateData").zip(text("clientKeyData"));
    if token.is_none() && certificate.is_none() {
        return Err("the ExecCredential has no token or client certificate".into());
    }
    Ok(Issued {
        token,
        certificate,
        expires: status["expirationTimestamp"]
            .as_str()
            .and_then(backend::parse_utc),
    })
}

#[cfg(test)]
mod tests;
