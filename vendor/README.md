# Embedded terminal dependencies

Pesto uses Uzaaft/libghostty-rs revision 575ed6b (2026-10-30), with its pinned Ghostty revision 521cf2c5d30bd48028ca61546c64e7913764073d. Original licenses are retained: `native/LICENSE-ghostty` and `libghostty-rs-575ed6b/LICENSE`. Ghostty VT is linked statically; there is no runtime Ghostty app, dynamic library, or Zig dependency. macOS system zlib remains a platform dependency.

The repository ships the Rust bindings (`libghostty-rs-575ed6b`) and the prebuilt archives and headers for Apple Silicon and Intel (`native/aarch64-apple-darwin`, `native/x86_64-apple-darwin`), not the 128 MB Ghostty/Zig build sources. A normal app build needs no Zig or network:

```
cargo build --offline
```

`libghostty-vt-sys/build.rs` prefers the matching bundled static archive unless `GHOSTTY_SOURCE_DIR` is set. Their SHA-256 sums are recorded in `native/archive.sha256`; verify with `shasum -a 256 -c vendor/native/archive.sha256` from the repository root.

`scripts/rebuild-ghostty.sh [aarch64-apple-darwin | x86_64-apple-darwin]` reproduces either archive; the Intel one is cross-built from an Apple Silicon Mac. It fetches the pinned Ghostty commit into `target/ghostty-src` (or uses `GHOSTTY_SOURCE_DIR`) and requires Zig 0.17.1; Zig fetches its own build dependencies. The archive was built with baseline CPU, ReleaseFast, no SIMD or Kitty graphics, and system zlib. Ghostty sets the archives' minimum macOS (13.0 at the pinned commit). Other architectures require their own matching archive or a source build.

Local changes: the bundled `libghostty-vt-sys/build.rs` prefers the archive above. Rust macro dependencies int-enum and proc-macro2-diagnostics are vendored for offline builds. All terminal parsing, screen state and key encoding are provided by real libghostty-vt; egui draws the resulting cells and a macOS PTY runs the command.
