#!/bin/sh
# Developer-only: regenerate the bundled native archive. End users need no Zig.
set -eu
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
# Ghostty reads its version from `git describe` in the working directory; run there so a
# Pesto release tag (vX.Y.Z) is not mistaken for a Ghostty one.
cd "$src"
"$ZIG" build -j2 \
  -Demit-lib-vt=true -Doptimize=ReleaseFast -Dcpu=baseline \
  -Dapp-runtime=none -Demit-xcframework=false -Demit-themes=false \
  -Dvt-features=-kitty-graphics -Dsimd=false -fsys=zlib \
  --prefix "$app_dir/vendor/native/aarch64-apple-darwin" \
  --build-file "$src/build.zig"
# Only the static archive ships: drop the dylibs and pkg-config files the build also emits, and
# strip debug info as the committed archive is. Then refresh the checksum.
out="$app_dir/vendor/native/aarch64-apple-darwin"
rm -rf "$out"/lib/*.dylib "$out/share"
strip -S "$out/lib/libghostty-vt.a"
cd "$app_dir"
shasum -a 256 vendor/native/aarch64-apple-darwin/lib/libghostty-vt.a > vendor/native/archive.sha256
