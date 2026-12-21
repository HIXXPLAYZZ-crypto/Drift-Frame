#!/usr/bin/env bash
# Cleanly uninstalls Driftframe Plasma 6 wallpaper plugin, controller, and XDG autostart.
set -euo pipefail

pkill -f driftframe-linux >/dev/null 2>&1 || true

rm -f "${HOME}/.local/bin/driftframe-linux"
rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/driftframe.desktop"

if command -v kpackagetool6 >/dev/null 2>&1; then
  kpackagetool6 -t Plasma/Wallpaper -r io.github.driftframe.wallpaper >/dev/null 2>&1 || true
fi
rm -rf "${XDG_DATA_HOME:-$HOME/.local/share}/plasma/wallpapers/io.github.driftframe.wallpaper"

echo "Uninstalled Driftframe plugin, controller, and autostart entry."
