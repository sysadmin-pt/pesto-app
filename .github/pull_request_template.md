## What and why

<!-- One change per pull request. Explain why it is needed; link the issue if there is one. -->

## Checklist

- [ ] `cargo fmt --check`, `cargo clippy --all-targets --no-deps -- -D warnings` and `cargo test --locked` pass locally
- [ ] Tests added or updated for changed behaviour, without touching a real kubeconfig, settings or cluster
- [ ] Anything that changes a cluster goes through the confirmation flow and shows the exact command
- [ ] UI uses the tokens and widgets in `src/theme.rs`
- [ ] Any new dependency has a permissive licence
- [ ] Screenshots attached for visible UI changes

See [CONTRIBUTING.md](https://github.com/sysadmin-pt/pesto-app/blob/main/CONTRIBUTING.md) for details.
