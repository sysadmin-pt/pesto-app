# Native Kubernetes client (issue #3): design

Status: accepted on 2026-11-22. The owner approved every recommendation in section 11, including the dependencies in D2. Section 12 lists the branches that carry it out.
Measured on 2026-11-22, Apple M2 Max, cargo 1.100.0, against `main` at `ae6f7a9`.

## 1. Problem and goals

Every cluster call in Pesto starts a `kubectl` process, waits for it to exit, and parses its
output. Resource pages refresh by polling every 10 s, the usage charts parse `kubectl top` text,
and a stuck auth plugin is only stopped by the job's wall-clock limit.

Goals, in priority order:

1. **Keep the command log.** Every cluster call Pesto makes stays visible in the command strip and
   the Command history window as a `kubectl …` line that the user can copy and run in a terminal
   to get the same answer. This is the owner's requirement and it constrains the whole design
   (section 5).
2. Live pages: watch the current page instead of re-listing it every 10 s.
3. Lower latency on the read paths (no process start, no auth-plugin run per call, reused TLS
   connections).
4. No output parsing where the API returns structured data (`kubectl top`).
5. Keep what users notice the same: status text, kubeconfig and context handling, AWS session
   handling, error messages, timeouts and cancellation.
6. Each area moves in its own PR and can fall back to `kubectl`.

## 2. Non-goals

- Removing `kubectl`. It stays bundled and required: shells, node debug, the free-form
  "Run kubectl" dialog and (by recommendation) apply/diff keep using it.
- Replacing Helm. Install and upgrade need Helm's Go templates. Listing releases natively is
  possible but is not part of this plan.
- Native AWS (issue #2). This design only makes sure an EKS exec plugin keeps getting the
  in-memory AWS session the way it does today.
- Browsing CRD instances, discovery-driven pages, or controller-style caches.

## 3. Current state

### 3.1 Where kubectl is called

All launches go through three entry points: `Jobs::start` / `Jobs::start_task` (`src/jobs.rs`) for
one-shot commands, `backend::Stream::start` (`src/backend.rs`) for long-running output, and
`terminal::Session::start` (`src/terminal.rs`) for the embedded PTY.

| Area | Code | Command (after `kube_args`) | Job / transport | Output used by |
|---|---|---|---|---|
| Contexts | `App::load_contexts` (`main.rs`) | `kubectl [--kubeconfig F] config view -o json` | `Contexts`, job | context list, current context, `kubeconfig::eks_contexts` |
| Resource pages | `App::load_page` → `backend::resource_args` | `get <plural> -o json [--all-namespaces] --request-timeout=15s` | `Resources`, job | `Row::new`, `backend::status` |
| Namespaces | `App::load_namespaces` | `get namespaces -o json --request-timeout=15s` | `Namespaces`, job | namespace picker |
| Usage charts | `App::refresh_usage` | `top nodes --no-headers`, `top pods --no-headers [-A]` | `NodeMetrics`, `PodMetrics` | text columns parsed by `metrics::parse_nodes` / `parse_pods` |
| YAML tab | `App::fetch_yaml` | `get <plural>/<name> -o yaml --request-timeout=15s` | `Detail` | shown as text, edited, re-applied |
| Logs | `App::fetch_logs` → `backend::pod_log_args` | `logs <pod> --tail=500 [-c C \| --all-containers=true --prefix] [--previous]` | `Logs` job; with Follow, `Stream` | log viewer |
| Port-forward | `App::start_forward` | `port-forward <res>/<name> L:R --address=127.0.0.1` | `Stream` with watchdog shell | Port Forwards page |
| Shells | `App::run_confirmed`, `interactive_shell_args`, `ephemeral_shell_args` | `exec -it … -- /bin/sh`, `debug node/N -it …`, `debug -it <pod> --image=…` | PTY `terminal::Session` | embedded terminal |
| Run kubectl | `dialogs.rs` (`split_args`) | anything the user types | PTY | embedded terminal |
| Debug pod cleanup | `App::start_next_cleanup` | `delete pod node-debugger-… -n default` | `Cleanup` | toast |
| Apply / Diff / Dry-run | `dialogs.rs` (Apply YAML, Diff, Dry-run, Create) | `apply -f -`, `diff -f -`, `apply -f - --dry-run=server` (manifest on stdin) | `Operation`, `Diff` | toast, diff pane |
| Scale / Restart / Delete | `dialogs.rs` | `scale`, `rollout restart`, `delete` | `Operation` (confirmed first) | toast, then refresh |

Helm (`helm list …`, install/upgrade), `aws` (sign-in expiry, identity, EKS discovery,
`eks update-kubeconfig` in `cloud::Import::connect`) and `assume` (Granted) also run through
`Jobs::start`.

Resource pages are a fixed list of 25 built-in plural names (`CATEGORIES` in `main.rs`; the
cluster-scoped ones are listed in `backend::cluster_scoped`). The `customresourcedefinitions` page
lists the definitions, not their instances. There is no discovery, so a static resource table
covers every page.

### 3.2 The job model

- `Jobs::start_task` takes a display `program` and `args` and a closure that does the work on its
  own thread. The display values go into `ActiveCommand` (bottom strip) and `CommandRecord`
  (history, last 30, with status, start time, duration and a copy button in
  `views.rs::command_history_window`). `Jobs::start` is the special case where the closure is
  `run_config(program, args, …)`. **The logged command and the work done are already decoupled.**
  `install_tools` uses this today: it logs `curl` and does several steps.
- A newer job of the same `JobKind` cancels the older one. View jobs are cancelled on page change.
- Cancellation is an `AtomicBool` checked every 40 ms. `backend::stop` sends SIGTERM to the
  child's process group, so auth plugins started by kubectl stop too, then SIGKILL after 5 s.
- Timeouts (`backend::timeout_for`): 90 s by default, 300 s for apply/diff/patch, 600 s for Helm
  release changes, 180 s for `assume`. Reads also pass `--request-timeout=15s`.
- Errors are `stderr + stdout` text and are shown as `"<job label>: <error>"`. `kubectl diff` exit
  code 1 counts as success. For mutating commands stderr warnings are kept.
- Auto-refresh: `App::update` calls `refresh()` when 10 s have passed and no job is running.
  Each refresh adds a history record.

Today `Stream` (log follow, port-forward) and PTY sessions are **not** in the command history.
Their command is only shown in the confirmation dialog (shells) or not at all (follow, forward).

### 3.3 Credentials

- `backend::aws_env` gives a kubectl/helm child the in-memory Granted session (`AwsEnv`,
  `Zeroizing` values) only when the `--context` it targets was imported with the signed-in
  profile. The EKS exec plugin (`aws eks get-token`) inherits it from kubectl's environment.
  Credentials never touch disk or argv.
- kubeconfig parsing and merging are kubectl's job (`config view`). Pesto writes kubeconfig only
  for rename/delete (`kubeconfig.rs`), with `.pesto-bak` backups and a refusal for YAML aliases.
- Secret payloads are stripped from the Secrets list (`strip_secret_payloads`) and redacted in the
  visual view (`redact_secret`).

### 3.4 What users would notice if it changed

Status column text (computed by Pesto from JSON, `backend::status`, which reads `kind`); the
merged kubeconfig and `current-context` logic; `KUBECONFIG` lists in Settings; "Error from server
(Forbidden): …" style messages; the 15 s fail-fast on unreachable clusters; Cancel stopping a
stuck SSO plugin; YAML tab formatting and key order; `--all-containers --prefix` log lines; the
command lines in history, which users copy into a terminal.

## 4. Options

**A. Do nothing / keep shelling out.** Bundling kubectl (separate issue) already fixes installs.
Costs nothing and keeps exact kubectl behaviour. Gives no watches; latency stays at one process
start plus one auth-plugin run per call (each `aws eks get-token` starts Python). Polling keeps
adding a history line every 10 s.

**B. Full native client with `kube` (kube-rs) for everything.** Lists, watches, logs, exec,
port-forward, apply, metrics over the API. Reaches every goal but means re-implementing
`kubectl debug node`, `kubectl diff`, client-side apply semantics and the PTY plumbing for exec.
The highest risk to behaviour users notice, for features where kubectl in a PTY already works.

**C. Hand-rolled thin client** (`ureq` + `rustls` + `tungstenite`). Fewer crates (measured
below), but Pesto would own kubeconfig merging, TLS client certificates, token refresh, watch
resumption and the websocket channel protocol. That is the part kube-rs gets right and tests
across clusters. More of Pesto's own code is more risk than kube's crate count.

**D. Hybrid (recommended).** `kube` for the read paths and the watch: resource pages,
namespaces, detail get, metrics, logs (one-shot and follow). Later, optionally, scale, restart,
delete and port-forward. kubectl stays for everything interactive or with large semantics:
shells, node debug, the Run kubectl dialog, apply, diff, dry-run. Pesto runs exec auth plugins
itself (section 7). Each native operation is described by one value that renders both the API
call and the equivalent kubectl command, and can fall back to kubectl.

## 5. Keeping the command log

The requirement: a user who reads the history must see exactly what they asked the cluster, as a
command they can run themselves.

Design:

```rust
// src/kube_op.rs (new, no dependencies)
pub struct Target { pub config: String, pub context: String, pub namespace: String }
pub enum KubeOp {
    List { target: Target, resource: &'static str },           // get <r> -o json
    Get { target: Target, resource: &'static str, name: String }, // get <r>/<n> -o yaml
    Top { target: Target, nodes: bool },
    Logs { target: Target, pod: String, container: String, previous: bool, follow: bool },
    // later: Scale, Restart, Delete, PortForward
}
impl KubeOp {
    /// What the strip and history show, what Copy puts on the clipboard, and what the
    /// fallback runs. Built by today's helpers (`resource_args`, `pod_log_args`, …).
    pub fn kubectl_args(&self) -> Vec<String>;
}
```

- `kubectl_args()` is built by the existing helpers (`resource_args`, `kube_read_args`,
  `pod_log_args`), so the logged line does not change by a single character. Golden tests pin
  that.
- A new `Jobs::start_op(ctx, kind, op, path)` calls `start_task` with `"kubectl"` and
  `op.kubectl_args()` as the display command, and runs either the native call or
  `run_config("kubectl", …)`. The command shown is the one kubectl would run, and it is exactly
  what the fallback runs, so the log can never drift from a real command.
- `CommandRecord` and `ActiveCommand` get one field, `via: Via { Api, Kubectl }`. The history
  shows a small "API" tag on native rows, with a tooltip of the HTTP request
  (`GET /api/v1/namespaces/x/pods`). Copy still copies the kubectl line. Without the tag, a
  difference between the app and the user's terminal (say, an exec plugin that behaves
  differently) would be confusing.
- Watches are one long-running record, `kubectl get pods -o json --watch …`, shown as Running
  until the page changes. That replaces the record that 10 s polling adds today.
- Follow-logs and port-forwards get a record each when they move to the API. This closes the gap
  in 3.2. It could also be done today for the kubectl path, separately.

Equivalence caveats to state in the tooltip and docs: the kubectl line returns the same data, not
byte-identical output (`kubectl top` text vs the metrics API JSON, watch event framing).

## 6. Dependency cost (measured)

Each variant was added to a throwaway copy of the repo with a probe module that is linked into
the `pesto` binary and calls every API the variant would use. Release builds started from an
empty target directory, one run each with crates already downloaded; times may vary by a few
seconds. Crate counts are unique packages from
`cargo tree --target aarch64-apple-darwin -e normal,build`. No change was committed; the branch's
`Cargo.toml` and `Cargo.lock` are untouched.

| Variant | Clean release build | Binary (shipped, unstripped) | Stripped | Crates (base 155) | C/asm build | Source added |
|---|---|---|---|---|---|---|
| Base (`main`) | 25 s | 10.29 MB | 8.67 MB | 155 | none (libghostty is prebuilt) | – |
| kube 5.1, `client,config,rustls-tls,ring` (lists, watch, logs, metrics: **first slice**) | 52 s | 21.22 MB (+10.9) | 16.69 MB (+8.0) | 244 (+89) | ring (C+asm), psm (asm) | ~98 MB |
| same + `ws` (exec, port-forward) | 56 s | 21.74 MB (+11.4) | 17.06 MB (+8.4) | 260 (+105) | ring, psm | ~103 MB |
| same + `runtime` (`watcher`, relist and backoff) | 71 s | 21.91 MB (+11.6) | 17.20 MB (+8.5) | 286 (+131) | ring, psm | – |
| kube + `ws`, `aws-lc-rs` instead of ring | 80 s | 23.29 MB (+13.0) | 18.53 MB (+9.9) | 265 (+110) | aws-lc-sys (C), psm; built with `cc` here, no cmake/nasm installed | – |
| Thin: ureq 3 + tungstenite 0.28 + rustls/ring (no kubeconfig, auth or watch logic yet) | 41 s | 13.02 MB (+2.7) | 10.84 MB (+2.2) | 193 (+38) | ring | ~21 MB |

All variants also pull `tokio` and `futures`. kube 5.1.0 needs Rust 1.95 (MSRV); CI's toolchain
is newer.

Licences of the new crates (kube with `ws`, 105 crates): 60 MIT OR Apache-2.0, 25 MIT,
7 Apache-2.0 OR MIT / Apache-2.0 OR ISC OR MIT, 3 Unlicense OR MIT, and these that are not
MIT-licensed: kube, kube-client, kube-core, k8s-openapi, sync_wrapper (Apache-2.0); ring
(Apache-2.0 AND ISC); rustls-webpki, untrusted (ISC); subtle (BSD-3-Clause); ar_archive_writer
(Apache-2.0 WITH LLVM-exception, build only). All are permissive and compatible with an MIT app.
None is copyleft. Apache-2.0 and BSD require their licence texts in the DMG; none of the kube
crates ships a NOTICE file. aws-lc-rs adds an ISC/Apache/OpenSSL-style compound licence.

Where the weight comes from (inferred, not profiled): tokio, hyper, rustls, ring and the
k8s-openapi types are most of the 8 MB; `ws` adds only 0.4 MB. `jsonpath-rust` (used by
kube-client's kubeconfig handling) brings `pest`, `stacker` and `psm`, which compiles a small
assembly file. k8s-openapi alone is 39 MB of generated source covering Kubernetes 1.33–1.37.

Not measured: incremental rebuild time, a full `cargo vendor` of the new set, Intel or
universal builds.

## 7. Security

- **Pesto runs exec auth plugins itself; kube never does.** Reading kube-client 5.1.0
  (`client/auth/mod.rs::auth_exec`) shows three problems for Pesto:
  1. The plugin runs with `Command::output()`, which has no timeout, no cancel and no process
     group. A plugin waiting on SSO would block until it exits. Today Cancel kills it.
  2. On failure the error text is `format!("{cmd:?}")`. That Debug string includes any
     environment variable set on the command. Verified locally: `Command` Debug prints
     `AWS_SECRET_ACCESS_KEY="…" "aws" "eks" "get-token"`. Passing the AWS session to kube
     through the kubeconfig `env` would put secrets in a toast.
  3. Unless `interactiveMode: Never`, the plugin inherits the app's stdin and stderr.

  So the native path resolves an exec user like this: run `command args` with
  `backend::run_config` and the context's `AwsEnv` (timeout, cancel, process-group kill,
  messages without env), parse the `ExecCredential`, and give kube only a bearer token or a
  client certificate. The token is cached in memory (`Zeroizing`/`secrecy`) until 60 s before
  `expirationTimestamp`, and dropped on AWS session change, context change or a 401. Nothing is
  written to disk.
- `AwsEnv` selection stays `backend::aws_env`, keyed by the op's context.
- No `tracing` subscriber is installed, so kube's spans go nowhere. Keep it that way, or redact
  headers if one is ever added. Never format `kube::Config` or `AuthInfo` with Debug in messages.
- TLS: rustls with ring. The cluster CA comes from the kubeconfig;
  `insecure-skip-tls-verify` is honoured as kubectl does. rustls is stricter than Go's TLS
  stack in places (certificates without a SAN), which needs testing on real clusters (section 10).
- Secrets page: `strip_secret_payloads` stays in `job_done(Resources)`, which is shared by both
  paths.
- The kubeconfig is read-only on the native path; writing stays in `kubeconfig.rs`.

## 8. Migration plan

Every phase ships on its own, keeps the kubectl path in the code, and is chosen per operation by
`KubeOp` plus one setting (Settings → "Cluster calls: kubectl / API", default per decision D2).
The native path falls back to kubectl only when it **cannot set up** the call: an unsupported
kubeconfig feature (legacy `auth-provider`, `proxy-url` or `HTTPS_PROXY` without the `http-proxy`
feature, plugin `interactiveMode: Always`, unreadable file). It does not fall back on API errors,
because that would run reads twice and hide the real error. A fallback is visible: the record
shows `via: Kubectl` and the toast says why once per context.

0. **`KubeOp`, no dependencies.** Move list/get/top/logs argument building behind `KubeOp`. Add
   `Jobs::start_op` that always runs kubectl, and add golden tests. No behaviour change. Proves
   the log stays identical before any network code exists.
1. **First slice (section 9): native lists for resource pages and namespaces.**
2. **Detail get.** Fetch JSON and render YAML with server key order: parse the response text with
   yaml-rust2, which keeps order (serde_json has no `preserve_order` here, so a `Value` would
   sort keys). Compare with `kubectl get -o yaml` on fixtures and accept small whitespace or
   quoting differences, or keep this op on kubectl if they are not acceptable.
3. **Metrics.** `metrics.k8s.io/v1beta1` NodeMetrics/PodMetrics plus node allocatable give the
   numbers `kubectl top` prints (CPU %, memory %). `metrics::Usage` takes structured values; the
   text parsers stay for the kubectl path. "Metrics API not available" keeps today's in-chart
   message.
4. **Logs.** One-shot and follow via `log_stream`, a `KubeOp::Logs` record for follow too.
   `--all-containers --prefix` becomes one stream per container with Pesto adding the
   `[pod/<pod>/<container>]` prefix kubectl prints. Buffer cap and truncation stay in the viewer.
5. **Watch.** For the current page: list, then watch from its `resourceVersion` with bookmarks,
   relist on 410 Gone, and back off on errors. The 10 s timer stays as the kubectl-path behaviour
   and as a safety relist. Raw `Api::watch` is enough. Add `kube-runtime` (+26 crates, +15 s
   build) only if hand-written relist proves buggy.
6. **Optional writes:** scale (`/scale` patch), rollout restart (the same
   `kubectl.kubernetes.io/restartedAt` annotation patch kubectl sends), delete, debug-pod
   cleanup. Each keeps its confirmation dialog, which shows the kubectl line.
7. **Optional port-forward** with the `ws` feature, a local `127.0.0.1` listener and a record per
   forward. Only worth it if users report problems with the kubectl forward.

Stays on kubectl by recommendation: shells and node debug (PTY works, and `kubectl debug node`
has a lot of behaviour behind it), the Run kubectl dialog, apply, diff and dry-run. Native apply
would mean server-side apply, which changes field ownership on objects kubectl last applied with
client-side apply and can cause conflicts for teams that also use `kubectl apply`. Helm stays as
it is.

Rollback for any phase: switch the setting to kubectl (no data migration; nothing persistent
changes), or revert the phase's PR. Phases 1–5 only read the cluster.

## 9. First slice (one PR)

Scope: resource pages and the namespace list read through the API. Everything else unchanged.
Depends on phase 0 being merged (or included, if the owner prefers one PR).

- Dependencies: `kube = { version = "5.1", default-features = false, features = ["client",
  "config", "rustls-tls", "ring"] }`, `k8s-openapi = { version = "0.29", features =
  ["latest"] }`, `tokio = { features = ["rt-multi-thread", "time", "macros"] }`. This is the
  +89 crates / +8 MB stripped row. The measurement used tokio's `rt` feature only; kube already
  enables `time`, and `tokio-macros` is already in the measured tree, so `rt-multi-thread` should
  add little (not measured).
- `src/kube_native.rs`:
  - One lazily built tokio runtime (two worker threads). The job thread `block_on`s the op and
    races it against the cancel flag (checked every 40 ms) and `timeout_for` / the 15 s request
    timeout.
  - Client cache keyed by (kubeconfig setting, context, AWS session generation). Kubeconfig is
    loaded from `kubeconfig::files(setting)` in order and merged with
    `Kubeconfig::merge` (kubectl's first-wins rules).
  - Exec users are resolved by Pesto as in section 7.
  - Static table plural → (group, version, kind, namespaced) for the 25 pages, built from
    `CATEGORIES`.
  - Results are normalised to what `kubectl get -o json` returns: `{"kind":"List","items":[…]}`
    with `kind` and `apiVersion` set on every item. API lists omit them, and `backend::status`
    and `Row::new` read `kind`. Then the existing `job_done(Resources)` path runs unchanged.
  - Errors are mapped to kubectl's wording: API `Status` →
    `Error from server (<reason>): <message>`; connection failures →
    `Unable to connect to the server: <cause>`; timeout → today's text.
- History rows get `via` and the "API" tag.

Acceptance tests (`cargo test --locked`; CI fmt and clippy clean):

1. Golden: for all 25 pages × {All namespaces, one namespace} × {kubeconfig set, unset},
   `KubeOp::List.kubectl_args()` equals today's `resource_args(…)`; same for namespaces.
2. History: a native list records `program == "kubectl"`, the same args, `via == Api`; Copy text
   equals the kubectl line.
3. Normalisation: a recorded API PodList and NodeList fixture, after normalisation, gives the same
   `Row` name/namespace/status/age as the matching `kubectl get -o json` fixture.
4. Against a local test HTTP server (plain `http://` cluster URL in a temp kubeconfig, no network):
   list succeeds with a bearer token; a 403 `Status` gives `Error from server (Forbidden): …`;
   a server that accepts and never answers fails after the request timeout (shortened in the
   test); Cancel returns `cancelled` within 200 ms.
5. Exec plugin: a temp script that prints an `ExecCredential` is run once, its token is reused
   on the next call, and it runs again after `expirationTimestamp`. A plugin that sleeps is
   killed (with its children) on Cancel and on timeout. A failing plugin's error contains no
   value from `AwsEnv`.
6. Fallback: a kubeconfig whose user has `auth-provider` runs the kubectl path, records
   `via == Kubectl`, and says why once.
7. Manual, before merge: on a local cluster (OrbStack or kind) and on one EKS context signed in
   through Pesto, every page shows the same rows and status in both modes; switching the setting
   mid-session works; unplugging the network fails within 15 s with a readable message.

## 10. Risks, and what only a real cluster or AWS account can verify

- Exec plugins in practice: `aws eks get-token` with a Granted session, `kubelogin`,
  `gke-gcloud-auth-plugin`, plugins that need `provideClusterInfo`. Unit tests cover the
  protocol, not the plugins.
- TLS differences between rustls and kubectl's Go stack on real API servers (SAN-less certs,
  IP-address servers, `tls-server-name`, intermediate CAs in kubeconfig).
- Proxies: corporate `HTTPS_PROXY`/`NO_PROXY` and kubeconfig `proxy-url`. Without the
  `http-proxy` feature these must fall back.
- Watch behaviour on large clusters: event volume, 410 relists, the API server closing watches
  after its timeout, and repaint cost in egui.
- Error message parity on real failures (RBAC, webhooks, throttling) beyond the mapped cases.
- Merge order and `current-context` with multi-file `KUBECONFIG`, compared with
  `kubectl config view`.
- The project has not been tested against real clusters before. Phase 1 needs a written manual
  test list and at least one EKS and one non-EKS cluster.
- Maintenance: kube-rs makes breaking releases often (majors 1.0 through 5.x are on crates.io;
  how often is not measured here), and k8s-openapi drops old Kubernetes versions as it adds new
  ones (0.29 covers 1.33–1.37). Plan for regular dependency bumps.
- Binary size roughly doubles the shipped binary (10.3 → 21.2 MB unstripped). Stripping the
  release binary would save more than kube adds (10.3 → 8.7 MB today), independent of this
  issue.

## 11. Decisions for the owner

All nine were approved as recommended on 2026-11-22.

| # | Decision | Recommendation |
|---|---|---|
| D1 | Do this at all, or stop at bundling kubectl (option A)? | Do it only if live pages and faster EKS reads matter to you. If yes, option D (hybrid). |
| D2 | Approve `kube` 5.1 + `k8s-openapi` 0.29 + `tokio` (+89 crates, +8 MB stripped, +27 s clean build) for the first slice? | Yes, with `default-features = false` and the feature list in section 9. |
| D3 | TLS backend: ring or aws-lc-rs? | ring: smaller, faster build, no cmake on other platforms, plain ISC/Apache licence. |
| D4 | Default of the "Cluster calls" setting after phase 1. | kubectl for one release, then API once the manual test list passes on real clusters. |
| D5 | Native apply (server-side apply) or keep kubectl for apply/diff/dry-run? | Keep kubectl; the field-ownership change is visible to teams that also use `kubectl apply`. |
| D6 | Add `kube-runtime` for watches? | Not at first; use raw watch with relist and add it only if needed. |
| D7 | Command history for follow-logs, port-forwards and shells (missing today). | Yes, as records with the kubectl line; can land before this work, on the kubectl path. |
| D8 | Phase 0 as its own PR, or folded into the first slice? | Its own PR: it has no dependencies and locks the log format first. |
| D9 | Strip the release binary in `release.yml` (unrelated to kube, saves 1.6 MB today). | Yes, keeping a dSYM if crash symbols are wanted. |

## 12. Implementation branches

Local branches, not pushed. Each is one PR, and they merge in this order:

| Branch | Decision | Contents |
|---|---|---|
| `strip-release` | D9 | `strip = "symbols"` in the release profile (10.29 MB to 8.68 MB), and a `THIRD-PARTY-LICENSES.txt` written into the app bundle by `scripts/third-party-licenses.py`. The script refuses any shipped crate whose licence is not on its permissive allow list. Independent of the others. |
| `history-streams` | D7 | Followed logs, port-forwards and terminal sessions get a history record with their kubectl or shell line, which ends as ok, failed or cancelled when the process ends. |
| `kube-op` | D8 | Phase 0: `KubeOp` and `kubectl_args`. Golden tests pin the logged lines, and they pass unchanged on `main`. Stacked on `history-streams`. |
| `native-lists` | D2–D4, D6 | The first slice (section 9). Uses kube 5.1 with `client`, `config`, `rustls-tls` and `ring` only, k8s-openapi 0.29 and tokio. It adds 88 crates and 7.9 MB unstripped (6.2 MB stripped with `strip-release`). Behind the setting **Read resource lists through the Kubernetes API**, off by default. Exec plugins run through `backend::run_plugin`. Unsupported setups fall back to kubectl with a note. Tests use a local fake API server and script plugins. Stacked on `kube-op`. |

Before the default changes (D4), the manual test list in section 10 still has to pass against real clusters: EKS through `aws eks get-token`, a kind or minikube cluster, and a context with a client certificate.

## 13. Shells and port forwards (issue #13)

Added on 2026-12-21, after the first slice. Section 8 recommended keeping shells on kubectl and
making port-forward optional; this section records what was built and what it costs.

- **Dependency:** kube's `ws` feature (WebSocket `exec`/`attach`/`portforward`), plus the tokio
  features `net`, `io-util` and `sync` (no new crates). `ws` adds 13 crates to `Cargo.lock`:
  tokio-tungstenite and tungstenite 0.30 (MIT, MIT OR Apache-2.0) and their handshake helpers
  sha1, digest, block-buffer, crypto-common, cpufeatures, const-oid, hybrid-array, rand,
  rand_core, chacha20 (MIT OR Apache-2.0) and data-encoding (MIT). No C code. Section 6
  measured `ws` at +0.4 MB stripped and +4 s clean build. The fake API server in the tests uses
  `tokio-tungstenite` and `futures` as dev-dependencies, both already in the tree.
- **Protocol:** WebSocket with the `v5.channel.k8s.io` subprotocol, falling back to
  `v4.channel.k8s.io`, as kube negotiates it (v5 adds stream close and came with Kubernetes
  1.30, when kubectl started moving from SPDY to WebSockets). SPDY was not considered: there is
  no maintained Rust client. Older and managed API servers (EKS, GKE, AKS, kind) are still to be
  checked by hand; see the issue #13 notes on what only a real cluster shows.
- **Setting:** the existing API setting (renamed **Use the Kubernetes API for reads, shells and
  port forwards**), off by default. Contexts the API path cannot handle (proxy, auth-provider,
  impersonation, interactive plugin, several kubeconfig files, all-namespaces) fall back to
  kubectl with a note.
- **Shells:** only **Open shell** (`exec -it <pod> [-c c] -- /bin/sh`). `terminal::Session`
  gained a second transport, `RemoteShell` (channels for input, resizes, output and the exit
  status); the Ghostty VT, paste, selection and key encoding are unchanged. The remote TTY's
  line discipline handles Ctrl-C. Node shells, **Debug…** (ephemeral containers) and the
  free-form Shell tab keep kubectl: they need `kubectl debug`'s behaviour.
- **Port forwards:** a listener on `127.0.0.1:<local>` bound before the forward is listed, one
  WebSocket per accepted connection (the protocol carries one stream per port and socket), and
  kubectl's pod choice for services and deployments. Differences from kubectl: the pod is only
  found to be gone on the next connection (kubectl notices at once through its SPDY session),
  and the target pod is chosen once, at start, as kubectl does.
