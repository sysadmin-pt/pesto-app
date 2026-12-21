//! Live resource pages (issue #14): list once, then watch from the list's `resourceVersion`
//! instead of listing again every 10 s.
//!
//! One [`Watch`] follows the current page on its own thread. It keeps the objects it has seen,
//! applies every `ADDED`/`MODIFIED`/`DELETED` event, moves its `resourceVersion` forward on
//! bookmarks, and sends the whole list to the UI at most every [`FLUSH`]. When the server
//! closes the watch (it does every few minutes) it resumes from the last version; when that
//! version is too old (410 Gone) it lists again. Errors back off from 1 s up to 30 s. A server
//! that allows the list but refuses the watch ends it with [`Update::Refused`], and the page goes
//! back to polling. Dropping the [`Watch`] stops it, so a page, namespace or cluster change
//! closes the connection like every other view job.
use super::{credentials, lock, pages_at, runtime, Failure, ListParams, Prepared, Request, Value};
use crate::backend::{strip_secret_payloads, AwsEnv};
use futures_core::Stream;
use kube::core::{params::WatchParams, WatchEvent};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Changes are sent to the UI at most this often, so a busy namespace does not rebuild the
/// table on every event.
const FLUSH: Duration = Duration::from_millis(500);
/// Back-off after errors: doubles from the first value up to the second.
const BACKOFF: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));
/// What the API server is asked for; it may close the watch earlier.
const WATCH_SECONDS: u32 = 290;

/// What a [`Watch`] tells the UI.
#[derive(Debug)]
pub enum Update {
    /// Every object on the page, in `kubectl get -o json` item form, after the first list and
    /// after each batch of changes.
    Rows(Vec<Value>),
    /// The watch failed and will try again by itself (kubectl wording).
    Retrying(String),
    /// The server allows the list but not the watch: poll instead.
    Refused(String),
    /// The list itself failed in a way retrying will not fix (kubectl wording). The watch has
    /// stopped; the next refresh starts a new one.
    Failed(String),
}

/// A running page watch. Dropping it stops the thread and closes the connection.
pub struct Watch {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Update>,
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
impl Watch {
    /// Updates since the last call, oldest first; only the newest `Rows` is kept.
    pub fn updates(&self) -> Vec<Update> {
        let mut out: Vec<Update> = Vec::new();
        for update in self.rx.try_iter() {
            if matches!(update, Update::Rows(_)) {
                out.retain(|u| !matches!(u, Update::Rows(_)));
            }
            out.push(update);
        }
        out
    }
}

impl Prepared {
    /// Whether this read is a list a page can watch (not an object, not metrics).
    pub fn watchable(&self) -> bool {
        self.name.is_none() && !self.path.starts_with(super::METRICS)
    }
    /// The requests a watch makes, for the history tooltip.
    pub fn watch_request_line(&self) -> String {
        let mut uri = self.path.clone();
        if let Ok(request) = Request::new(&self.path).watch(&self.watch_params(), "<list>") {
            uri = request.uri().to_string();
        }
        format!("{}\nGET {uri}", self.request_line())
    }
    fn watch_params(&self) -> WatchParams {
        let mut params = WatchParams::default().timeout(WATCH_SECONDS);
        if let Some(labels) = &self.params.label_selector {
            params = params.labels(labels);
        }
        if let Some(fields) = &self.params.field_selector {
            params = params.fields(fields);
        }
        params
    }

    /// Starts following the list on its own thread. `wake` is called after each update so the
    /// UI repaints.
    pub fn watch(self, aws: AwsEnv, wake: impl Fn() + Send + 'static) -> Watch {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let flag = cancel.clone();
        std::thread::spawn(move || {
            let send = |update: Update| {
                if tx.send(update).is_ok() {
                    wake();
                }
            };
            self.follow(&flag, &aws, &send);
        });
        Watch { cancel, rx }
    }

    /// The watch loop: list when there is no usable version, watch until the server or an error
    /// ends it, then go round again until cancelled.
    fn follow(&self, cancel: &AtomicBool, aws: &AwsEnv, send: &dyn Fn(Update)) {
        let Ok(rt) = runtime() else {
            return send(Update::Failed("Cannot start the Kubernetes client".into()));
        };
        let mut cache = Cache::new(self.kind, self.api_version);
        let mut listed = false;
        let mut delay = BACKOFF.0;
        // Set while an error is unresolved, so it is reported once rather than on every retry.
        let mut failing = false;
        let mut renewed = false;
        while !cancel.load(Ordering::Relaxed) {
            let end = match self.client(cancel, aws) {
                Err(e) if e == "cancelled" => return,
                Err(e) => End::Retry(Failure::Other(e)),
                Ok((client, cached)) => {
                    let end = if listed {
                        self.session(rt, &client, &mut cache, cancel, send)
                    } else {
                        self.relist(rt, &client, &mut cache, cancel, send)
                    };
                    if let End::Retry(Failure::Unauthorized(_)) = &end {
                        if cached && !renewed {
                            // A cached token the server no longer takes: renew it once, now.
                            lock(credentials()).remove(&self.cache_key);
                            renewed = true;
                            continue;
                        }
                    }
                    end
                }
            };
            match end {
                End::Cancelled => return,
                End::Listed => {
                    listed = true;
                    failing = false;
                    renewed = false;
                    delay = BACKOFF.0;
                }
                End::Closed { healthy: true } => {
                    failing = false;
                    renewed = false;
                    delay = BACKOFF.0;
                }
                End::Closed { healthy: false } => {
                    // Closed at once with nothing sent: do not spin on such a server.
                    if !pause(delay, cancel) {
                        return;
                    }
                    delay = (delay * 2).min(BACKOFF.1);
                }
                End::Gone => listed = false,
                End::Refused(message) => return send(Update::Refused(message)),
                End::Fatal(message) => return send(Update::Failed(message)),
                End::Retry(failure) => {
                    if !failing {
                        send(Update::Retrying(failure.into_message()));
                        failing = true;
                    }
                    if !pause(delay, cancel) {
                        return;
                    }
                    delay = (delay * 2).min(BACKOFF.1);
                }
            }
        }
    }

    /// Lists every page and replaces the cache.
    fn relist(
        &self,
        rt: &tokio::runtime::Runtime,
        client: &kube::Client,
        cache: &mut Cache,
        cancel: &AtomicBool,
        send: &dyn Fn(Update),
    ) -> End {
        let params: &ListParams = &self.params;
        let work = pages_at(client, &self.path, params);
        let result = rt.block_on(async {
            tokio::select! {
                r = tokio::time::timeout(self.timeout, work) => Some(r),
                () = super::cancelled(cancel) => None,
            }
        });
        match result {
            None => End::Cancelled,
            Some(Err(_)) => End::Retry(Failure::Other(format!(
                "Unable to connect to the server: no answer within {} seconds",
                self.timeout.as_secs()
            ))),
            Some(Ok(Err(failure))) => match failure {
                // RBAC or a missing API will not fix itself; show it like a failed list.
                Failure::Other(m) if m.contains("(Forbidden)") || m.contains("(NotFound)") => {
                    End::Fatal(m)
                }
                other => End::Retry(other),
            },
            Some(Ok(Ok((items, version)))) => {
                cache.reset(items, version);
                send(Update::Rows(cache.rows()));
                End::Listed
            }
        }
    }

    /// One watch request, from the cache's version until the server closes it or it fails.
    fn session(
        &self,
        rt: &tokio::runtime::Runtime,
        client: &kube::Client,
        cache: &mut Cache,
        cancel: &AtomicBool,
        send: &dyn Fn(Update),
    ) -> End {
        let started = Instant::now();
        let work = async {
            let request = match Request::new(&self.path).watch(&self.watch_params(), &cache.version)
            {
                Ok(r) => r,
                Err(e) => return End::Fatal(e.to_string()),
            };
            let events = match client.request_events::<Value>(request).await {
                Ok(events) => events,
                Err(e) => return classify(e, true),
            };
            let mut events = std::pin::pin!(events);
            let mut pending: Option<tokio::time::Instant> = None;
            let mut seen = false;
            loop {
                let next = std::future::poll_fn(|cx| events.as_mut().poll_next(cx));
                let flush_at = pending.unwrap_or_else(tokio::time::Instant::now);
                tokio::select! {
                    item = next => {
                        let end = match item {
                            None => Some(End::Closed { healthy: seen }),
                            Some(Err(e)) => Some(classify(e, false)),
                            Some(Ok(event)) => {
                                seen = true;
                                match cache.apply(event) {
                                    Ok(true) => {
                                        pending.get_or_insert_with(|| {
                                            tokio::time::Instant::now() + FLUSH
                                        });
                                        None
                                    }
                                    Ok(false) => None,
                                    Err(end) => Some(end),
                                }
                            }
                        };
                        if let Some(end) = end {
                            // Changes seen before the end still reach the page.
                            if pending.is_some() && !matches!(end, End::Gone) {
                                send(Update::Rows(cache.rows()));
                            }
                            return end;
                        }
                    }
                    () = tokio::time::sleep_until(flush_at), if pending.is_some() => {
                        pending = None;
                        send(Update::Rows(cache.rows()));
                    }
                }
            }
        };
        let end = rt.block_on(async {
            tokio::select! {
                end = work => end,
                () = super::cancelled(cancel) => End::Cancelled,
            }
        });
        // A long watch that the server ended is healthy even if nothing changed.
        match end {
            End::Closed { healthy: false } if started.elapsed() > Duration::from_secs(5) => {
                End::Closed { healthy: true }
            }
            other => other,
        }
    }
}

/// How one list or watch step ended.
#[derive(Debug)]
enum End {
    Cancelled,
    Listed,
    /// The server closed the watch; `healthy` when it ran for a while or delivered events.
    Closed {
        healthy: bool,
    },
    /// 410 Gone: the version is too old to resume from.
    Gone,
    /// The server refuses watches here (403 or 405 on the watch request).
    Refused(String),
    Fatal(String),
    Retry(Failure),
}
impl std::fmt::Debug for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized(m) => write!(f, "Unauthorized({m})"),
            Self::Other(m) => write!(f, "Other({m})"),
        }
    }
}

/// `opening` is true for the watch request itself, where 403 and 405 mean "no watch here".
fn classify(e: kube::Error, opening: bool) -> End {
    if let kube::Error::Api(status) = &e {
        match status.code {
            410 => return End::Gone,
            403 | 405 if opening => return End::Refused(Failure::from(e).into_message()),
            _ => {}
        }
    }
    End::Retry(Failure::from(e))
}

/// Sleeps `delay` unless cancelled first; false when cancelled.
fn pause(delay: Duration, cancel: &AtomicBool) -> bool {
    let until = Instant::now() + delay;
    while Instant::now() < until {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    !cancel.load(Ordering::Relaxed)
}

/// The objects a watch has seen, keyed like the API orders a list (namespace, then name).
struct Cache {
    items: BTreeMap<(String, String), Value>,
    /// Where the next watch resumes.
    version: String,
    kind: &'static str,
    api_version: &'static str,
}
impl Cache {
    fn new(kind: &'static str, api_version: &'static str) -> Self {
        Self {
            items: BTreeMap::new(),
            version: String::new(),
            kind,
            api_version,
        }
    }
    fn reset(&mut self, items: Vec<Value>, version: String) {
        self.items.clear();
        for item in items {
            self.insert(item);
        }
        self.version = version;
    }
    fn key(item: &Value) -> (String, String) {
        let text = |p: &str| {
            item.pointer(p)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        (text("/metadata/namespace"), text("/metadata/name"))
    }
    /// Stores an object the way `kubectl get -o json` prints it. Secret payloads are never
    /// kept: the page strips them anyway, and a watch lives much longer than one list.
    fn insert(&mut self, mut item: Value) {
        if let Some(object) = item.as_object_mut() {
            object.insert("kind".into(), self.kind.into());
            object.insert("apiVersion".into(), self.api_version.into());
        }
        if self.kind == "Secret" {
            strip_secret_payloads(&mut item);
        }
        self.items.insert(Self::key(&item), item);
    }
    fn note_version(&mut self, item: &Value) {
        if let Some(v) = item
            .pointer("/metadata/resourceVersion")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            self.version = v.to_owned();
        }
    }
    /// Applies one event; `Ok(true)` when the rows changed.
    fn apply(&mut self, event: WatchEvent<Value>) -> Result<bool, End> {
        match event {
            WatchEvent::Added(item) | WatchEvent::Modified(item) => {
                self.note_version(&item);
                self.insert(item);
                Ok(true)
            }
            WatchEvent::Deleted(item) => {
                self.note_version(&item);
                Ok(self.items.remove(&Self::key(&item)).is_some())
            }
            WatchEvent::Bookmark(bookmark) => {
                if !bookmark.metadata.resource_version.is_empty() {
                    self.version = bookmark.metadata.resource_version;
                }
                Ok(false)
            }
            WatchEvent::Error(status) if status.code == 410 => Err(End::Gone),
            WatchEvent::Error(status) => Err(End::Retry(Failure::from(kube::Error::Api(status)))),
        }
    }
    fn rows(&self) -> Vec<Value> {
        self.items.values().cloned().collect()
    }
}

#[cfg(test)]
mod tests;
