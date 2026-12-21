# Driftframe

Native Windows 11 x64 live video wallpaper app built in Rust with Direct3D 11 + FFmpeg `d3d11va` hardware decoding, event-driven pause/resume, and a loopback-only REST control API.

## Download

| Platform | Direct Link | Status |
|---|---|---|
| **Windows 11 x64 (Installer)** | [`Driftframe-Setup.exe`](https://github.com/HIXXPLAYZZ-crypto/Drift-Frame/raw/main/Driftframe-Setup.exe) | Built & desktop-tested (Win 11 Build `26300`) |
| **Windows 11 x64 (Portable)** | [`portable/`](portable/) | Keep `LiveWallpaper.exe`, `ffmpeg.exe`, 7 FFmpeg DLLs, `THIRD_PARTY_NOTICES.md`, and `licenses/FFMPEG-LICENSE.txt` together |
| **macOS Apple Silicon (13+, ad-hoc signed, unnotarized `.dmg`)** | [`Driftframe-macos-arm64-unsigned`](https://github.com/HIXXPLAYZZ-crypto/Drift-Frame/actions/runs/50777603515#artifacts) | Compiled & ad-hoc sealed on `macos-15` (not notarized / not desktop-tested; GitHub sign-in required for CI artifacts) |
| **Linux x86_64 (KDE Plasma 6 Wayland)** | [`driftframe-linux-x86_64`](https://github.com/HIXXPLAYZZ-crypto/Drift-Frame/actions/runs/50777603515#artifacts) | Compiled on `ubuntu-24.04` (not desktop-tested; GitHub sign-in required for CI artifacts) |

See [`PORTS.md`](PORTS.md) for the full support matrix, platform limits, and Linux install/uninstall steps.

## Build

```powershell
.\scripts\build_release.ps1
```

Outputs `dist\LiveWallpaper.exe`, `dist\Driftframe-win64-portable.zip`, and `dist\Driftframe-Setup.exe`.

## Tested Formats

Tested on Ryzen 7 9700X / RTX 5070 / Windows 11 Build `26300`. Files are probed by content (`protocol_whitelist=file`), not extension.

| Container | Codecs | Playback |
|---|---|---|
| MP4 | H.264, HEVC (8/10-bit), VP9, AV1 | HW (`d3d11va`) |
| MKV | H.264, HEVC, VP9, AV1 | HW (`d3d11va`) |
| WebM | VP9, AV1 | HW (`d3d11va`) |
| MOV | H.264, HEVC | HW (`d3d11va`) |
| AVI | H.264 / MPEG-4 Part 2 | HW / SW fallback (offers compatible copy) |
| Encrypted / corrupt / empty | — | Rejected with clear error |

4K soak: `30.00 fps` (4K30, 10 min, 0 drops) and `60.00 fps` (4K60, 10 min, 0 drops).

## Memory & Power Behavior

- Stops decoding and presentation immediately when another app or File Explorer takes focus.
- After 10 s out of focus (immediately on fullscreen, lock, or sleep), saves the playhead, unloads decoders and 4K GPU textures, and keeps one `≤ 1280×720` still. Resumes from the saved position when returning to the desktop without overriding manual **Pause**.

## Local REST API (`/api/v1`)

Bound to `127.0.0.1:47831` (control-only, no video streaming, no LAN/CORS). Write requests require `Authorization: Bearer <token>` from `%LOCALAPPDATA%\LiveWallpaper\api_token`.

- `GET /api/v1/health`, `/status`, `/settings`, `/history`
- `POST /api/v1/probe`, `/wallpaper`, `/playback`, `/history/clear`, `/convert`, `/convert/cancel`
- `PATCH /api/v1/settings`

```powershell
$hdr = @{ Authorization = "Bearer $((Get-Content "$env:LOCALAPPDATA\LiveWallpaper\api_token" -Raw).Trim())" }
Invoke-RestMethod http://127.0.0.1:47831/api/v1/status
Invoke-RestMethod -Method POST http://127.0.0.1:47831/api/v1/playback -Headers $hdr `
  -ContentType "application/json" -Body '{"action":"pause"}'
```

## Limits & Licenses

- Desktop attachment in [`src/desktop.rs`](src/desktop.rs) uses undocumented Explorer `Progman`/`SHELLDLL_DefView`/`WorkerW` contracts (and `0x052C` fallback on older builds). If attachment fails, the normal desktop is preserved.
- Driftframe is MIT licensed. Bundled FFmpeg `n8.1.4` (`win64-lgpl-shared`) is dynamically linked under LGPL-3.0-or-later — see [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and `licenses/FFMPEG-LICENSE.txt`.
