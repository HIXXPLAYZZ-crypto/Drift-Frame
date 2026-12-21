# Driftframe

Native Windows 11 x64 live video wallpaper utility built in Rust with Direct3D 11 + FFmpeg `d3d11va` hardware decoding, event-driven foreground pause, matte black/charcoal/white UI, and a loopback-only REST control API.

> **Important packaging note:** `dist/LiveWallpaper.exe` dynamically links against the companion FFmpeg LGPL-3.0 shared DLLs (`avcodec-62.dll`, `avformat-62.dll`, `avutil-60.dll`, `swscale-9.dll`, `swresample-6.dll`, `avfilter-11.dll`, `avdevice-62.dll`) and invokes the bundled `ffmpeg.exe` for thumbnail generation and compatible-copy conversion. It is **not** a single-file standalone binary — extract and keep all files in `dist/Driftframe-win64-portable.zip` together.

## Direct Downloads

- **Standalone installer (recommended, single `.exe` — no ZIP, no companion DLLs):** [`Driftframe-Setup.exe`](Driftframe-Setup.exe) (`67.80 MB`). Double-click to install Driftframe per-user (no admin rights required) into `%LOCALAPPDATA%\Programs\Driftframe\`, add a Start Menu shortcut (optional Desktop shortcut), and register an uninstaller in Windows Installed Apps.
- **Portable files (`portable/`):** [`portable/`](portable/) contains the unpacked app (`LiveWallpaper.exe`, `ffmpeg.exe`, all 7 FFmpeg DLLs, `THIRD_PARTY_NOTICES.md`, and `licenses/FFMPEG-LICENSE.txt`). Keep all unpacked files in the **same folder**.

## Build & Package (reproducible)

```powershell
.\scripts\build_release.ps1
```

Outputs:
- `dist\LiveWallpaper.exe` (0.84 MB, Rust `stable-x86_64-pc-windows-gnullvm` + pinned `llvm-mingw-20261215-ucrt-x86_64`, zero compiler runtime DLL dependencies)
- `dist\Driftframe-win64-portable.zip` (self-contained portable Windows ZIP with `LiveWallpaper.exe`, companion FFmpeg DLLs, `ffmpeg.exe`, `README.md`, `THIRD_PARTY_NOTICES.md`, and `licenses\FFMPEG-LICENSE.txt`)

## Desktop Integration & Known Limits

All undocumented Explorer integration is isolated inside [`src/desktop.rs`](src/desktop.rs):
- **Windows 11 24H2+ / Build 26100+ (tested on Build 26300):** Raised Desktop layout — `SHELLDLL_DefView` and `WorkerW` are direct children of `Progman`. Driftframe parents its click-through (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`, `WS_DISABLED`, `WM_NCHITTEST -> HTTRANSPARENT`) window to `Progman` immediately behind `SHELLDLL_DefView` in Z-order.
- **Classic Windows 10 / 11 < 24H2:** Sends `0x052C` (`0xD`, `0x1`) to `Progman` and parents to the sibling `WorkerW` behind `SHELLDLL_DefView`.
- **Safety:** If attachment fails, no covering window is created and the normal desktop is preserved. Exiting via tray **Quit** destroys the wallpaper window and restores the normal desktop.
- **Limit:** Relies on Explorer's internal `Progman`/`SHELLDLL_DefView`/`WorkerW` hierarchy and message `0x052C`, which are undocumented Windows shell contracts and could change in future OS builds.

## Tested Format & Codec Matrix

Tested on AMD Ryzen 7 9700X / NVIDIA GeForce RTX 5070 (Driver `32.0.16.2147`) / 32 GB RAM / Windows 11 Pro Build `26300`. Contents are probed directly (`protocol_whitelist=file`) rather than trusting file extensions.

| Container | Codec | Resolution / FPS | Decoder | HW Accel | Dropped | Result |
|---|---|---|---|---|---|---|
| MP4 | H.264 (8-bit) | 1280×720 / 30, 3840×2160 / 30 & 60 | `h264 (d3d11va)` | Yes | 0 | Pass |
| MP4 | HEVC (8-bit) | 1280×720 / 30, 3840×2160 / 30 | `hevc (d3d11va)` | Yes | 0 | Pass |
| MP4 | HEVC (10-bit P010) | 1280×720 / 30 | `hevc (d3d11va)` | Yes | 0 | Pass |
| MP4 | VP9 | 1280×720 / 30 | `vp9 (d3d11va)` | Yes | 0 | Pass |
| MP4 | AV1 | 1280×720 / 30, 3840×2160 / 30 | `av1 (d3d11va)` | Yes | 0 | Pass |
| MKV | H.264 | 1280×720 / 30 | `h264 (d3d11va)` | Yes | 0 | Pass |
| MKV | HEVC | 1280×720 / 30 | `hevc (d3d11va)` | Yes | 0 | Pass |
| MKV | VP9 | 1280×720 / 30 | `vp9 (d3d11va)` | Yes | 0 | Pass |
| MKV | AV1 | 1280×720 / 30 | `av1 (d3d11va)` | Yes | 0 | Pass |
| WebM | VP9 | 1280×720 / 30 | `vp9 (d3d11va)` | Yes | 0 | Pass |
| WebM | AV1 | 1280×720 / 30 | `av1 (d3d11va)` | Yes | 0 | Pass |
| MOV | H.264 | 1280×720 / 30 | `h264 (d3d11va)` | Yes | 0 | Pass |
| MOV | HEVC | 1280×720 / 30 | `hevc (d3d11va)` | Yes | 0 | Pass |
| AVI | H.264 | 1280×720 / 30 | `h264 (d3d11va)` | Yes | 0 | Pass |
| AVI | MPEG-4 Part 2 | 1280×720 / 30 | `mpeg4 (sw)` | No (fallback) | 0 | Pass (offers compatible H.264 copy) |
| MKV renamed `.mp4` | HEVC | 1280×720 / 30 | `hevc (d3d11va)` | Yes | 0 | Pass (probed as `matroska,webm`) |
| MP4 (encrypted CENC) | H.264 | — | Rejected | — | — | Pass (rejected with encryption error) |
| MP4 (truncated / text / 0-byte / audio-only) | — | — | Rejected | — | — | Pass (rejected with clear error) |

## Measured 10-Minute 4K Soak Results

Seamless 10-second 3840×2160 H.264 clips looped continuously (`pause_when_app_in_front=false` only for the soak; default is `true`):

| Profile | Duration | Avg Presented FPS | Frames | Dropped | Loops | Worst Loop Gap | Avg CPU | Avg GPU SM | Avg NVDEC | Max RAM | Active Renderers |
|---|---|---|---|---|---|---|---|---|---|---|---|
| **4K30** | 10 min | **30.00 fps** | 18,167 | 0 | 60 | 20.48 ms | 0.28% | 2.4% | 5.3% | 191.2 MB | 1 |
| **4K60** | 10 min | **60.00 fps** | 36,268 | 0 | 60 | 6.23 ms | 0.48% | 2.0% | 9.9% | 191.3 MB | 1 |

## Memory-Release Mode (Measured on `earth-4k.mp4`, 3840×2160 @ 60 fps H.264)

- Immediately stops decoding and presentation when another app, File Explorer, or Driftframe UI takes focus.
- After 10 seconds out of focus (or immediately on true captionless/borderless fullscreen, lock, or sleep), saves the exact playhead, drops both decoders (`primary` + `staged` prebuffer) and 4K GPU textures, flushes D3D11, and keeps only one downscaled still (`≤ 1280×720`) so the desktop never flashes. No working-set trimming is used.
- Resumes at the saved playhead when the desktop returns without ever overriding manual **Pause**.

| State | Private RAM | Dedicated GPU | Shared GPU | Resume to First Frame |
|---|---:|---:|---:|---:|
| **Previous build — Paused 12 s** | `223.45 MB` | `782.22 MB` | `43.90 MB` | `48 ms` (warm) |
| **Updated build — Playing** | `279.62 MB` | `782.11 MB` | `34.41 MB` | — |
| **Updated build — Paused 1 s (warm)** | `256.09 MB` | `782.11 MB` | `34.41 MB` | `< 1 ms` (warm) |
| **Updated build — Unloaded 12 s (`out_of_focus_10s`)** | **`134.99 MB`** | **`61.71 MB` (−92.1%)** | **`3.45 MB` (−90.0%)** | `109–592 ms` (cold reopen+seek) |
| **After 20 switch cycles — Unloaded** | `190.06 MB` | **`61.72 MB`** | `7.67 MB` | flat across 20 cycles (`q=0`, `renderers=1`) |

## Localhost REST API (`/api/v1`)

Bound strictly to `127.0.0.1:47831`. Control-only (never streams video bytes).
All mutating endpoints require the per-user Bearer token stored at `%LOCALAPPDATA%\LiveWallpaper\api_token`. Foreign browser `Origin` headers return `403`. No wildcard CORS, no remote fetching, no LAN exposure.

```powershell
$token = (Get-Content "$env:LOCALAPPDATA\LiveWallpaper\api_token" -Raw).Trim()
$hdr = @{ Authorization = "Bearer $token" }

# Read status & playback counters
Invoke-RestMethod http://127.0.0.1:47831/api/v1/status

# Apply a wallpaper
Invoke-RestMethod -Method POST http://127.0.0.1:47831/api/v1/wallpaper -Headers $hdr `
  -ContentType "application/json" `
  -Body '{"path":"C:\\Videos\\loop.mp4","trim_start_sec":0,"trim_end_sec":10,"fit_mode":"fill"}'

# Pause / Resume / Toggle / Stop
Invoke-RestMethod -Method POST http://127.0.0.1:47831/api/v1/playback -Headers $hdr `
  -ContentType "application/json" -Body '{"action":"pause"}'

# Update settings
Invoke-RestMethod -Method PATCH http://127.0.0.1:47831/api/v1/settings -Headers $hdr `
  -ContentType "application/json" `
  -Body '{"pause_when_app_in_front":true,"pause_on_lock_or_sleep":true,"start_with_windows":false,"fit_mode":"fill"}'

# Clear recent history (never deletes videos or unsets active wallpaper)
Invoke-RestMethod -Method POST http://127.0.0.1:47831/api/v1/history/clear -Headers $hdr -Body '{}'

# Convert readable file to cached compatible H.264 MP4 / Cancel
Invoke-RestMethod -Method POST http://127.0.0.1:47831/api/v1/convert -Headers $hdr `
  -ContentType "application/json" -Body '{"path":"C:\\Videos\\old.avi"}'
Invoke-RestMethod -Method POST http://127.0.0.1:47831/api/v1/convert/cancel -Headers $hdr -Body '{}'
```

## Redistribution & Licenses

See [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and `licenses/FFMPEG-LICENSE.txt`. Driftframe code is MIT licensed. Bundled FFmpeg `n8.1.4-43-gfc652537fd` (`win64-lgpl-shared`, `--enable-version3`, no GPL codecs) is dynamically linked under LGPL-3.0-or-later.
