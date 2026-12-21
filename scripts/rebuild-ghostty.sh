#!/bin/sh
# Developer-only: regenerate the bundled native archive. End users need no Zig.
# usage: scripts/rebuild-ghostty.sh [aarch64-apple-darwin | x86_64-apple-darwin]
# The Apple Silicon archive is built for the host; the Intel one is cross-built. Ghostty sets
# its own minimum macOS (13.0 at the pinned commit) for both; Pesto requires the same.
set -eu
target=${1:-aarch64-apple-darwin}
case "$target" in
  aarch64-apple-darwin) zig_target= ;;
  x86_64-apple-darwin) zig_target=-Dtarget=x86_64-macos ;;
  *) echo "Unsupported target: $target" >&2; exit 2 ;;
esac
app_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
: "${ZIG:=zig}"
commit=521cf2c5d30bd48028ca61546c64e7913764073d
src="${GHOSTTY_SOURCE_DIR:-$app_dir/target/ghostty-src}"
if [ ! -f "$src/build.zig" ]; then
  echo "Fetching Ghostty $commit into $src (set GHOSTTY_SOURCE_DIR to use a local checkout)."
  mkdir -p "$src"
  git -C "$src" init -q
  git -C "$src" remote add origin https://github.com/ghostty-org/ghostty.git 2>/dev/null || true
  git -C "$src" fetch --depth 1 origin "$commit"
  git -C "$src" checkout -q FETCH_HEAD
fi
export ZIG_GLOBAL_CACHE_DIR="$app_dir/target/zig-native-cache"
# strip rewrites the archive's symbol table; a zero date keeps the result byte-for-byte the same
# from one rebuild to the next.
export ZERO_AR_DATE=1
out="$app_dir/vendor/native/$target"
# Ghostty reads its version from `git describe` in the working directory; run there so a
# Pesto release tag (vX.Y.Z) is not mistaken for a Ghostty one.
cd "$src"
# $zig_target is empty or one word, so it is left unquoted on purpose.
# shellcheck disable=SC2086
"$ZIG" build -j2 $zig_target \
  -Demit-lib-vt=true -Doptimize=ReleaseFast -Dcpu=baseline \
  -Dapp-runtime=none -Demit-xcframework=false -Demit-themes=false \
  -Dvt-features=-kitty-graphics -Dsimd=false -fsys=zlib \
  --prefix "$out" \
  --build-file "$src/build.zig"
# Only the static archive ships: drop the dylibs and pkg-config files the build also emits, and
# strip debug info as the committed archive is. Then refresh the checksum.
rm -rf "$out"/lib/*.dylib "$out/share"
strip -S "$out/lib/libghostty-vt.a"
cd "$app_dir"
shasum -a 256 vendor/native/*-apple-darwin/lib/libghostty-vt.a > vendor/native/archive.sha256
