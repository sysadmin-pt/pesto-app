//! Cluster changes through the Kubernetes API (issue #12): server-side apply, its server
//! dry-run, a diff built from that dry-run, and delete. Each answers what the
//! [`KubeWrite::kubectl_args`] line would: `kubectl apply --server-side`, `kubectl diff
//! --server-side` and `kubectl delete --wait=false`.
//!
//! Manifests are sent to the API server as the YAML the user wrote, one document per
//! request, so the server parses them exactly as it parses what kubectl sends. Pesto only
//! reads `apiVersion`, `kind` and `metadata` to pick the URL. Anything it cannot place the
//! way kubectl would (kinds outside the built-in table, `List` documents, aliases,
//! directives) is left to kubectl with the same `--server-side` command.
//!
//! Changes are never retried by the client and conflicts are never forced.
use super::{lock, resolve, yaml, Failure, Prepared, RESOURCES};
use crate::backend::{AwsEnv, ALL_NAMESPACES};
use crate::jobs::JobOutput;
use crate::kube_op::{KubeWrite, SERVER_SIDE_MANAGER};
use kube::core::params::{DeleteParams, Patch, PatchParams, ValidationDirective};
use kube::core::Request;
use serde_json::Value;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use yaml_rust2::{Yaml, YamlLoader};

/// The job limit kubectl gets for `apply` and `diff` (`backend::timeout_for`).
const APPLY_TIMEOUT: Duration = Duration::from_secs(300);
/// The job limit kubectl gets for `delete`.
const DELETE_TIMEOUT: Duration = Duration::from_secs(90);
/// Larger manifests stay on kubectl (the API server's own request limit is 3 MiB).
const MAX_MANIFEST: usize = 2 * 1024 * 1024;

/// One manifest document and where it goes.
#[derive(Debug)]
struct Doc {
    /// The document's own YAML, sent as is.
    body: String,
    /// Collection path, e.g. `/apis/apps/v1/namespaces/web/deployments`.
    path: String,
    name: String,
    /// kubectl's name for it in output, e.g. `deployment.apps/web`.
    label: String,
    secret: bool,
}

enum Action {
    Apply {
        docs: Vec<Doc>,
        dry_run: bool,
    },
    Diff {
        docs: Vec<Doc>,
    },
    Delete {
        path: String,
        name: String,
        label: String,
    },
}

/// A change the API can make, with everything read from the kubeconfig. Built on the UI
/// thread when the confirmation opens, so what the dialog shows is what runs.
pub struct Write {
    conn: Prepared,
    action: Action,
    timeout: Duration,
}

/// Whether `op` can be sent through the API, and if not, why kubectl must send it.
pub fn prepare_write(op: &KubeWrite) -> Result<Write, String> {
    let target = op.target();
    if target.namespace == ALL_NAMESPACES {
        return Err("a change needs a namespace".into());
    }
    let resolved = resolve(target)?;
    let default_namespace = resolved.namespace.clone();
    let (action, timeout) = match op {
        KubeWrite::Apply {
            manifest, dry_run, ..
        } => (
            Action::Apply {
                docs: documents(manifest, &target.namespace, &default_namespace)?,
                dry_run: *dry_run,
            },
            APPLY_TIMEOUT,
        ),
        KubeWrite::Diff { manifest, .. } => (
            Action::Diff {
                docs: documents(manifest, &target.namespace, &default_namespace)?,
            },
            APPLY_TIMEOUT,
        ),
        KubeWrite::Delete { resource, name, .. } => {
            let &(plural, prefix, kind, namespaced) = RESOURCES
                .iter()
                .find(|(plural, ..)| plural == resource)
                .ok_or_else(|| format!("{resource} is not in the API table"))?;
            check_name(name)?;
            let path = collection(prefix, plural, namespaced, &default_namespace)?;
            let label = format!(
                "{}{}",
                kind.to_lowercase(),
                group_suffix(api_version(prefix))
            );
            (
                Action::Delete {
                    path,
                    name: name.clone(),
                    label,
                },
                DELETE_TIMEOUT,
            )
        }
    };
    let conn = Prepared {
        cache_key: format!(
            "{}\u{0}{}\u{0}{:?}\u{0}false",
            target.config, resolved.context, resolved.exec
        ),
        kubeconfig: resolved.kubeconfig,
        context: resolved.context,
        exec: resolved.exec,
        path: String::new(),
        params: Default::default(),
        name: None,
        kind: "",
        api_version: "",
        timeout,
        retry: false,
    };
    Ok(Write {
        conn,
        action,
        timeout,
    })
}

impl Write {
    /// The HTTP requests this change makes, one per line, for the confirmation and history.
    pub fn request_lines(&self) -> String {
        let line = |r: Result<RequestOf, String>| match r {
            Ok(r) => format!("{} {}", r.method(), r.uri()),
            Err(e) => e,
        };
        match &self.action {
            Action::Apply { docs, dry_run } => docs
                .iter()
                .map(|d| line(apply_request(d, *dry_run)))
                .collect::<Vec<_>>()
                .join("\n"),
            Action::Diff { docs } => docs
                .iter()
                .flat_map(|d| {
                    [
                        format!("GET {}/{}", d.path, d.name),
                        line(apply_request(d, true)),
                    ]
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Action::Delete { path, name, .. } => line(delete_request(path, name)),
        }
    }

    /// Makes the change and answers with kubectl's output, or fails with kubectl's wording.
    /// Runs on the job's thread and stops waiting when `cancel` is set.
    pub fn run(self, cancel: &AtomicBool, aws: &AwsEnv) -> Result<JobOutput, String> {
        let (client, cached) = self.conn.client(cancel, aws)?;
        match self.send(&client, cancel) {
            // A 401 means the server changed nothing, so asking for a new token and sending
            // again is safe. Only the first request can be refused this way: a later one
            // fails as part of the result.
            Err(Failure::Unauthorized(_)) if cached => {
                lock(super::credentials()).remove(&self.conn.cache_key);
                let (client, _) = self.conn.client(cancel, aws)?;
                self.send(&client, cancel).map_err(Failure::into_message)
            }
            other => other.map_err(Failure::into_message),
        }
        .map(JobOutput::Text)
    }

    fn send(&self, client: &kube::Client, cancel: &AtomicBool) -> Result<String, Failure> {
        let rt = super::runtime().map_err(Failure::Other)?;
        let work = async {
            match &self.action {
                Action::Apply { docs, dry_run } => apply_all(client, docs, *dry_run).await,
                Action::Diff { docs } => diff_all(client, docs).await,
                Action::Delete { path, name, label } => {
                    let request = delete_request(path, name).map_err(Failure::Other)?;
                    client.request_text(request).await.map_err(Failure::from)?;
                    Ok(format!("{label} \"{name}\" deleted"))
                }
            }
        };
        let changes = !matches!(
            self.action,
            Action::Diff { .. } | Action::Apply { dry_run: true, .. }
        );
        rt.block_on(async {
            tokio::select! {
                result = tokio::time::timeout(self.timeout, work) => result.unwrap_or_else(|_| {
                    let mut message = format!(
                        "Unable to connect to the server: no answer within {} seconds",
                        self.timeout.as_secs()
                    );
                    if changes {
                        message.push_str(". The change may still have been made; refresh to check");
                    }
                    Err(Failure::Other(message))
                }),
                () = super::cancelled(cancel) => Err(Failure::Other("cancelled".into())),
            }
        })
    }
}

type RequestOf = http::Request<Vec<u8>>;

/// Server-side apply of one document: the document's own YAML as the apply patch.
fn apply_request(doc: &Doc, dry_run: bool) -> Result<RequestOf, String> {
    let mut params =
        PatchParams::apply(SERVER_SIDE_MANAGER).validation(ValidationDirective::Strict);
    if dry_run {
        params = params.dry_run();
    }
    let mut request = Request::new(&doc.path)
        .patch(&doc.name, &params, &Patch::Apply(()))
        .map_err(|e| e.to_string())?;
    *request.body_mut() = doc.body.clone().into_bytes();
    Ok(request)
}

/// kubectl's default cascade is `background`, and `--wait=false` asks nothing more.
fn delete_request(path: &str, name: &str) -> Result<RequestOf, String> {
    Request::new(path)
        .delete(name, &DeleteParams::background())
        .map_err(|e| e.to_string())
}

/// Applies every document in order and, like kubectl, goes on after one fails.
async fn apply_all(client: &kube::Client, docs: &[Doc], dry_run: bool) -> Result<String, Failure> {
    let suffix = if dry_run { " (server dry run)" } else { "" };
    let mut done = Vec::new();
    let mut errors = Vec::new();
    for doc in docs {
        let request = apply_request(doc, dry_run).map_err(Failure::Other)?;
        match client.request_text(request).await {
            Ok(_) => done.push(format!("{} serverside-applied{suffix}", doc.label)),
            Err(e) => match Failure::from(e) {
                Failure::Unauthorized(m) if done.is_empty() && errors.is_empty() => {
                    return Err(Failure::Unauthorized(m))
                }
                failure => errors.push(with_conflict_hint(failure.into_message())),
            },
        }
    }
    let mut out = done.join("\n");
    if errors.is_empty() {
        return Ok(out);
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&errors.join("\n"));
    Err(Failure::Other(out))
}

fn with_conflict_hint(message: String) -> String {
    if message.contains("Apply failed with") && message.contains("conflict") {
        format!(
            "{message}\nAnother field manager owns these fields. Pesto never forces a conflict: \
             change the manifest, or take the fields over with \
             `kubectl apply --server-side --force-conflicts` in a terminal."
        )
    } else {
        message
    }
}

/// `kubectl diff --server-side`: for each document, the live object against the server's
/// dry-run of the apply, as a unified diff with Secret values masked.
async fn diff_all(client: &kube::Client, docs: &[Doc]) -> Result<String, Failure> {
    let mut out = String::new();
    for doc in docs {
        let get = Request::new(&doc.path)
            .get(&doc.name, &Default::default())
            .map_err(|e| Failure::Other(e.to_string()))?;
        let live = match client.request_text(get).await {
            Ok(text) => Some(parse(&text)?),
            Err(kube::Error::Api(status)) if status.code == 404 => None,
            Err(e) => return Err(Failure::from(e)),
        };
        let request = apply_request(doc, true).map_err(Failure::Other)?;
        let text = client
            .request_text(request)
            .await
            .map_err(|e| match Failure::from(e) {
                Failure::Other(m) => Failure::Other(with_conflict_hint(m)),
                unauthorized => unauthorized,
            })?;
        let mut merged = parse(&text)?;
        let mut live = live;
        if doc.secret {
            mask_secret(live.as_mut(), &mut merged);
        }
        let before = match &live {
            Some(v) => yaml::render(&v.to_string()).map_err(Failure::Other)?,
            None => String::new(),
        };
        let after = yaml::render(&merged.to_string()).map_err(Failure::Other)?;
        let file = file_name(&merged, doc);
        out.push_str(&unified(
            &before,
            &after,
            &format!("LIVE/{file}"),
            &format!("MERGED/{file}"),
        ));
    }
    Ok(out)
}

fn parse(text: &str) -> Result<Value, Failure> {
    serde_json::from_str(text).map_err(|_| {
        Failure::Other("Invalid cluster response: expected a Kubernetes object".into())
    })
}

/// kubectl's diff file name: `<group>.<version>.<Kind>.<namespace>.<name>`.
fn file_name(object: &Value, doc: &Doc) -> String {
    let api = object["apiVersion"]
        .as_str()
        .unwrap_or("v1")
        .replace('/', ".");
    let kind = object["kind"].as_str().unwrap_or("");
    let mut name = format!("{api}.{kind}");
    if let Some(ns) = object["metadata"]["namespace"].as_str() {
        name.push('.');
        name.push_str(ns);
    }
    name.push('.');
    name.push_str(&doc.name);
    name
}

/// kubectl diff never prints Secret values: each is `***`, marked `(before)` and `(after)`
/// when it changes.
fn mask_secret(mut live: Option<&mut Value>, merged: &mut Value) {
    for field in ["data", "stringData"] {
        let before = live
            .as_deref()
            .and_then(|l| l[field].as_object().cloned())
            .unwrap_or_default();
        let after = merged[field].as_object().cloned().unwrap_or_default();
        mask_field(merged, field, &before, "after");
        if let Some(live) = live.as_deref_mut() {
            mask_field(live, field, &after, "before");
        }
    }
}

fn mask_field(object: &mut Value, field: &str, other: &serde_json::Map<String, Value>, tag: &str) {
    let Some(map) = object.get_mut(field).and_then(Value::as_object_mut) else {
        return;
    };
    for (key, value) in map.iter_mut() {
        let changed = other.get(key).is_some_and(|o| o != value);
        *value = Value::String(if changed {
            format!("*** ({tag})")
        } else {
            "***".into()
        });
    }
}

/// Splits a manifest into documents and places each one, or says why kubectl must.
/// `flag_namespace` is the `-n` of the command (empty when it has none); `default` is the
/// namespace kubectl would use for a document that names none.
fn documents(manifest: &str, flag_namespace: &str, default: &str) -> Result<Vec<Doc>, String> {
    if manifest.len() > MAX_MANIFEST {
        return Err("the manifest is larger than 2 MiB".into());
    }
    if crate::manifest::has_alias(manifest)? {
        return Err("the manifest uses YAML aliases".into());
    }
    let mut docs = Vec::new();
    for body in split(manifest)? {
        let parsed = YamlLoader::load_from_str(body).map_err(|e| e.to_string())?;
        let root = match parsed.as_slice() {
            [] | [Yaml::Null] => continue,
            [root @ Yaml::Hash(_)] => root,
            _ => return Err("a manifest document is not an object".into()),
        };
        let text = |y: &Yaml| y.as_str().map(str::to_owned);
        let api = text(&root["apiVersion"]).ok_or("a document has no apiVersion")?;
        let kind = text(&root["kind"]).ok_or("a document has no kind")?;
        if kind.ends_with("List") {
            return Err(format!("kubectl expands {kind} documents"));
        }
        let name = text(&root["metadata"]["name"]).ok_or("a document has no metadata.name")?;
        check_name(&name)?;
        let &(plural, prefix, _, namespaced) = RESOURCES
            .iter()
            .find(|(_, prefix, k, _)| *k == kind && api_version(prefix) == api)
            .ok_or_else(|| format!("{api} {kind} is not in the API table"))?;
        let own = match &root["metadata"]["namespace"] {
            Yaml::BadValue | Yaml::Null => None,
            other => Some(text(other).ok_or("metadata.namespace is not text")?),
        };
        if let (Some(own), false) = (&own, flag_namespace.is_empty()) {
            if namespaced && own != flag_namespace {
                // kubectl refuses this with its own message; let it say so.
                return Err(format!(
                    "{kind}/{name} names namespace {own}, not {flag_namespace}"
                ));
            }
        }
        let namespace = own.unwrap_or_else(|| default.to_owned());
        docs.push(Doc {
            body: body.to_owned(),
            path: collection(prefix, plural, namespaced, &namespace)?,
            label: format!("{}{}/{name}", kind.to_lowercase(), group_suffix(&api)),
            secret: kind == "Secret" && api == "v1",
            name,
        });
    }
    if docs.is_empty() {
        return Err("the manifest contains no resources".into());
    }
    Ok(docs)
}

/// The documents of a YAML stream. `---` and `...` at the start of a line always separate
/// documents (YAML forbids them inside scalars), so a line split is exact. Content on the
/// marker line itself and directives are rare enough to leave to kubectl.
fn split(text: &str) -> Result<Vec<&str>, String> {
    let mut docs = Vec::new();
    let mut start = 0;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        if bare.starts_with('%') {
            return Err("the manifest uses YAML directives".into());
        }
        let marker = ["---", "..."].iter().find_map(|m| bare.strip_prefix(m));
        if let Some(rest) = marker {
            let rest = rest.trim_start();
            if !(rest.is_empty() || rest.starts_with('#')) {
                if bare.len() > 3 && !bare[3..].starts_with([' ', '\t']) {
                    // `----` or `---x` is ordinary text, not a marker.
                    offset += line.len();
                    continue;
                }
                return Err("a document starts on its --- line".into());
            }
            docs.push(&text[start..offset]);
            start = offset + line.len();
        }
        offset += line.len();
    }
    docs.push(&text[start..]);
    Ok(docs
        .into_iter()
        .filter(|d| {
            d.lines()
                .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        })
        .collect())
}

/// Names the read path also accepts: kept literal in URLs and the history.
fn check_name(name: &str) -> Result<(), String> {
    if matches!(name, "" | "." | "..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
    {
        return Err("unsupported resource name".into());
    }
    Ok(())
}

fn collection(
    prefix: &str,
    plural: &str,
    namespaced: bool,
    namespace: &str,
) -> Result<String, String> {
    if !namespaced {
        Ok(format!("{prefix}/{plural}"))
    } else if namespace != ALL_NAMESPACES && super::is_dns_label(namespace) {
        Ok(format!("{prefix}/namespaces/{namespace}/{plural}"))
    } else {
        Err(format!("{namespace:?} is not a valid namespace name"))
    }
}

fn api_version(prefix: &str) -> &str {
    prefix
        .strip_prefix("/apis/")
        .or_else(|| prefix.strip_prefix("/api/"))
        .unwrap_or(prefix)
}

/// `.apps` for `apps/v1`, nothing for the core group.
fn group_suffix(api_version: &str) -> String {
    api_version
        .rsplit_once('/')
        .map(|(group, _)| format!(".{group}"))
        .unwrap_or_default()
}

/// Lines of context around each change, as `diff -u` prints.
const CONTEXT: usize = 3;
/// Above this many cells the middle of a diff is shown as one replacement.
const MAX_CELLS: usize = 4_000_000;

/// A unified diff in the form `kubectl diff` prints (through `diff -u -N`); empty when the
/// texts are equal.
fn unified(before: &str, after: &str, old: &str, new: &str) -> String {
    if before == after {
        return String::new();
    }
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    let ops = edit_script(&a, &b);
    let mut out = format!("diff -u -N {old} {new}\n--- {old}\n+++ {new}\n");
    // Group changes whose context overlaps into hunks.
    let changed: Vec<usize> = (0..ops.len()).filter(|&i| ops[i] != Op::Same).collect();
    let mut i = 0;
    while i < changed.len() {
        let first = changed[i];
        let mut last = first;
        while i + 1 < changed.len() && changed[i + 1] - last <= 2 * CONTEXT + 1 {
            i += 1;
            last = changed[i];
        }
        i += 1;
        let from = first.saturating_sub(CONTEXT);
        let to = (last + CONTEXT + 1).min(ops.len());
        // Line numbers where the hunk starts on each side.
        let (mut ai, mut bi) = (0, 0);
        for op in &ops[..from] {
            match op {
                Op::Same => (ai, bi) = (ai + 1, bi + 1),
                Op::Del => ai += 1,
                Op::Add => bi += 1,
            }
        }
        let mut body = String::new();
        let (mut an, mut bn) = (0, 0);
        for op in &ops[from..to] {
            match op {
                Op::Same => {
                    body.push_str(&format!(" {}\n", a[ai + an]));
                    an += 1;
                    bn += 1;
                }
                Op::Del => {
                    body.push_str(&format!("-{}\n", a[ai + an]));
                    an += 1;
                }
                Op::Add => {
                    body.push_str(&format!("+{}\n", b[bi + bn]));
                    bn += 1;
                }
            }
        }
        let range = |start: usize, n: usize| match n {
            0 => format!("{start},0"),
            1 => format!("{}", start + 1),
            _ => format!("{},{n}", start + 1),
        };
        out.push_str(&format!("@@ -{} +{} @@\n", range(ai, an), range(bi, bn)));
        out.push_str(&body);
    }
    out
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Op {
    Same,
    Del,
    Add,
}

/// Shortest edit script by longest common subsequence, after trimming the common start and
/// end. A very large middle becomes one replacement, which is still a correct diff.
fn edit_script(a: &[&str], b: &[&str]) -> Vec<Op> {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (ma, mb) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let mut ops = vec![Op::Same; head];
    if (ma.len() + 1) * (mb.len() + 1) > MAX_CELLS {
        ops.extend(std::iter::repeat_n(Op::Del, ma.len()));
        ops.extend(std::iter::repeat_n(Op::Add, mb.len()));
    } else {
        // lcs[i][j]: common length of ma[i..] and mb[j..].
        let w = mb.len() + 1;
        let mut lcs = vec![0u32; (ma.len() + 1) * w];
        for i in (0..ma.len()).rev() {
            for j in (0..mb.len()).rev() {
                lcs[i * w + j] = if ma[i] == mb[j] {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < ma.len() || j < mb.len() {
            if i < ma.len() && j < mb.len() && ma[i] == mb[j] {
                ops.push(Op::Same);
                i += 1;
                j += 1;
            } else if i < ma.len() && (j == mb.len() || lcs[(i + 1) * w + j] >= lcs[i * w + j + 1])
            {
                // Removals first, as diff prints them.
                ops.push(Op::Del);
                i += 1;
            } else {
                ops.push(Op::Add);
                j += 1;
            }
        }
    }
    ops.extend(std::iter::repeat_n(Op::Same, tail));
    ops
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;
