#!/usr/bin/env bash
# Reproducible Linux (KDE Plasma 6 Wayland) packager for Driftframe.
# Produces dist/driftframe-linux-x86_64.tar.gz.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "ERROR: scripts/package_linux.sh must run on Linux." >&2
  exit 1
fi

cargo build --release --locked -p driftframe-linux

DIST="$REPO_ROOT/dist"
STAGE="$DIST/driftframe-linux-x86_64"
TAR="$DIST/driftframe-linux-x86_64.tar.gz"

rm -rf "$STAGE" "$TAR"
mkdir -p "$STAGE"

cp "target/release/driftframe-linux" "$STAGE/driftframe-linux"
chmod +x "$STAGE/driftframe-linux"
cp -R "linux/plasma6-plugin" "$STAGE/plasma6-plugin"
cp "linux/install.sh" "$STAGE/install.sh"
cp "linux/uninstall.sh" "$STAGE/uninstall.sh"
chmod +x "$STAGE/install.sh" "$STAGE/uninstall.sh"

cat > "$STAGE/README-LINUX.md" <<'MD'
# Driftframe — Linux (KDE Plasma 6 Wayland)

## Supported Target
- **Target:** KDE Plasma 6 on Wayland (`io.github.driftframe.wallpaper`).
- **Untested / unsupported:** GNOME, X11, Hyprland, Sway, and other Wayland compositors.

## Runtime Dependencies
- KDE Plasma 6 (`plasma-workspace`, `kpackagetool6`)
- Qt 6 Multimedia + Wayland (`qt6-multimedia`, `qt6-multimedia-ffmpeg` or GStreamer, `qt6-wayland`)
- `ffmpeg` / `ffprobe` and VA-API or NVDEC drivers for hardware decode
- `glib2` (`gdbus`) for `systemd-logind` session lock/sleep monitoring
- Optional: `kdialog` (or `zenity`) for native file picker

## Install / Uninstall
```bash
./install.sh     # installs plugin + controller to ~/.local (no root)
./uninstall.sh   # removes plugin, controller, and XDG autostart
```
MD

tar -C "$DIST" -czf "$TAR" "driftframe-linux-x86_64"
rm -rf "$STAGE"

echo "Packaged: $TAR"
ls -lh "$TAR"
