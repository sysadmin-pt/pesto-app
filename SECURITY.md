# Security policy

Pesto runs `kubectl` and `helm` with your real cluster credentials, signs in to AWS profiles,
and opens shells in pods and nodes. A bug in how it builds commands, confirms changes or handles
credentials can do real damage, so reports are welcome and taken seriously.

## Reporting a vulnerability

Please do not open a public issue for a security problem.

- Preferred: use **Report a vulnerability** on this repository's **Security** tab (GitHub private
  vulnerability reporting).
- Or email security@pesto.pt.

Include what you found, how to reproduce it, and the Pesto version (Settings → About). You
should get a reply within a few days. Once a fix is released, you will be credited in the release
notes unless you prefer not to be.

## Supported versions

Only the latest release gets security fixes. Pesto is an early release, so please update before
reporting.

## In scope

- Commands that run against a different cluster, namespace or resource than the confirmation
  dialog shows, or that run without a confirmation.
- Ways around the Shell tab's refusal of retargeting flags (`--context`, `--namespace` and so on).
- Leaks of credentials, SSO tokens or Secret payloads: to disk, logs, the command history, child
  processes that should not get them, or other users on the same Mac.
- Problems in the AWS sign-in flows (SSO with PKCE or device code, AssumeRole, `credential_process`)
  and in the EKS token Pesto writes for kubectl.
- Tampering with the `kubectl` and `helm` downloads Pesto verifies.
- A release whose signature does not check out. Release DMGs are signed with a Developer ID and
  notarized by Apple; `spctl -a -vv /Applications/Pesto.app` should report
  `source=Notarized Developer ID`. Each release also publishes its SHA-256.

## Out of scope

- What your own kubeconfig, RBAC or AWS permissions already allow. Pesto can only do what your
  credentials can do.
- Vulnerabilities in kubectl, Helm, Kubernetes or AWS themselves; please report those upstream.
