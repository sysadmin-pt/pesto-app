#!/usr/bin/env bash
# Build a signed DMG from an existing release binary. The file name says which Macs it runs on:
# Pesto-VERSION-universal.dmg for a binary with both arm64 and x86_64 (made with lipo), else
# Pesto-VERSION-arm64.dmg or Pesto-VERSION-x86_64.dmg.
# Usage: scripts/package-dmg.sh VERSION [OUTPUT_DIR]
# BINARY=/path/to/pesto can override target/release/pesto.
#
# Signing is ad-hoc unless SIGN_IDENTITY names a Developer ID Application identity in the
# keychain (its name or SHA-1). With SIGN_IDENTITY, also setting NOTARY_KEY (path to an
# App Store Connect API key .p8), NOTARY_KEY_ID and NOTARY_ISSUER notarizes and staples the DMG.
set -euo pipefail

version=${1:?usage: package-dmg.sh VERSION [OUTPUT_DIR]}
out_dir=${2:-"$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)/dist"}
app_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
binary=${BINARY:-"$app_dir/target/release/pesto"}

sign_identity=${SIGN_IDENTITY:-}
notarize=false
if [ -n "${NOTARY_KEY:-}${NOTARY_KEY_ID:-}${NOTARY_ISSUER:-}" ]; then
  if [ -z "$sign_identity" ] || [ ! -f "${NOTARY_KEY:-}" ] || [ -z "${NOTARY_KEY_ID:-}" ] || [ -z "${NOTARY_ISSUER:-}" ]; then
    echo "Notarizing needs SIGN_IDENTITY, NOTARY_KEY (an existing .p8 file), NOTARY_KEY_ID and NOTARY_ISSUER." >&2
    exit 1
  fi
  notarize=true
fi

case "$version" in
  ""|*[!A-Za-z0-9._-]*)
    echo "Invalid version: $version" >&2
    exit 1
    ;;
esac
if [ ! -f "$binary" ]; then
  echo "Missing release binary: $binary (run cargo build --release first)" >&2
  exit 1
fi
case "$(lipo -archs "$binary")" in
  *arm64*x86_64*|*x86_64*arm64*) arch_label=universal; macs="Apple Silicon and Intel Macs" ;;
  arm64) arch_label=arm64; macs="Apple Silicon Macs" ;;
  x86_64) arch_label=x86_64; macs="Intel Macs" ;;
  *) echo "Unexpected architectures in $binary: $(lipo -archs "$binary")" >&2; exit 1 ;;
esac
if [ ! -f "$app_dir/assets/icon.png" ]; then
  echo "Missing icon: $app_dir/assets/icon.png" >&2
  exit 1
fi

mkdir -p "$out_dir"
staging=$(mktemp -d "$out_dir/.dmg.XXXXXX")
trap 'rm -rf "$staging"' EXIT
bundle="$staging/Pesto.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
cp "$binary" "$bundle/Contents/MacOS/pesto"
cp "$app_dir/LICENSE" "$bundle/Contents/Resources/LICENSE"
cp "$app_dir/vendor/libghostty-rs-575ed6b/LICENSE" "$bundle/Contents/Resources/LICENSE-libghostty-rs"
cp "$app_dir/vendor/native/LICENSE-ghostty" "$bundle/Contents/Resources/LICENSE-ghostty"
cp "$app_dir/assets/fonts/OFL.txt" "$bundle/Contents/Resources/LICENSE-geist-fonts"
( cd "$app_dir" && python3 -I scripts/third-party-licenses.py "$bundle/Contents/Resources/THIRD-PARTY-LICENSES.txt" )

# Build the bundle icon from the same artwork used for the window icon.
iconset="$staging/Pesto.iconset"
mkdir -p "$iconset"
for spec in "16 16" "32 16@2x" "32 32" "64 32@2x" "128 128" "256 128@2x" "256 256" "512 256@2x" "512 512" "1024 512@2x"; do
  read -r size name <<< "$spec"
  sips -z "$size" "$size" "$app_dir/assets/icon.png" --out "$iconset/icon_$name.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$bundle/Contents/Resources/Pesto.icns"
rm -rf "$iconset"

cat > "$bundle/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Pesto</string>
<key>CFBundleDisplayName</key><string>Pesto</string>
<key>CFBundleIdentifier</key><string>pt.sysadmin.pesto</string>
<key>CFBundleExecutable</key><string>pesto</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleIconFile</key><string>Pesto</string>
<key>CFBundleShortVersionString</key><string>${version}</string>
<key>CFBundleVersion</key><string>${version}</string>
<key>LSMinimumSystemVersion</key><string>11.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$bundle/Contents/Info.plist" >/dev/null
if [ -n "$sign_identity" ]; then
  # Notarization requires the hardened runtime and a secure timestamp.
  codesign --force --options runtime --timestamp --sign "$sign_identity" "$bundle" >/dev/null
else
  codesign --force --sign - "$bundle" >/dev/null
fi
codesign --verify --strict "$bundle"

ln -s /Applications "$staging/Applications"
cat > "$staging/READ ME.txt" <<NOTES
Pesto — for $macs

Drag Pesto.app into Applications, then open it from Applications.
This is an independent MIT-licensed Kubernetes workspace.

NOTES
if [ "$notarize" != true ]; then
  cat >> "$staging/READ ME.txt" <<'NOTES'
This build is locally signed, not Apple notarized. macOS may block a downloaded
copy. If you trust the sender, try opening it, then use System Settings >
Privacy & Security > Open Anyway. Do not disable Gatekeeper.
Or, from Terminal, remove the quarantine flag from this app only:
  sudo xattr -rd com.apple.quarantine /Applications/Pesto.app

NOTES
fi
cat >> "$staging/READ ME.txt" <<'NOTES'
kubectl and Helm are not bundled; Pesto can download them. Amazon EKS needs
no AWS CLI: Pesto signs in to your AWS profiles itself.
Rust and Ghostty do not need to be installed. Use your own kubeconfig and login.
No sender settings, credentials or cluster configuration are included.
NOTES

rm -rf "$out_dir/Pesto.app"
ditto "$bundle" "$out_dir/Pesto.app"
output="$out_dir/Pesto-$version-$arch_label.dmg"
hdiutil create -volname "Pesto" -fs HFS+ -srcfolder "$staging" -format UDZO -ov "$output" >/dev/null
hdiutil verify "$output" >/dev/null
if [ -n "$sign_identity" ]; then
  codesign --force --timestamp --sign "$sign_identity" "$output" >/dev/null
fi
if [ "$notarize" = true ]; then
  # notarytool can exit 0 with an Invalid status, so check the status it reports.
  result=$(xcrun notarytool submit "$output" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" \
    --issuer "$NOTARY_ISSUER" --wait --timeout 30m --output-format json)
  status=$(printf '%s' "$result" | plutil -extract status raw -o - -)
  if [ "$status" != Accepted ]; then
    echo "Notarization finished with status: $status" >&2
    id=$(printf '%s' "$result" | plutil -extract id raw -o - -)
    xcrun notarytool log "$id" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER" >&2 || true
    exit 1
  fi
  xcrun stapler staple "$output" >&2
  xcrun stapler validate "$output" >&2
  spctl --assess --type open --context context:primary-signature --verbose "$output" >&2
fi
( cd "$out_dir" && shasum -a 256 "$(basename "$output")" > "$(basename "$output").sha256" )
echo "$output"
