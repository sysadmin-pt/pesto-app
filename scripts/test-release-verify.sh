#!/usr/bin/env bash
# Regression test for release.yml's "Verify signature and notarization" step: a DMG that is only
# ad-hoc signed (what older tags' packaging scripts produce) must never be published as notarized,
# even when the signing secrets are configured. Runs the step exactly as written in the workflow.
set -euo pipefail

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

/usr/bin/ruby -ryaml -e '
  steps = YAML.load_file(ARGV[0])["jobs"]["release"]["steps"]
  step = steps.find { |s| s["name"] == "Verify signature and notarization" } or abort "verify step not found"
  print step["run"]' "$root/.github/workflows/release.yml" > "$work/verify.sh"

# A legacy-style DMG: an ad-hoc signed app bundle, no Developer ID, no stapled ticket.
VERSION=0.0.0-test
mkdir -p "$work/stage/Pesto.app/Contents/MacOS" "$work/dist"
cp /usr/bin/true "$work/stage/Pesto.app/Contents/MacOS/pesto"
printf '%s\n' '<?xml version="1.0" encoding="UTF-8"?>' \
  '<plist version="1.0"><dict><key>CFBundleExecutable</key><string>pesto</string>' \
  '<key>CFBundleIdentifier</key><string>pt.sysadmin.pesto.test</string></dict></plist>' \
  > "$work/stage/Pesto.app/Contents/Info.plist"
codesign --force --sign - "$work/stage/Pesto.app" >/dev/null 2>&1
hdiutil create -quiet -volname Pesto -fs HFS+ -srcfolder "$work/stage" -format UDZO \
  "$work/dist/Pesto-$VERSION-universal.dmg"

run_step() {  # SIGNING value -> exit status; GITHUB_ENV left in $work/env
  : > "$work/env"
  ( cd "$work" && SIGNING=$1 VERSION=$VERSION DMG="dist/Pesto-$VERSION-universal.dmg" APPLE_TEAM_ID=TEAMID1234 GITHUB_ENV="$work/env" \
      bash -e "$work/verify.sh" ) >"$work/out" 2>&1
}

status=0
if run_step true; then
  echo "FAIL: an ad-hoc DMG passed verification with signing configured"; cat "$work/out"; status=1
elif grep -q 'NOTARIZED=true' "$work/env"; then
  echo "FAIL: NOTARIZED=true was set for an ad-hoc DMG"; status=1
else
  echo "ok: ad-hoc DMG with signing configured is rejected ($(grep -m1 '::error::' "$work/out" || true))"
fi

if run_step false && grep -qx 'NOTARIZED=false' "$work/env"; then
  echo "ok: without signing the release is marked not notarized"
else
  echo "FAIL: without signing, NOTARIZED=false was not set"; cat "$work/out"; status=1
fi
exit $status
