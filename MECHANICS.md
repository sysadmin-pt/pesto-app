# Pesto behaviour specification

How Pesto behaves, as implemented in this repository. Kubernetes and Helm behaviour
follows their public documentation.

## Principles
- All cluster access goes through the user's installed `kubectl` and `helm`, using their kubeconfig, auth plugins and RBAC. No credentials are stored by the app.
- Every cluster-changing command is shown in full (context, namespace, kubeconfig when set, exact arguments) and needs confirmation; deletes and Helm uninstalls require typing the resource name.
- Commands are executed as argument vectors. Nothing is passed through a shell, except the fixed watchdog wrapper for port-forwards.
- Background jobs expose their exact program and argument vector in the bottom command strip while they run (stdin manifests/values are indicated, never shown). The bottom-right list icon opens a session command history with status, age, duration and the exact command.
- **Cmd+,** opens Settings (ignored while a confirmation is pending). Settings are a draft until **Save and apply**. Applying them or switching context closes the detail window, shell, log stream and port forwards first, so a stale resource can never be acted on against a different cluster.

## Constants and rules
- Logs: last 500 lines (`--tail=500`); optional `--previous`, `--follow` (streamed), `--all-containers --prefix`. The UI keeps at most 2 MiB and reports when older lines were dropped. A stream that ends is labelled "ended".
- Scale fallback: a workload that reports no replica count is shown as 1.
- Port-forward: binds `127.0.0.1`; the link is `https://localhost:<local port>` when the remote port is 443, otherwise `http://localhost:<local port>`. Forwards are stopped when the cluster or settings change.
- With API calls on, a port forward is served by Pesto: it binds the local port at once (a busy port fails immediately), resolves a service or deployment to one pod the way kubectl does (running and ready first, then newest; a service port maps to its `targetPort`, by number or by name), and opens one WebSocket to `pods/<pod>/portforward` per local connection. It prints kubectl's lines (`Forwarding from …`, `Handling connection for …`, `an error occurred forwarding …`) and stops when the pod is gone. Exec-plugin tokens are renewed per connection as they expire.
- With API calls on, **Open shell** runs `/bin/sh` through `pods/<pod>/exec` (WebSocket channel protocol v5, falling back to v4) with a TTY; keys, pastes and resizes go to the remote terminal and its exit status ends the session like kubectl (`command terminated with exit code N`). Node shells, **Debug…** and the free-form Shell tab keep using kubectl.
- Short commands time out after 90 s; `kubectl apply/diff/patch` get 300 s; `helm install/upgrade/uninstall/rollback` get 600 s; cloud sign-in (`assume`) gets 180 s. On cancel or timeout the process group gets SIGTERM, then SIGKILL after 5 s.
- The 15 s kubectl request timeout is only added to quick reads/cleanups. It is deliberately absent from log follow, shells and port forwards, where it would end the stream.
- Namespace scope: "All namespaces" adds `--all-namespaces` for namespaced resources only; cluster-scoped resources never get `-n`.
- Delete requests use `kubectl delete --wait=false`; the refreshed list shows `Terminating` until finalizers finish, so a slow finalizer cannot block the app's job timeout.
- Node shell: `kubectl debug node/<name>` with a digest-pinned BusyBox image in the `default` namespace; the debug pod is deleted when the shell ends. Cleanup uses the prefix and cluster captured when the shell opened, runs one at a time, and queues any shell that ends meanwhile.
- Secrets: list responses are stripped of `data`, `stringData` and the last-applied annotation; payloads are fetched only when Reveal/YAML is requested. Search never indexes them.
- The free-form Shell tab refuses flags that would retarget the command (`--context`, `--kube-context`, `--kubeconfig`, `--namespace`, `-n`, `-A`, `--all-namespaces`) because the confirmation's scope is derived from the command.
- Confirmation scope uses the effective (last) occurrence of each flag, including `--flag=value` and `-nvalue` forms; apply/search dialogs also list the namespaces the manifest itself names.
- Kubeconfig and Helm chart paths expand a leading `~`. A saved context that is no longer present is cleared with a message. The inner window size is saved on exit and restored on the next launch (clamped to the 960×640 minimum).
- Terminal rendering reuses cached shapes while the render state is clean (selection, size and DPI changes invalidate it). Copy joins rows whose engine wrap flag is set instead of inserting a newline.

## Verification status
Unit tests cover argument building and effective scope, secret payload handling, health derivation, job replacement, YAML parsing and multi-document targets, settings isolation and atomic writes, stream truncation, non-UTF-8 output, process-group cleanup and the PTY round trip. Live-cluster and cloud-provider flows are not exercised by automated tests.
