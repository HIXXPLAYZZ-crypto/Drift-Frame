# Driftframe Cross-Platform Port Status & Support Matrix

Branch: `feat/macos-linux-port` (Windows `main` remains untouched and regression-tested).

## Architecture

- **Shared core (`crates/driftframe-core/`):** OS-independent settings & recent library (`config`), strict local path validation (`paths`), pause/idle-unload/launch-animation policy (`policy`), DTOs (`types`), loopback-only `/api/v1/*` REST server with Bearer auth (`api`), and adapter traits (`platform`).
- **Windows (`src/`):** Reuses `driftframe-core` directly. Keeps existing Win32/D3D11/FFmpeg `d3d11va` renderer, desktop attachment, UI, tray, and `Driftframe-Setup.exe` installer intact.
- **macOS (`crates/driftframe-macos/` + `macos/DriftframeMac.{h,m}`):** Native AppKit desktop-level window (`kCGDesktopWindowLevel`, click-through, all Spaces, non-activating), `AVQueuePlayer` + `AVPlayerLooper` (`AVFoundation` / VideoToolbox hardware decode, muted, Fit/Fill, trim), downscaled still on 10 s idle release, `SMAppService` login startup, dark AppKit control UI + menu bar item.
- **Linux (`crates/driftframe-linux/` + `linux/plasma6-plugin/`):** Native KDE Plasma 6 Wayland wallpaper plugin (`io.github.driftframe.wallpaper`, Qt 6 `QtMultimedia`) paired with a Rust loopback controller, `systemd-logind` lock/sleep monitor (`gdbus`), `kdialog`/`zenity` picker, and opt-in XDG autostart.

## Support Matrix

| Target | Implementation | Compiled on Native Runner | Desktop-Tested | Notes / Limits |
|---|---|---|---|---|
| **Windows 11 x64** (`LiveWallpaper.exe`) | Complete | **Yes** (local Win 11 Build `26300`) | **Yes** | Proven 4K30/4K60 `d3d11va`, X-close/Win+D resume, 10 s idle unload, installer verified |
| **macOS Apple Silicon (13+)** (`Driftframe.app` / `.dmg`) | Implemented | **Yes** (`macos-15`, run `50777603515`) | **No** | Ad-hoc sealed unless `DRIFTFRAME_CODESIGN_ID` is set (not notarized; no Gatekeeper bypass). Partial desktop exposure behind small windows is not detectable without Accessibility permissions (never requested); pauses on non-Finder app activation. |
| **Linux — KDE Plasma 6 Wayland** | Implemented | **Yes** (`ubuntu-24.04`, run `50777603515`) | **No** | Native Plasma `WallpaperItem` plugin (never a fake bottommost window). Wayland hides global foreground app focus from unprivileged clients without compositor protocols (KWin scripting / `org_kde_plasma_window_management`); lock/sleep uses `systemd-logind`. |
| **Linux — GNOME / X11 / other Wayland** | Not implemented | No | No | Explicitly **untested / unsupported**. |
| **macOS Intel (`x86_64`)** | Not targeted | No | No | Apple Silicon (`aarch64-apple-darwin`) targeted first. |

## Reproducible Packaging Commands

- **Windows:** `.\scripts\build_release.ps1` → `dist\LiveWallpaper.exe`, `dist\Driftframe-win64-portable.zip`, `dist\Driftframe-Setup.exe`
- **macOS (run on macOS):** `bash scripts/package_macos.sh` → `dist/Driftframe-macos-arm64.dmg` (unsigned unless `DRIFTFRAME_CODESIGN_ID` / `DRIFTFRAME_NOTARY_PROFILE` are set)
- **Linux (run on Linux):** `bash scripts/package_linux.sh` → `dist/driftframe-linux-x86_64.tar.gz` (install/uninstall with `./install.sh` / `./uninstall.sh`, no root)
- **CI native builds (no releases):** [`.github/workflows/port-builds.yml`](.github/workflows/port-builds.yml) builds macOS Apple Silicon and Linux artifacts on `feat/**` pushes or manual dispatch.
