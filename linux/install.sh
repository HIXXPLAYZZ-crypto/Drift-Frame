#!/usr/bin/env bash
# User-level installer for Driftframe KDE Plasma 6 Wayland plugin + controller.
# Requires NO root privileges.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
BIN_DIR="${HOME}/.local/bin"
PLUGIN_SRC="$HERE/plasma6-plugin"

mkdir -p "$BIN_DIR"
cp "$HERE/driftframe-linux" "$BIN_DIR/driftframe-linux"
chmod +x "$BIN_DIR/driftframe-linux"

if command -v kpackagetool6 >/dev/null 2>&1; then
  if kpackagetool6 -t Plasma/Wallpaper -s io.github.driftframe.wallpaper >/dev/null 2>&1; then
    kpackagetool6 -t Plasma/Wallpaper -u "$PLUGIN_SRC"
  else
    kpackagetool6 -t Plasma/Wallpaper -i "$PLUGIN_SRC"
  fi
else
  PLUGIN_DST="${XDG_DATA_HOME:-$HOME/.local/share}/plasma/wallpapers/io.github.driftframe.wallpaper"
  rm -rf "$PLUGIN_DST"
  mkdir -p "$(dirname "$PLUGIN_DST")"
  cp -R "$PLUGIN_SRC" "$PLUGIN_DST"
fi

echo "Installed Driftframe Linux controller to $BIN_DIR/driftframe-linux"
echo "Installed Plasma 6 wallpaper plugin: io.github.driftframe.wallpaper"
echo "Select it in: Desktop Settings -> Wallpaper Type -> Driftframe"
echo "Run controller with: $BIN_DIR/driftframe-linux"
echo "Optional login autostart: $BIN_DIR/driftframe-linux --set-login on"
