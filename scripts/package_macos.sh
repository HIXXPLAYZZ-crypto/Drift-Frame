#!/usr/bin/env bash
# Reproducible macOS (Apple Silicon) packager for Driftframe.
# Produces dist/Driftframe.app and dist/Driftframe-macos-arm64.dmg.
# Signs/notarizes ONLY if DRIFTFRAME_CODESIGN_ID (and optionally
# DRIFTFRAME_NOTARY_PROFILE) are provided. Otherwise outputs an UNSIGNED DMG
# without attempting to bypass Gatekeeper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "ERROR: scripts/package_macos.sh must run on macOS." >&2
  exit 1
fi

ARCH="$(uname -m)"
TARGET="aarch64-apple-darwin"
if [[ "$ARCH" != "arm64" ]]; then
  echo "WARNING: Host architecture is $ARCH; building for $TARGET." >&2
fi

echo "=== Building driftframe-macos ($TARGET) ==="
rustup target add "$TARGET" >/dev/null 2>&1 || true
cargo build --release --locked -p driftframe-macos --target "$TARGET"

echo "=== Assembling Driftframe.app ==="

DIST="$REPO_ROOT/dist"
APP="$DIST/Driftframe.app"
DMG="$DIST/Driftframe-macos-arm64.dmg"
STAGE="$DIST/dmg_stage"

rm -rf "$APP" "$DMG" "$STAGE"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$STAGE"

cp "target/$TARGET/release/driftframe-macos" "$APP/Contents/MacOS/Driftframe"
chmod +x "$APP/Contents/MacOS/Driftframe"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Driftframe</string>
  <key>CFBundleDisplayName</key><string>Driftframe</string>
  <key>CFBundleIdentifier</key><string>io.github.driftframe.macos</string>
  <key>CFBundleVersion</key><string>0.1.0</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleExecutable</key><string>Driftframe</string>
  <key>CFBundleIconFile</key><string>Driftframe</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

if [[ -f "assets/Driftframe.png" ]] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  ICONSET="$DIST/Driftframe.iconset"
  rm -rf "$ICONSET"
  mkdir -p "$ICONSET"
  for sz in 16 32 128 256 512; do
    sips -z "$sz" "$sz" "assets/Driftframe.png" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
    dbl=$((sz * 2))
    sips -z "$dbl" "$dbl" "assets/Driftframe.png" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Driftframe.icns"
  rm -rf "$ICONSET"
fi

if [[ -n "${DRIFTFRAME_CODESIGN_ID:-}" ]]; then
  echo "Signing Driftframe.app with authorized Developer ID identity..."
  codesign --force --deep --options runtime --timestamp --sign "$DRIFTFRAME_CODESIGN_ID" "$APP"
  codesign --verify --deep --strict --verbose=2 "$APP"
else
  echo "NOTICE: DRIFTFRAME_CODESIGN_ID not set — applying ad-hoc signature only (required for valid Apple Silicon bundle seal; NOT notarized for Gatekeeper)."
  codesign --force --deep --sign - "$APP"
  codesign --verify --deep --strict --verbose=2 "$APP"
fi

cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "Driftframe" -srcfolder "$STAGE" -ov -format UDZO "$DMG"
rm -rf "$STAGE"

if [[ -n "${DRIFTFRAME_CODESIGN_ID:-}" && -n "${DRIFTFRAME_NOTARY_PROFILE:-}" ]]; then
  echo "Submitting DMG for notarization..."
  xcrun notarytool submit "$DMG" --keychain-profile "$DRIFTFRAME_NOTARY_PROFILE" --wait
  xcrun stapler staple "$DMG"
fi

echo "Packaged: $DMG"
ls -lh "$DMG"
