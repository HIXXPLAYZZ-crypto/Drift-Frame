# Driftframe — Direct Portable Downloads (Windows 11 x64)

Everything needed to run Driftframe without Rust, Cargo, or manual setup is in this folder.

## Important: Keep Companion Files Together
`LiveWallpaper.exe` is **not** a single-file standalone executable. It dynamically links against the FFmpeg LGPL-3.0 shared DLLs and invokes `ffmpeg.exe` for thumbnails and compatible-copy conversion.

**To run without extracting a ZIP**, download all of these files into the **same folder** and double-click `LiveWallpaper.exe`:
- `LiveWallpaper.exe`
- `ffmpeg.exe`
- `avcodec-62.dll`
- `avdevice-62.dll`
- `avfilter-11.dll`
- `avformat-62.dll`
- `avutil-60.dll`
- `swresample-6.dll`
- `swscale-9.dll`
- `THIRD_PARTY_NOTICES.md`
- `licenses/FFMPEG-LICENSE.txt`

*(For a single-file install without downloading individual files, use `Driftframe-Setup.exe` from the repository root.)*

*(Do not redistribute `LiveWallpaper.exe` alone without the companion DLLs and `licenses/FFMPEG-LICENSE.txt`.)*
