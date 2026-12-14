#!/usr/bin/env bash
set -euo pipefail

version=0.0.1
source_commit=dca6965fc9dd8f6af3b743715778f004cdc1ab65
target=aarch64-apple-darwin
identity=io.github.xinqisong.orava.devpreview

[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_OS:-}" == macOS && "${RUNNER_ARCH:-}" == ARM64 ]]
[[ "${GITHUB_REF:-}" == refs/heads/ci/macos-dmg-preview ]]
[[ "$(uname -m)" == arm64 ]]
[[ "$(git rev-parse HEAD)" == "$GITHUB_SHA" ]]
git merge-base --is-ancestor "$source_commit" HEAD
[[ -z "$(git status --porcelain --untracked-files=no)" ]]
# Iterate every tracked change; the app and dependency lockfiles must match the approved base.
while IFS= read -r file; do
  case "$file" in
    .github/workflows/macos-dmg-preview.yml|.github/preview/build-macos.sh) ;;
    *) printf 'Unexpected difference from the approved base: %s\n' "$file" >&2; exit 1 ;;
  esac
done < <(git diff --name-only "$source_commit" HEAD)
git apply --check --exclude="app/src-tauri/src/tray.rs" .github/preview/identity.patch

if [[ "${1:-}" == --validate ]]; then
  printf 'macOS arm64, committed app %s, preview scope confirmed\n' "$source_commit"
  exit
fi
[[ "$#" -eq 0 ]]
[[ "$(node -p 'process.arch')" == arm64 ]]

# This modifies only the hosted checkout, never the tracked app files on the experiment branch.
git apply --exclude="app/src-tauri/src/tray.rs" .github/preview/identity.patch
python3 - <<'PY'
from pathlib import Path
# Keep the committed tray screenshot guard intact; a new menu item changed
# the Rust patch context, so reapply only the established preview labels.
p = Path("app/src-tauri/src/tray.rs")
s = p.read_text(encoding="utf-8")
for old, new in (
    ("打开 Orava", "打开 Orava Dev Preview"),
    ('"退出 Orava"', '"退出 Orava Dev Preview"'),
    ('.tooltip("Orava")', '.tooltip("Orava Dev Preview")'),
):
    assert s.count(old) == (3 if old == "打开 Orava" else 1), old
    s = s.replace(old, new)
p.write_text(s, encoding="utf-8")
p = Path("app/src/features/settings/BackupSettings.tsx")
s = p.read_text(encoding="utf-8")
assert s.count("{msg('intro')}") == 1
assert s.count("disabled={disabled || busy}") == 2
s = s.replace("{msg('intro')}", "{msg('errors.unsupported')}").replace(
    "disabled={disabled || busy}", 'disabled={disabled || busy || navigator.userAgent.includes("Macintosh")}'
)
p.write_text(s, encoding="utf-8")
PY

temp="${RUNNER_TEMP:?}"
export CARGO_TARGET_DIR="$temp/orava-macos-preview-target"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_DEBUG_ASSERTIONS=true
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3 CI=true
artifacts="$temp/orava-macos-preview-artifact"
mkdir "$CARGO_TARGET_DIR" "$artifacts"
config="$CARGO_TARGET_DIR/tauri-preview.json"
cat > "$config" <<'JSON'
{
  "version": "0.0.1",
  "productName": "Orava Dev Preview",
  "identifier": "io.github.xinqisong.orava.devpreview",
  "mainBinaryName": "OravaDevPreview",
  "build": { "devUrl": null, "beforeBuildCommand": null },
  "bundle": {
    "macOS": { "minimumSystemVersion": "11.0", "signingIdentity": "-" }
  }
}
JSON

unset APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID
unset APPLE_API_KEY_PATH APPLE_API_KEY APPLE_API_ISSUER APPLE_SIGNING_IDENTITY

(
  cd app
  pnpm build
  pnpm exec tauri build --debug --target "$target" --config "$config" --bundles dmg --features tauri/custom-protocol -- --locked
)

shopt -s nullglob
dmgs=("$CARGO_TARGET_DIR/$target/debug/bundle/dmg/"*.dmg)
[[ "${#dmgs[@]}" -eq 1 ]]
dmg_name="Orava-Dev-Preview-${version}-macOS-arm64-dca6965.dmg"
dmg="$artifacts/$dmg_name"
/bin/cp "${dmgs[0]}" "$dmg"
hdiutil verify "$dmg"
mount="$(mktemp -d "$temp/orava-preview-mount.XXXXXX")"
mounted=false
cleanup() {
  if [[ "$mounted" == true ]]; then hdiutil detach "$mount" || true; fi
  rmdir "$mount" || true
}
trap cleanup EXIT
hdiutil attach "$dmg" -readonly -nobrowse -noautoopen -mountpoint "$mount"
mounted=true
apps=("$mount/"*.app)
[[ "${#apps[@]}" -eq 1 ]]
app="${apps[0]}"
[[ "$(basename "$app")" == 'Orava Dev Preview.app' ]]
plist="$app/Contents/Info.plist"
plist_value() { /usr/libexec/PlistBuddy -c "Print :$1" "$plist"; }
exe="$(plist_value CFBundleExecutable)"
[[ "$exe" == OravaDevPreview ]]
[[ "$(plist_value CFBundleIdentifier)" == "$identity" ]]
[[ "$(plist_value CFBundleShortVersionString)" == "$version" ]]
bin="$app/Contents/MacOS/$exe"
test -x "$bin"
[[ "$(xcrun lipo -archs "$bin")" == arm64 ]]
file "$bin"
codesign --verify --deep --strict --verbose=2 "$app"
signing="$(codesign -dvv "$app" 2>&1)"
grep -q '^Signature=adhoc$' <<< "$signing"
[[ -f "$app/Contents/Resources/icon.icns" ]] || compgen -G "$app/Contents/Resources/*.icns" >/dev/null

python3 - "$bin" <<'PY'
from pathlib import Path
import sys
app = Path(sys.argv[1]).read_bytes()
for marker in (b'windows/panel/index.html', b'windows/settings/index.html',
               b'devpreview_device_identity_secret_v1', b'devpreview_device_group_key_v1'):
    assert marker in app, marker
assert b'localhost:1420' not in app
PY

hdiutil detach "$mount"
mounted=false
(
  cd "$artifacts"
  shasum -a 256 "$dmg_name" > SHA256SUMS.txt
  shasum -a 256 -c SHA256SUMS.txt
)
sha="$(cut -d' ' -f1 "$artifacts/SHA256SUMS.txt")"
bytes="$(stat -f %z "$dmg")"
{
  printf 'app_source=%s\nworkflow_commit=%s\n' "$source_commit" "$GITHUB_SHA"
  printf 'version=%s\nbundle_id=%s\narch=arm64\nformat=dmg\nsigning=ad-hoc\nnotarized=false\napp_launched=false\n' "$version" "$identity"
  printf 'name=%s\nbytes=%s\nsha256=%s\n' "$dmg_name" "$bytes" "$sha"
  printf 'limitation=Screen capture and the local backup file picker are not implemented on macOS.\n'
} > "$artifacts/build-info.txt"
cat "$artifacts/build-info.txt"
{
  echo '### Verified macOS Apple Silicon preview'
  echo
  printf -- '- Package: %s (%s bytes)\n- SHA-256: %s\n' "$dmg_name" "$bytes" "$sha"
  echo '- Disk image mounted read-only and the embedded arm64 app was verified, not launched.'
  echo '- Ad hoc signing only; no Developer ID signature or Apple notarization.'
  echo '- Screen capture and the local backup file picker are unavailable on macOS.'
} >> "${GITHUB_STEP_SUMMARY:?}"
