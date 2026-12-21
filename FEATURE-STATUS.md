# Feature status

What Pesto does today and where it stops. This describes the current source code; it is not
a live-cluster certification or a promise of future features.

## What works
- **Clusters**: a menu under the logo lists every context in your kubeconfig, with favourites
  first. Switching closes anything still tied to the previous cluster.
- **Resources**: the common Kubernetes resources and CRD definitions, with search, namespace
  filters and sortable columns.
- **YAML**: view, edit, reload, preview the diff and apply with confirmation.
- **Logs and shells**: filtered log snapshots, live log following, and shell sessions in pods and
  nodes through a built-in terminal (libghostty-vt on a local PTY).
- **Helm**: list, install, upgrade and uninstall releases.
- **Metrics**: the Overview page shows current CPU and memory for the cluster, each node and the
  busiest pods, when metrics-server is installed.
- **Port forwarding**, scale, restart and delete, each confirmed before it runs.
- **Tools**: if `kubectl` or `helm` are missing, Pesto can download them with verified checksums.
- **Native API reads** (experimental, off by default): with **Read resource lists and YAML through the
  Kubernetes API** on in Connection settings, resource pages, object YAML, the namespace list and the
  Pods tab are read from the API server instead of `kubectl get`. Command history still shows the
  equivalent kubectl command, marked API. Exec credential plugins (such as `aws eks get-token`) are
  run by Pesto with its usual timeout and cancel. Contexts that use an auth-provider, impersonation,
  a proxy or an interactive plugin keep using kubectl. Overview charts read node and pod usage from
  `metrics.k8s.io` and calculate percentages from node allocatable resources. Logs, shells and
  scale/restart still run through kubectl.
- **Native API changes** (experimental, off by default): with **Apply, diff and delete through the
  Kubernetes API (server-side apply)** on in Connection settings, Apply YAML, Create resources, Diff
  and Dry-run use server-side apply (`kubectl apply --server-side`, field manager `kubectl`), and
  deletes are sent as an API delete with background cascade. Every change is still confirmed with its
  full kubectl command, and the confirmation also lists the exact API requests. Manifests the API path
  cannot place the way kubectl does (custom resources and other kinds outside the built-in table,
  `List` documents, YAML aliases or directives) run that same `--server-side` command with kubectl.
  Conflicts with other field managers are reported, never forced. Diff masks Secret values like
  `kubectl diff`.

## Amazon EKS
Pesto discovers EKS clusters in every region of an AWS account with its own signed AWS requests
(sent with the system curl; the AWS CLI is not needed) and imports them into kubeconfig itself: it
reads the endpoint and certificate from EKS and writes the context with `pesto eks get-token` as
the credential plugin. Contexts imported earlier with the AWS CLI keep using it until you choose
**Use Pesto credentials** on that cluster in the Cloud page, and contexts Pesto wrote are repointed
at startup if the app has moved.

Choosing a profile from `~/.aws/config` signs in and lists the clusters. Supported profile types:
- SSO (`sso-session`, legacy `sso_*` keys, or `granted_sso_*` keys): the approval page opens in the
  SSO browser chosen in Settings and returns to Pesto on 127.0.0.1 (PKCE), or Pesto shows a device
  code to confirm.
- Roles assumed from another profile (`source_profile` + `role_arn`, also chained, with
  `external_id`, `role_session_name` and `duration_seconds`) through STS AssumeRole, asking for the
  MFA code when the role has `mfa_serial`.
- `credential_process` commands, run without a shell.
- Static keys from `~/.aws/credentials` or `~/.aws/config`.

Credentials and SSO tokens are held in memory only, and one SSO approval covers every profile of
the same start URL for the app run. When a browser approval's access token expires, Pesto renews
it with the refresh token AWS issued and opens the browser again only once AWS ends the SSO
session; device-code sign-ins get no refresh token and ask each time. The console button signs in to the open cluster's EKS page and
opens it in the browser chosen in Settings, optionally in a Firefox container named after the
profile (through a container add-on you install separately). Profiles with long-term access keys open
it through a federation token (the IAM user needs `sts:GetFederationToken`).

## Known limits
- macOS 13 (Ventura) or later, on Apple Silicon and Intel.
- Instances of custom resources cannot be browsed yet; CRD definitions can.
- Metrics show the current moment only, with no history.
- AWS profiles that use `credential_source` or `web_identity_token_file` are not supported and say so.
- Azure AKS and Google GKE discovery were removed for now.
- Live clusters and live AWS accounts are not exercised by the automated tests.
