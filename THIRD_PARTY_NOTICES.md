# Third-Party Notices & Redistribution Licenses

`LiveWallpaper` (MIT License) ships as a portable Windows 11 x64 package containing `LiveWallpaper.exe` alongside dynamically linked FFmpeg runtime libraries and `ffmpeg.exe`. It is **not** a single-file standalone executable: keep the companion DLLs and `ffmpeg.exe` in the same directory as `LiveWallpaper.exe`.

## Bundled Runtime Binaries

### FFmpeg (BtbN LGPL-shared build)
- **Exact release tag:** `autobuild-2026-12-20-12-53`
- **Archive:** `ffmpeg-n8.1.4-43-gfc652537fd-win64-lgpl-shared-8.1.zip`
- **SHA-256:** `3fb0f39d042aa5ad724ec7b32286dc25154c1b7843fa973cc46458648cdc022f`
- **Upstream:** https://github.com/BtbN/FFmpeg-Builds / https://ffmpeg.org/
- **License:** GNU Lesser General Public License v3.0 (LGPL-3.0-or-later, built with `--enable-version3` and without GPL codecs such as `libx264`/`libx265`/`libxvid`).
- **Full license text:** `licenses/FFMPEG-LICENSE.txt`
- **Files redistributed:** `avcodec-62.dll`, `avformat-62.dll`, `avutil-60.dll`, `swscale-9.dll`, `swresample-6.dll`, `avfilter-11.dll`, `avdevice-62.dll`, `ffmpeg.exe`.
- **Source & relinking:** Because `LiveWallpaper.exe` links dynamically against the FFmpeg DLLs, users may replace them with compatible ABI builds. Complete corresponding source code is available from the FFmpeg project (tag `n8.1.4` / commit `fc652537fd`) and the BtbN `FFmpeg-Builds` release tag above.

## Build-Time-Only Toolchains (not redistributed)

- **Rust (`stable-x86_64-pc-windows-gnullvm`):** `rustc 1.100.1` / `cargo 1.100.1` (MIT / Apache-2.0)
- **llvm-mingw:** `llvm-mingw-20261215-ucrt-x86_64.zip` (SHA-256: `3a8a99a53ba23f48e8f9c41214e3170a97aeb1b0b7d9dd2eb4e2c514669a2797`, Apache-2.0 with LLVM Exception / MinGW-w64 runtime licenses)

## Rust Crate Dependencies (statically linked; pinned in `Cargo.lock`)

- `windows` (`0.58.0`) — MIT OR Apache-2.0
- `serde` (`1.0.x`) / `serde_json` (`1.0.x`) — MIT OR Apache-2.0
- `rand` (`0.8.x`) — MIT OR Apache-2.0
- `sha2` (`0.10.x`) — MIT OR Apache-2.0
- `hex` (`0.4.x`) — MIT OR Apache-2.0
- `parking_lot` (`0.12.x`) — MIT OR Apache-2.0
- Build-time only: `cc` (`1.2.x`), `winresource` (`0.1.x`) — MIT OR Apache-2.0
