#!/bin/bash
# Double-click in Finder to build a shareable Apple Silicon macOS installer.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
if [[ "$(uname -s)" != Darwin || "$(uname -m)" != arm64 ]]; then
  echo "This package currently supports Apple Silicon Macs only."
  exit 1
fi
cargo build --offline --locked --release
version=$(awk -F'"' '/^version = "/{print $2; exit}' Cargo.toml)
if ! output=$(scripts/package-dmg.sh "$version" "$PWD/dist"); then
  echo "The app was built at: $PWD/dist/Pesto.app"
  echo "macOS could not create the disk image. Run this helper locally in Terminal."
  exit 1
fi
echo "Ready to share: $output"
echo "Upload that DMG to a shared drive or file-sharing service and send its download link."
if [[ "${1:-}" != --no-reveal ]]; then
  open -R "$output"
fi
