# Native AWS for EKS: no `aws` CLI, no Granted

Issue #2. Status: phases 1–3 implemented (2026-11-23), phases 4–6 implemented (2026-11-24): the AWS CLI and Granted are no longer used by Pesto. Written 2026-11-22 against `main` at `ae6f7a9`.

## 1. Problem and goals

Pesto needs two external tools for EKS. Granted (`assume`) handles SSO sign-in and the web console. The
`aws` CLI handles discovery, import, session expiry and identity. The kubeconfig that
`aws eks update-kubeconfig` writes also runs `aws eks get-token` on every kubectl call, so the
CLI stays necessary after the import.

Goals, in the owner's words: SSO must work, every list operation must work, and the AWS
console icon must open a browser chosen in Settings from a detected list. That browser is not
necessarily the system default. SSO login and the console each get their own browser setting,
and the user chooses both. Pesto hardcodes no browser and makes none of them a default. For
example, one browser can handle SSO approvals while Firefox with containers handles the console,
one container per profile, as Granted does it today.

1. Sign in to IAM Identity Center (SSO) profiles from `~/.aws/config` with no external tool.
2. List regions, EKS clusters (all pages) and the caller identity natively, keeping today's
   partial-failure behaviour (a denied region is reported, not fatal).
3. Import a cluster into kubeconfig without `aws eks update-kubeconfig`, with `pesto` itself as
   the exec credential plugin.
4. Open SSO approval pages in the **SSO browser** and the AWS console in the **console browser**.
   These are two separate settings, each picked from the detected browsers. When the console
   browser is Firefox, it can open each profile in its own container.
5. Credentials stay in memory only, as today. Secrets never reach argv, logs, history or
   settings.
6. Each phase ships on its own, and the old Granted/CLI path stays as a fallback until the new
   one has been proven on real accounts.

## 2. Non-goals

- A general AWS client. Only the seven API calls listed in §4 are in scope.
- Replacing kubectl (#3). This design produces the EKS token in a way #3 can reuse in-process.
- Making the `aws` command available in Pesto's shell tab. Users who type `aws` there still need
  their own install.
- Chromium-style browser profiles (`--profile-directory`) and containers in browsers other than
  Firefox. These can be added later on the same setting.
- Windows and Linux. The recommended option is macOS-specific on purpose (§5), and §5 also
  describes how to move off it later.

## 3. Current state

All AWS work runs through the job model in `src/jobs.rs`. `Jobs::start` and `start_task` run one
closure per job on a thread. A newer job of the same kind cancels the older one through an
`AtomicBool`. `backend::run_config_with_timeout` (`src/backend.rs`) spawns the process in its own
process group, polls every 40 ms, and on cancel or timeout sends SIGTERM to the group, then
SIGKILL after 5 s (`stop`). Timeouts are 90 s by default and 180 s for `assume` (`timeout_for`).
Results return as `Result<String, String>` to `job_done` and `job_failed` in `src/main.rs`.

| What the user does | Code | Command run today | Output used |
|---|---|---|---|
| Sign in (Cloud page, or opening an EKS context with no session) | `views.rs::aws_sign_in`, `main.rs::sign_in_for` | `assume --exec /usr/bin/env <profile>` (`JobKind::AwsAssume`, `isolate_assume` strips inherited `AWS_*`) | `env` output; `backend::set_aws_session` keeps 6 `AWS_*` vars in a `Zeroizing` static |
| Expiry for the status bar | `main.rs::job_done(AwsAssume)` | `aws configure export-credentials --format process --profile P` (`AwsExpiry`), only when Granted gave no expiry | `Expiration` → `set_aws_expiry` |
| Identity line | same | `aws sts get-caller-identity --output json` (`AwsIdentity`) | `Arn` |
| Scan all regions | `views.rs::discover_clusters` → `backend::discover_eks` | `aws ec2 describe-regions`, `aws sts get-caller-identity --query Account`, then `aws eks list-clusters --region R` for every region, 8 at a time | JSON `{account, clusters[{region,name}], failed[]}` → `cloud::Cloud::parse` |
| Import or sync a cluster | `cloud::Import::connect` | `aws eks update-kubeconfig --name N --region R --alias CTX [--kubeconfig F]` (`CloudConnect`) | kubeconfig written by the CLI; `kubeconfig::rename_in_files` tidies duplicates |
| Any kubectl or helm call on an imported context | `backend::aws_env` + `AwsEnv::apply` | kubectl runs the exec plugin `aws eks get-token --cluster-name N --region R` | the session's `AWS_*` env goes to kubectl only when the context's recorded profile (`Settings.aws_profiles`) matches the session |
| AWS icon in the top bar | `views.rs::open_aws_console` | `assume -c <profile>` (`AwsConsole`) | Granted opens its configured browser |
| Recognise imported contexts | `kubeconfig::eks_contexts` | none | reads `--region` / `--cluster-name` from the exec args |

What users would notice if this changed:

- Error text. `job_failed(AwsAssume)` adds a Granted hint, and the test
  `granted_failures_keep_granteds_message` pins it.
- Where the SSO page opens. Granted uses its own browser setting.
- Scan speed. Each `aws` call starts Python: `aws --version` alone took 0.21 s here (measured,
  on a loaded machine).
- The kubeconfig `exec` block that other tools on the machine read.

`tools.rs` already lists `aws` and `assume` as `OPTIONAL`. The tools dialog says they are only
needed for EKS. `tools.rs` downloads kubectl and helm with `/usr/bin/curl` through the same
`run_config` path, which the recommendation below reuses.

## 4. What has to be built

The native work needs seven AWS calls, an OAuth flow and a URL builder. None of them is large.

| Call | Protocol | Auth |
|---|---|---|
| `ec2:DescribeRegions` | Query API, XML response | SigV4 |
| `sts:GetCallerIdentity` | Query API, XML (STS can also return JSON; to verify) | SigV4 |
| `eks:ListClusters` (follow `nextToken`), `eks:DescribeCluster` | REST, JSON | SigV4 |
| `sso-oidc:RegisterClient`, `StartDeviceAuthorization`, `CreateToken` | JSON | none |
| `sso:GetRoleCredentials` (portal) | JSON | bearer `x-amz-sso_bearer_token` |
| `sts:AssumeRole` (role chaining, MFA; phase 4) | Query API, XML | SigV4 |
| Console sign-in: `signin.aws.amazon.com/federation?Action=getSigninToken` | GET, JSON | the session JSON in the query |
| `sts:GetFederationToken` (console from long-term access keys) | Query API, XML | SigV4 |
| EKS token: presigned `sts:GetCallerIdentity` with signed header `x-k8s-aws-id: <cluster>` | none sent; the URL is the token | SigV4 query presign, `k8s-aws-v1.` + unpadded base64url |

Every option needs three things: an HTTPS transport, SHA-256 and HMAC-SHA-256 (SigV4 and PKCE),
and parsing of a few small XML responses.

## 5. Options

**A. Do nothing.** Keep shelling out. This costs nothing to build, but it fails the issue's goal,
and the CLI stays needed for every kubectl call.

**B. AWS SDK for Rust.** Use `aws-config` (with its `sso` feature) plus `aws-sdk-{eks,ec2,sts,sso,ssooidc}`
and `tokio`. It handles credential chains, SSO cache compatibility, retries and `credential_process`
for free. It is also by far the heaviest option (table below): +145–146 crates, +17 MB binary (+29 MB with EC2), clean build 56–163 s against 17 s,
`aws-lc-sys` (C and `cmake`) plus `ring`, an async runtime in a synchronous app, and frequent
releases to vendor. The EKS presign would still be hand-built.

**C. Lean crates.** `ureq` (native-tls, so Security.framework, no C) for HTTPS, plus `hmac` and
`sha2`, plus hand-written signing. It adds 31 crates, all pure Rust and MIT/Apache, and +0.78 MB to the binary. It
works on other platforms. Using `aws-sigv4` instead of hand signing adds 27 more crates,
including `tokio`, `time` and `futures-util`, and saves about 120 lines. Using `ureq`'s default
rustls brings back `ring` and `cc`.

**D. Platform only (recommended).** Use `/usr/bin/curl` for HTTPS and CommonCrypto (`CCHmac`,
`CC_SHA256`, in libSystem, called through one `extern "C"` block) for hashing. LaunchServices
handles browser discovery and `/usr/bin/open -b` launches the chosen browser. `serde_json` is
already a dependency, and a small tag reader covers the XML. This adds **zero crates and zero
build-time C**, and the binary grows by a few KB. curl uses the macOS trust store, honours
`HTTPS_PROXY`/`NO_PROXY` like the AWS CLI, and fits the existing job model: cancel and timeout
kill it like any other child. Its only drawback is portability. A Linux port would swap
CommonCrypto for `sha2` and `hmac` (option C) behind the same two functions.

**E. Hybrid.** D now, with a cheap move to C later. The signer, the XML reader and the flows sit
behind `fn sha256` / `fn hmac_sha256` / `fn https(request) -> response`, so moving to `ureq` later
only replaces the transport function. That function signature is the only design commitment.

### Dependency cost (measured)

Method: copies of this tree at `ae6f7a9` in a scratch directory. Each copy added the crates and a
probe function that really calls them, so the linker keeps the code. Each variant got a clean
`cargo build --release` in its own target dir, one at a time, on a 12-core Mac with rustc
1.100.0. "New crates" is `cargo tree -e normal,build --target aarch64-apple-darwin`, unique
name+version, minus the baseline's 155. Licences come from `cargo metadata`. The Cargo changes were
made only in the copies; the worktree's `Cargo.toml` and `Cargo.lock` were never changed.

| Variant | Crates added | New crates | Clean release build | Binary | Δ binary | Build-time C / cmake | Licences of new crates |
|---|---|---|---|---|---|---|---|
| baseline (`ae6f7a9`) | none | 0 (155 total) | 17–18 s | 10.29 MB | — | none | — |
| **D**: curl + CommonCrypto | none | **0** | baseline | baseline | ≈ +0 (inferred: only our own code) | none | — |
| **C**: `ureq` 3.5.2 (`native-tls-no-default`) + `hmac` 0.13.0 + `sha2` 0.11.1 | 3 | 31 | 19 s | 11.07 MB | **+0.78 MB** | none (Security.framework) | MIT OR Apache-2.0 (one MIT, one Apache-2.0 WITH LLVM-exception option) |
| C′: same with `native-tls` (bundled Mozilla roots) | 3 | 32 | 19 s | 11.19 MB | +0.90 MB | none | adds CDLA-Permissive-2.0 (`webpki-root-certs`) |
| C+: `ureq` native-tls + `aws-sigv4` 1.6.6 + `aws-credential-types` 1.3.1 | 3 | 58 | 21 s | 11.40 MB | +1.11 MB | none | adds Apache-2.0-only, BSL-1.0 option; pulls `tokio`, `time`, `futures-util` |
| C (rustls): `ureq` default + `hmac` + `sha2` | 3 | 28 | 21 s | 12.51 MB | +2.21 MB | **`ring` (cc, C + asm)** | adds ISC, BSD-3-Clause |
| B−: SDK without EC2: `aws-config` 1.13.3, `aws-sdk-{eks 1.163.0, sts 1.128.0, sso 1.122.0, ssooidc 1.124.0}`, `tokio` 1.54.1 | 6 | 145 | 56 s | 27.57 MB | **+17.28 MB** | **`aws-lc-sys` (cmake + C), `ring`, `cc`** | adds ISC, BSD-3-Clause, multi-licence `aws-lc-sys` |
| B: full SDK, plus `aws-sdk-ec2` 1.283.0 | 7 | 146 | 163 s | 39.59 MB | **+29.29 MB** | same as B− | same |

Notes on reading the table:

- Build times are from a second, quiet round. A first round run while the machine was busy came in 25–80 % slower, but the order was the same (SDK 186 s, SDK without EC2 77 s). Treat ±3 s as noise. 12 cores, rustc 1.100.0.
- Every option except D adds a TLS stack that must be audited and patched, and C/C+ keep it in
  pure Rust. None of the licences found is incompatible with MIT. `aws-lc-sys` carries the longest licence expression
  (ISC AND Apache-2.0 AND MIT AND BSD-3-Clause, with options) and so the most notice work.
- Offline/vendored builds: D needs nothing. C needs about 31 crates vendored. B needs 146, and
  `aws-sdk-ec2` alone is a very large generated crate.

## 6. Recommendation

Adopt **E: D (curl + CommonCrypto + LaunchServices) behind a narrow interface**, with no new crate
dependencies. If the owner later wants Linux or prefers not to depend on curl, move to C
(`ureq` native-tls-no-default + `hmac` + `sha2`, 31 pure-Rust MIT/Apache crates, measured +0.78 MB). Reject B: it costs 17–29 MB, 3–9× the clean-build time, a C/cmake toolchain and 145 crates to call seven endpoints.

Reasons, in order:

1. It meets the owner's "independent of external tooling" goal without trading the AWS CLI for
   146 crates. curl, CommonCrypto and LaunchServices are part of macOS, which the DMG already
   requires.
2. It reuses the code that already works. `run_config_with_timeout` already gives curl process
   groups, cancel, timeouts and error capture, and `tools.rs` already uses `/usr/bin/curl`.
3. SigV4 is small and testable. A prototype in the scratch directory, built on CommonCrypto,
   reproduced the AWS-documented signing key exactly
   (`f4780e2d…404d` for the docs' example secret, date 20120215, us-east-1, iam). It also
   reproduced RFC 4231 HMAC case 2. Its EKS-style presigned `GetCallerIdentity` URL (with a session token and the
   `x-k8s-aws-id` header) had **the same signature, byte for byte,** as the `aws-sigv4` 1.6.6 crate at a fixed time.
   That is about 40 lines of Rust. It is offline evidence only; no real STS endpoint has accepted it yet.
4. The SDK's main extra, automatic credential chains, mostly covers cases that Pesto's UI must
   handle explicitly anyway: an MFA prompt, the browser for SSO, and which profile a context
   belongs to.

## 7. Design

**Module.** Add a new `src/aws.rs` that owns signing, the transport and the API calls, and keep
`backend.rs` as the process layer. Every function is blocking and takes `&AtomicBool`, so it runs
unchanged inside `Jobs::start_task`. The existing JSON contract stays the same. For example,
`discover_eks` keeps returning `{account, clusters, failed}`, so `cloud.rs` and the views are
untouched.

**Transport.** A function `https(method, url, headers, body, cancel) -> Result<(status, body)>`
runs `/usr/bin/curl --config -` and writes the URL, headers and body to curl's stdin, never to
argv. It sets `--write-out "\n%{http_code}"`, `--max-time`, `--proto =https`, and drops `--fail`
so AWS error JSON or XML reaches the parser. AWS errors map to the messages users see today, such
as `AccessDenied`, `ExpiredToken` and `UnrecognizedClientException`. The 8-way region batching
stays.

**Credentials.** `AwsSession` in `backend.rs` stays the single owner. Native sign-in fills it from
`GetRoleCredentials` (`accessKeyId`, `secretAccessKey`, `sessionToken`, `expiration` in ms). That
gives the expiry directly, so the `aws configure export-credentials` job (`AwsExpiry`) goes away.
`AwsEnv` keeps handing the same `AWS_*` vars to kubectl and helm.

**SSO sign-in.** Read `[profile X]` and `[sso-session Y]` from `~/.aws/config`. The keys are
`sso_session`, `sso_start_url`, `sso_region`, `sso_account_id`, `sso_role_name`, plus the legacy
inline `sso_start_url`. Granted's `granted_sso_*` keys should be read too, because Granted
users' profiles may only have those (inferred from Granted's docs; to confirm on a real config).
The flow:

1. `RegisterClient` (public client). Keep the client registration in memory, since it is valid
   for about 90 days and can be reused within the app run.
2. **Authorization code + PKCE** on a `127.0.0.1` loopback listener using `std::net`. This is the
   AWS CLI default since 2.22.0. Use the **device code** flow
   (`StartDeviceAuthorization` → poll `CreateToken` on `authorization_pending` and `slow_down`) as
   the fallback, and as an explicit choice in the sign-in dialog. The PKCE verifier comes from
   `/dev/urandom` and the challenge from CommonCrypto SHA-256.
3. Open the authorize or verification URL in the **SSO browser** (whichever browser the user configured), and
   show the user code in the app for the device flow.
4. `GetRoleCredentials` → session. Job kind stays `AwsAssume` (renamed `AwsSignIn`), with the same
   180 s timeout and the same cancel when another cluster is opened (`switch_cluster_state`).

**Browser settings.** Settings gets two fields, `sso_browser` and `console_browser`. Each is an
`Option<String>` holding a bundle id. `console_browser` also has a `console_containers: bool` that
is only offered when the console browser is Firefox. Each setting has its own picker. Both pickers
list the same browsers, from `LSCopyApplicationURLsForURL(https:, viewer)`, each with its name and
icon. The current system default comes from `LSCopyDefaultApplicationURLForURL` and is labelled
"(system default)". Both calls go through a few `extern "C"` CoreFoundation functions, about 60
lines of unsafe code with tests. The bundle id is read from each app's `Info.plist`.

- *Opening a page:* `/usr/bin/open -b <bundle-id> <url>`, which follows the app if it is moved. The bundle id
  is whatever the user picked from the detected list; Pesto never hardcodes one. The only
  bundle-specific logic is recognising Firefox (`org.mozilla.firefox`), so the containers option
  can be offered.
- *Firefox containers:* Pesto does not create containers itself. It hands Firefox a URL that a
  container add-on handles, which is the same mechanism Granted uses:
  - The default is the **Granted Containers** add-on, which current Granted users already have:
    `ext+granted-containers:name=<profile>&url=<urlencoded console login URL>`. Optional `color` and
    `icon` parameters are derived from the profile name, so each profile keeps a stable colour.
    The URL format is inferred from Granted's behaviour and must be checked against the add-on's
    source before implementing.
  - The alternative is the **Open external links in a container** add-on
    (https://addons.mozilla.org/firefox/addon/open-url-in-container), which uses
    `ext+container:name=…&url=…`. A small choice under the checkbox picks the add-on.
  - The container name is the AWS profile, so the container for `prod` is reused across clicks and
    shared with what Granted created before.
  - The `ext+…` URL has to reach Firefox itself, not LaunchServices' handler lookup. Pesto first
    tries `open -b org.mozilla.firefox <ext-url>`. If that does not reach the add-on, it runs
    Firefox's own binary with `--new-tab <ext-url>` (`open -na Firefox --args --new-tab …`). Only a
    real Firefox with the add-on can settle which works (§11).
  - If the add-on is missing, Firefox shows an unknown-protocol page. Pesto cannot detect add-ons,
    so the checkbox's help text names the add-on to install.
- *Defaults and failures:* if a setting is unset, the first click asks for it once and then
  remembers it. The question pre-selects Granted's configured browser if one is found
  (`~/.granted/config`, `DefaultBrowser`; for Firefox it also ticks containers), else the system
  default. If the chosen browser is no longer installed, the click shows an error naming it; it
  never silently falls back.
- *Which setting each page uses:* SSO approval pages (PKCE authorize URL, device verification URL)
  always use `sso_browser`, because the IdP's session cookie lives there. The console always uses
  `console_browser`.

**Console icon.** Call `getSigninToken` with the session JSON (`sessionId`, `sessionKey`,
`sessionToken`), then open
`…/federation?Action=login&Issuer=Pesto&Destination=<url>&SigninToken=…`. The destination can
deep-link to the open cluster
(`https://<region>.console.aws.amazon.com/eks/home?region=<r>#/clusters/<name>`), which is better
than Granted's console home. Do not send `SessionDuration`, because AWS rejects it for
role-chained credentials. The session must be the open context's profile: if it is not,
`sign_in_for` runs first, as it does for kubectl today. The login URL then opens in the
console browser, wrapped in the container URL when containers are on. Long-term access keys have no session token, which `getSigninToken` needs: Pesto first
calls `GetFederationToken` on the region's STS endpoint, named `pesto-<profile>`, with an
allow-all inline session policy (without one the federated session has no permissions; with
it, exactly the IAM user's own). The IAM user needs `sts:GetFederationToken`.

**Import and exec plugin.** `DescribeCluster` returns the endpoint and CA data. A new writer in
`kubeconfig.rs` adds the cluster, user and context through the existing `edit_files` path, which
keeps the backup, the atomic replace and the YAML-alias refusal. The user's exec block becomes:

```yaml
exec:
  apiVersion: client.authentication.k8s.io/v1beta1
  command: /Applications/Pesto.app/Contents/MacOS/pesto   # current_exe() at import time
  args: [eks, get-token, --cluster-name, NAME, --region, REGION]
  interactiveMode: Never
```

Keeping `--cluster-name` and `--region` means `kubeconfig::eks_contexts` keeps recognising the
context with no change. `pesto eks get-token` is handled at the top of `main()` before eframe
starts. It reads `AWS_*` from its environment, which kubectl passes through from Pesto's
`AwsEnv`, presigns, and prints an `ExecCredential` with `expirationTimestamp` = now + 14 min,
matching the AWS CLI. It never opens a window or the network. If the kubeconfig is used outside
Pesto (the user's own terminal) without credentials, it exits non-zero with:
"No AWS session. Open Pesto and sign in, or re-import this cluster with the AWS CLI."
If `current_exe()` changes because the app moved, Pesto rewrites the `command` of the contexts it
created (known from `Settings.aws_profiles`) at startup and says so in a toast.

## 8. Security

- **Memory only.** AWS credentials stay in the existing `Zeroizing` session. The SSO access and
  refresh tokens and the OIDC client secret go in `Zeroizing` too. Nothing is written to disk
  unless the owner chooses the shared cache (decision 2).
- **No secrets in argv.** curl gets URL, headers and body on stdin (`--config -`), and a unit test
  asserts that the generated argv holds no session value. One exception: the console login URL
  passed to `/usr/bin/open` carries a `SigninToken`. That token is a secret valid for 15 minutes
  and is visible to same-user processes for the moment `open` runs. Granted has the same exposure.
  The same applies to the `ext+granted-containers:` URL, which embeds the login URL.
  Avoiding it would need an Objective-C `NSWorkspace` call; this design accepts the exposure and
  documents it.
- **No secrets in logs or history.** Today `CommandRecord` shows the program and args, so
  `start_task` must only ever get display args such as `["eks","list-clusters","--all-regions"]`,
  never a signed URL. A test enforces this. Error strings come from AWS response bodies, which do
  not echo credentials. The presigned token never goes into a message.
- **Exec plugin.** It writes only the token to stdout and only errors to stderr. kubectl caches
  the token in memory; Pesto does not.
- **Loopback listener.** It binds only to `127.0.0.1`, uses a random port, accepts one request
  matching `state`, and closes after the redirect or the 180 s timeout.
- **TLS.** curl uses the system trust store, so corporate CAs keep working. `--proto =https`
  forbids downgrades.
- **Inherited env.** Keep `INHERITED_AWS_VARS` stripping for the Granted fallback path.

## 9. Phased migration

Each phase has a toggle in Settings ("Use the AWS CLI and Granted instead of Pesto's AWS
support"), on by default only for the phases not yet released. If a native step fails before AWS
answers (transport or parse error), the error message says the toggle exists. Pesto never silently
re-runs the call through the CLI, because that would hide bugs.

| Phase | Ships | Removes | Fallback |
|---|---|---|---|
| 1 (first slice) | SigV4 signer, curl transport, native `discover_eks` and identity | `aws ec2 describe-regions`, `aws eks list-clusters`, `aws sts get-caller-identity` | toggle → current CLI code, kept unchanged |
| 2 | Browser detection; separate SSO and console browser settings; Firefox container URLs; native console sign-in URL | `assume -c` | toggle → `assume -c` |
| 3 | Native SSO sign-in (PKCE + device code), expiry from `GetRoleCredentials` | `assume --exec` and `aws configure export-credentials` for SSO profiles | other profile types, or toggle → Granted |
| 4 | `DescribeCluster` + kubeconfig writer + `pesto eks get-token` | `aws eks update-kubeconfig` and `aws eks get-token` for **new** imports | contexts already imported keep `aws`; a per-context "Switch to Pesto credentials" action rewrites one |
| 5 | Role chaining (`source_profile` + `role_arn` via `AssumeRole`), MFA code prompt, `credential_process`, static keys | the remaining Granted cases | profiles still unsupported say so and name the key |
| 6 | Remove the toggles and the CLI code paths; drop `aws`/`assume` from `tools::OPTIONAL` and the tools dialog text | — | — |

Contexts imported earlier, which still reference `aws`: never rewrite them silently, because other
tools on the machine use that kubeconfig. In-app they keep working while `aws` is installed. When
`aws` is missing, the context's error banner offers "Switch to Pesto credentials" for that
context, which rewrites only its user `exec` block through `edit_files` and keeps the backup.

## 10. First slice: one PR

**Scope.** Add `src/aws.rs` with:

- `sha256` and `hmac_sha256` over CommonCrypto;
- `sign_v4(request, credentials, region, service, time)`, header-based;
- `https()` over `/usr/bin/curl --config -`;
- `describe_regions`, `list_clusters` (follows `nextToken`) and `caller_identity`;
- a tag reader for `<regionName>`, `<Account>` and `<Arn>`.

Then switch `backend::discover_eks` and the `AwsIdentity` job to these functions, add a settings
flag `aws_cli: bool` (default false) that restores the current code, and convert `AwsEnv` values
into credentials. Granted still does sign-in, so the work done before sign-in is untouched.

**Acceptance tests** (`cargo test --locked`, no network):

1. `hmac_sha256` matches RFC 4231 cases 1–3, and `sha256("")` matches the known digest.
2. The signing key for the AWS docs example equals `f4780e2d9f65fa895f9c67b32ce1baf0b0d8a43505a000a1a9e090d414db404d`.
3. `sign_v4` reproduces the AWS SigV4 test-suite vectors `get-vanilla`, `get-vanilla-query-order-key-case`,
   `post-x-www-form-urlencoded` and `get-header-value-trim`, which are checked into `tests/` as
   fixtures.
4. Fixture XML parsing: `DescribeRegions` (17 regions), `GetCallerIdentity`, and an EC2/STS
   `<Error><Code>` body mapping to the message shown today.
5. `list_clusters` with two fixture pages follows `nextToken` and returns 3 clusters. The
   discovery result for fixtures where one region is denied keeps that region in `failed` and the
   others listed. The output parses with the existing `Cloud::parse` and `failed_regions`.
6. The curl argv built for a signed request contains no access key, secret or session token. The
   stdin config contains them only in headers.
7. Cancel: a `https()` call to a non-routable address returns `"cancelled"` within 1 s after the
   flag is set. This reuses `stop`.
8. `cargo fmt --check`, `cargo clippy --all-targets --no-deps -- -D warnings`, and `Cargo.lock`
   unchanged.

**Manual checks against a real account** (cannot be done in CI): the cluster list equals
`aws eks list-clusters` across all regions for an SSO session; a region disabled by SCP shows in
`failed`; an account with more than 100 clusters in one region paginates; time to scan is recorded
before and after.

## 11. Risks and what only a real account can verify

- **SigV4 edge cases** (encoding of `nextToken` and of tokens with `/+=`). Tests 2 and 3 cover the
  algorithm. Real endpoints are the final check. Medium risk until phase 1 runs on real accounts.
- **STS regional endpoint and partition.** The token must be signed for `sts.<region>.amazonaws.com`
  in the cluster's region. China and GovCloud partitions use other hosts. To verify: an EKS
  cluster accepting the Pesto token, in at least two regions.
- **Identity Center configurations.** Orgs that disable device code or require PKCE, custom
  `sso_registration_scopes`, and the delegated-admin region differing from `sso_region` all need
  real IdC instances. Okta- or Entra-federated IdC needs the browser choice tested end-to-end.
- **Granted-only profile shapes** (`granted_sso_*`, `credential_process = granted credential-process`).
  Collect real `~/.aws/config` samples (with names redacted) before phase 3.
- **Firefox containers.** Which launch form gets the `ext+…` URL to the add-on, the add-on's exact
  parameter names, and whether containers Granted created earlier are reused by name. Check this
  on the owner's Firefox before phase 2 merges.
- **Console federation with SSO role credentials.** Granted does this, so it is expected to work,
  but verify `getSigninToken` from `GetRoleCredentials` credentials and from chained ones.
- **Moved app bundle** breaks exec paths until Pesto starts once. This is mitigated by the startup
  rewrite and the clear plugin error.
- **curl output and behaviour across macOS versions.** It is stable, but the DMG's minimum macOS
  should be pinned in the test matrix.
- **Estimate.** The issue says 1–2 weeks. Phases 1–3 fit that range. Phases 4–5 add about a
  week, mostly kubeconfig writing and testing on real accounts.

## 12. Decisions (settled with the owner on 2026-11-22)

The owner set the browser model and asked for the other recommendations to be adopted. A choice
can change at review, but each entry below is now the plan.

1. **Transport and crypto: D**, platform only, behind `https()`/`sha256()`/`hmac_sha256()`. No new
   crates. Moving to C (`ureq` + `hmac` + `sha2`) later means changing three functions, and would
   need a separate dependency approval.
2. **SSO token cache: memory only.** One browser approval per app run. Reading the AWS CLI cache
   (`~/.aws/sso/cache/<sha1 of session name or start URL>.json`; the naming comes from botocore's
   source and is not re-checked here) can be added later as opt-in and read-only. Pesto never
   writes a refresh token to disk.
3. **Browsers: two settings.** An SSO browser and a console browser, each chosen by the user in
   Settings. Pesto ships no default browser and hardcodes none. On first use it asks, offering
   only a suggestion (Granted's configured browser if found, else the system default) that the
   user confirms or changes. Either setting can be changed at any time. Containers default to the Granted Containers add-on, with the `ext+container:` add-on
   as the alternative (§7).
4. **Contexts already imported** stay on `aws`. When `aws` is missing, a per-context "Switch to
   Pesto credentials" is offered. Nothing is rewritten in bulk.
5. **SSO flow:** PKCE with a loopback listener by default, and device code available in the
   sign-in dialog.
6. **Phase 5 scope:** role chaining, MFA and `credential_process`, with static keys last.
7. **Console destination:** a deep link to the open EKS cluster, not the console home.

## Sources

What was measured or reproduced in this session: the dependency table; the CommonCrypto HMAC and SigV4 key
derivation; the presign compared against `aws-sigv4`; and the `curl --config -` request (HTTP 200 from STS with
headers passed on stdin). Everything about AWS behaviour comes from documentation, and has not been tested
against an account.

- AWS CLI, IAM Identity Center sign-in (PKCE default since 2.22.0, `--use-device-code`, token cache in
  `~/.aws/sso/cache`): https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sso.html,
  https://aws.amazon.com/blogs/developer/aws-cli-adds-pkce-based-authorization-for-sso
- `aws eks get-token` output and the token format: https://docs.aws.amazon.com/cli/latest/reference/eks/get-token.html
- Console federation URL, `SessionDuration` rules, 15-minute sign-in URL:
  https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_enable-console-custom-url.html
- Crate versions are the latest reported by `cargo search` on 2026-11-22.
