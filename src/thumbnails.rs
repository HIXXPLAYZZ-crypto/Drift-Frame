//! Local thumbnail caching (cached 16:9 BMPs) and lightweight opt-in in-window preview player.

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, DeleteDC, HBITMAP, HDC, StretchDIBits, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{LoadImageW, IMAGE_BITMAP, LR_LOADFROMFILE};
use windows::core::PCWSTR;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use crate::config::thumbnail_dir;
use crate::converter::locate_ffmpeg_exe;
use crate::probe::{
    lw_ff_close, lw_ff_next_frame, lw_ff_open, lw_ff_seek, LwDecodedFrameRaw, LW_ERR_EOF,
    LW_ERR_NONE, LW_FMT_CPU_BGRA,
};

const CREATE_NO_WINDOW: u32 = 0x08000000;
const MAX_DISK_THUMBNAILS: usize = 40;

fn prune_thumbnail_cache() {
    let dir = thumbnail_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_file() {
                return None;
            }
            let modified = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, p))
        })
        .collect();
    if files.len() <= MAX_DISK_THUMBNAILS {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let remove_count = files.len() - MAX_DISK_THUMBNAILS;
    for (_, p) in files.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(p);
    }
}

pub fn thumbnail_path_for(video_path: &str) -> Option<PathBuf> {
    let meta = std::fs::metadata(video_path).ok()?;
    let mut h = Sha256::new();
    h.update(video_path.to_ascii_lowercase().as_bytes());
    h.update(meta.len().to_le_bytes());
    if let Ok(m) = meta.modified() {
        if let Ok(d) = m.duration_since(std::time::UNIX_EPOCH) {
            h.update(d.as_secs().to_le_bytes());
        }
    }
    let key = hex::encode(h.finalize());
    Some(thumbnail_dir().join(format!("{}.bmp", &key[..16])))
}

/// Generates a cached 16:9 BMP thumbnail using bundled `ffmpeg.exe`. Never modifies the original.
pub fn generate_thumbnail(video_path: &str, seek_sec: f64) -> Option<String> {
    let out_path = thumbnail_path_for(video_path)?;
    if out_path.is_file() {
        return Some(out_path.to_string_lossy().to_string());
    }
    let ffmpeg = locate_ffmpeg_exe()?;
    let dir = thumbnail_dir();
    let _ = std::fs::create_dir_all(&dir);

    let tmp = out_path.with_extension("bmp.part");
    let _ = std::fs::remove_file(&tmp);
    let ss = if seek_sec > 0.2 {
        format!("{seek_sec:.2}")
    } else {
        "0.25".to_string()
    };

    let status = Command::new(ffmpeg)
        .creation_flags(CREATE_NO_WINDOW)
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-nostdin")
        .arg("-protocol_whitelist")
        .arg("file")
        .arg("-ss")
        .arg(&ss)
        .arg("-i")
        .arg(video_path)
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg("scale=640:360:force_original_aspect_ratio=decrease,pad=640:360:(ow-iw)/2:(oh-ih)/2:color=0x181818")
        .arg("-f")
        .arg("image2")
        .arg("-c:v")
        .arg("bmp")
        .arg(&tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;

    if status.success() && tmp.is_file() {
        if std::fs::rename(&tmp, &out_path).is_ok() {
            prune_thumbnail_cache();
            return Some(out_path.to_string_lossy().to_string());
        }
    }
    let _ = std::fs::remove_file(&tmp);

    // Retry from t=0 for ultra-short clips (< 0.25s).
    let status0 = Command::new(locate_ffmpeg_exe()?)
        .creation_flags(CREATE_NO_WINDOW)
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-nostdin")
        .arg("-protocol_whitelist")
        .arg("file")
        .arg("-i")
        .arg(video_path)
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg("scale=640:360:force_original_aspect_ratio=decrease,pad=640:360:(ow-iw)/2:(oh-ih)/2:color=0x181818")
        .arg("-f")
        .arg("image2")
        .arg("-c:v")
        .arg("bmp")
        .arg(&tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    if status0.success() && tmp.is_file() && std::fs::rename(&tmp, &out_path).is_ok() {
        prune_thumbnail_cache();
        return Some(out_path.to_string_lossy().to_string());
    }
    let _ = std::fs::remove_file(&tmp);
    None
}

pub fn clear_thumbnail_cache() {
    let dir = thumbnail_dir();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

pub fn load_bmp_hbitmap(path: &str) -> Option<HBITMAP> {
    if !Path::new(path).is_file() {
        return None;
    }
    let w: Vec<u16> = OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let h = LoadImageW(None, PCWSTR(w.as_ptr()), IMAGE_BITMAP, 0, 0, LR_LOADFROMFILE).ok()?;
        if h.0.is_null() {
            None
        } else {
            Some(HBITMAP(h.0))
        }
    }
}

pub unsafe fn draw_hbitmap_fit(dc: HDC, hbmp: HBITMAP, dst_x: i32, dst_y: i32, dst_w: i32, dst_h: i32) {
    let mem = CreateCompatibleDC(dc);
    if mem.0.is_null() {
        return;
    }
    let old = windows::Win32::Graphics::Gdi::SelectObject(mem, hbmp);
    let mut bm = windows::Win32::Graphics::Gdi::BITMAP::default();
    let sz = windows::Win32::Graphics::Gdi::GetObjectW(
        hbmp,
        std::mem::size_of::<windows::Win32::Graphics::Gdi::BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut _),
    );
    if sz > 0 && bm.bmWidth > 0 && bm.bmHeight > 0 {
        if bm.bmWidth == dst_w && bm.bmHeight == dst_h {
            let _ = BitBlt(dc, dst_x, dst_y, dst_w, dst_h, mem, 0, 0, SRCCOPY);
        } else {
            let _ = windows::Win32::Graphics::Gdi::SetStretchBltMode(
                dc,
                windows::Win32::Graphics::Gdi::HALFTONE,
            );
            let _ = windows::Win32::Graphics::Gdi::StretchBlt(
                dc,
                dst_x,
                dst_y,
                dst_w,
                dst_h,
                mem,
                0,
                0,
                bm.bmWidth,
                bm.bmHeight,
                SRCCOPY,
            );
        }
    }
    windows::Win32::Graphics::Gdi::SelectObject(mem, old);
    let _ = DeleteDC(mem);
}

/// Lightweight BGRA frame for opt-in in-window video preview (software decode only, zero GPU contention).
pub struct PreviewFrame {
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

pub struct InWindowPreview {
    stop_flag: Arc<AtomicBool>,
    frame: Arc<Mutex<Option<PreviewFrame>>>,
    thread: Option<JoinHandle<()>>,
    pub running: bool,
}

impl InWindowPreview {
    pub fn new() -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(true)),
            frame: Arc::new(Mutex::new(None)),
            thread: None,
            running: false,
        }
    }

    pub fn start(
        &mut self,
        path: String,
        trim_start: f64,
        trim_end: Option<f64>,
        on_frame: impl Fn() + Send + 'static,
    ) {
        self.stop();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flag = Arc::clone(&stop);
        let frame_arc = Arc::clone(&self.frame);
        self.running = true;

        self.thread = Some(thread::spawn(move || {
            let Ok(cpath) = CString::new(path.as_str()) else {
                return;
            };
            let mut err = [0i8; 256];
            let dec = unsafe {
                lw_ff_open(
                    cpath.as_ptr(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    None,
                    None,
                    0, // software preview only so wallpaper NVDEC stays free
                    err.as_mut_ptr(),
                    err.len() as i32,
                )
            };
            if dec.is_null() {
                return;
            }
            if trim_start > 0.05 {
                unsafe {
                    let _ = lw_ff_seek(dec, trim_start);
                }
            }
            let mut origin = Instant::now();
            let mut origin_pts = trim_start;
            let mut first = true;

            while !stop.load(Ordering::Relaxed) {
                let mut raw: LwDecodedFrameRaw = unsafe { std::mem::zeroed() };
                let r = unsafe { lw_ff_next_frame(dec, &mut raw) };
                let hit_end = trim_end.map(|e| raw.pts_sec >= e).unwrap_or(false);
                if r == LW_ERR_EOF || hit_end {
                    unsafe {
                        let _ = lw_ff_seek(dec, trim_start);
                    }
                    first = true;
                    continue;
                }
                if r != LW_ERR_NONE || raw.format != LW_FMT_CPU_BGRA || raw.cpu_data.is_null() {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                if first {
                    origin = Instant::now();
                    origin_pts = raw.pts_sec;
                    first = false;
                } else {
                    let delta = (raw.pts_sec - origin_pts).max(0.0);
                    let target = origin + Duration::from_secs_f64(delta);
                    let now = Instant::now();
                    if target > now {
                        let wait = target.duration_since(now);
                        if wait > Duration::from_millis(2) {
                            thread::sleep(wait.min(Duration::from_millis(50)));
                        }
                    }
                }
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let row_bytes = (raw.width * 4) as usize;
                let h = raw.height as usize;
                let stride = raw.cpu_stride as usize;
                let mut buf = vec![0u8; row_bytes * h];
                unsafe {
                    for y in 0..h {
                        std::ptr::copy_nonoverlapping(
                            raw.cpu_data.add(y * stride),
                            buf.as_mut_ptr().add(y * row_bytes),
                            row_bytes,
                        );
                    }
                }
                *frame_arc.lock() = Some(PreviewFrame {
                    width: raw.width,
                    height: raw.height,
                    bgra: buf,
                });
                on_frame();
            }

            unsafe { lw_ff_close(dec) };
        }));
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.running = false;
        if let Some(j) = self.thread.take() {
            let _ = j.join();
        }
    }

    /// Stops preview decoding and frees any cached BGRA frame buffer (used when UI closes).
    pub fn release(&mut self) {
        self.stop();
        *self.frame.lock() = None;
    }

    pub fn draw_latest(&self, dc: HDC, x: i32, y: i32, w: i32, h: i32) -> bool {
        let guard = self.frame.lock();
        let Some(ref f) = *guard else {
            return false;
        };
        if f.width <= 0 || f.height <= 0 || f.bgra.is_empty() {
            return false;
        }
        // Compute aspect-fit rectangle inside (x,y,w,h).
        let src_ar = f.width as f32 / f.height as f32;
        let dst_ar = w as f32 / h.max(1) as f32;
        let (dw, dh) = if dst_ar > src_ar {
            ((h as f32 * src_ar) as i32, h)
        } else {
            (w, (w as f32 / src_ar) as i32)
        };
        let dx = x + (w - dw) / 2;
        let dy = y + (h - dh) / 2;
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: f.width,
                biHeight: -f.height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::SetStretchBltMode(
                dc,
                windows::Win32::Graphics::Gdi::COLORONCOLOR,
            );
            StretchDIBits(
                dc,
                dx,
                dy,
                dw,
                dh,
                0,
                0,
                f.width,
                f.height,
                Some(f.bgra.as_ptr() as *const _),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
        true
    }
}

impl Drop for InWindowPreview {
    fn drop(&mut self) {
        self.stop();
    }
}
