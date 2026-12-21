# Contributing to Pesto

Thanks for taking a look. Bug reports, fixes and small focused improvements are all welcome.

## Before you start

- For anything bigger than a small fix, open an issue first so we can agree on the approach.
- Security problems go through [SECURITY.md](SECURITY.md), not public issues.
- By taking part you agree to follow the [code of conduct](CODE_OF_CONDUCT.md).

## Building

You need Rust (stable) on a Mac. Then, from the repository root:

```
cargo run
```

The terminal library (libghostty-vt) ships prebuilt in `vendor/native`, so no Zig toolchain or
network access is needed for a normal build. `scripts/rebuild-ghostty.sh` regenerates it; see
[vendor/README.md](vendor/README.md).

Releases are universal (Apple Silicon and Intel). To build the same binary locally, add the
other target with `rustup target add x86_64-apple-darwin` (or `aarch64-apple-darwin` on an
Intel Mac) and run:

```
cargo build --release --target aarch64-apple-darwin
cargo build --release --target x86_64-apple-darwin
mkdir -p target/universal
lipo -create -output target/universal/pesto \
  target/aarch64-apple-darwin/release/pesto target/x86_64-apple-darwin/release/pesto
BINARY="$PWD/target/universal/pesto" scripts/package-dmg.sh 0.0.0-local
```

The Rust you use must come from rustup: a Homebrew `rust` only has the standard library for
its own architecture.

## Before you open a pull request

CI runs the same three checks; please run them locally first:

```
cargo fmt --check
cargo clippy --all-targets --no-deps -- -D warnings
cargo test --locked
```

- Keep pull requests to one change, and explain the why in the description.
- Anything that changes a cluster must go through the existing confirmation flow and show the
  exact command. Never pass user input through a shell.
- Use the tokens and widgets in `src/theme.rs` instead of raw colours or sizes.
- Add or update tests for behaviour you change. Tests must not touch your real kubeconfig,
  settings or clusters.
- New dependencies need a permissive licence (MIT, Apache-2.0, BSD, ISC, Zlib and similar):
  `scripts/third-party-licenses.py` fails the release build otherwise.
- Do not copy code, icons, text or screenshots from other products, including other Kubernetes
  tools. Describe Pesto in its own terms.

## Licence

Pesto is MIT-licensed. By submitting a pull request you agree that your contribution is released
under the same licence.
