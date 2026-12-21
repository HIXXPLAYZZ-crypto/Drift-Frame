use serde::{Deserialize, Serialize};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_double, c_int, c_void};
use std::path::{Path, PathBuf};

pub const LW_ERR_NONE: c_int = 0;
pub const LW_ERR_ENCRYPTED: c_int = -4;
pub const LW_ERR_EOF: c_int = -6;

pub const LW_FMT_D3D11_NV12: c_int = 1;
pub const LW_FMT_D3D11_P010: c_int = 2;
pub const LW_FMT_CPU_BGRA: c_int = 3;

#[repr(C)]
pub struct LwProbeResultRaw {
    pub status: c_int,
    pub error: [c_char; 256],
    pub container: [c_char; 64],
    pub codec: [c_char; 64],
    pub codec_long: [c_char; 128],
    pub pix_fmt: [c_char; 64],
    pub width: c_int,
    pub height: c_int,
    pub bit_depth: c_int,
    pub rotation_deg: c_int,
    pub fps: c_double,
    pub r_fps: c_double,
    pub avg_fps: c_double,
    pub duration_sec: c_double,
    pub bit_rate: i64,
    pub has_audio: c_int,
    pub encrypted: c_int,
    pub hw_supported_d3d11: c_int,
    pub color_space: c_int,
    pub color_range: c_int,
}

#[repr(C)]
pub struct LwDecodedFrameRaw {
    pub format: c_int,
    pub width: c_int,
    pub height: c_int,
    pub color_space: c_int,
    pub color_range: c_int,
    pub rotation_deg: c_int,
    pub pts_sec: c_double,
    pub duration_sec: c_double,
    pub d3d11_texture: *mut c_void,
    pub d3d11_subresource: u32,
    pub cpu_data: *const u8,
    pub cpu_stride: c_int,
}

pub enum LwDecoderRaw {}

extern "C" {
    pub fn lw_ff_probe(path: *const c_char, out: *mut LwProbeResultRaw) -> c_int;
    pub fn lw_ff_open(
        path: *const c_char,
        d3d11_device: *mut c_void,
        d3d11_context: *mut c_void,
        lock_ctx: *mut c_void,
        lock_fn: Option<extern "C" fn(*mut c_void)>,
        unlock_fn: Option<extern "C" fn(*mut c_void)>,
        prefer_hw: c_int,
        err_buf: *mut c_char,
        err_len: c_int,
    ) -> *mut LwDecoderRaw;
    pub fn lw_ff_close(dec: *mut LwDecoderRaw);
    pub fn lw_ff_is_hw(dec: *const LwDecoderRaw) -> c_int;
    pub fn lw_ff_decoder_name(dec: *const LwDecoderRaw) -> *const c_char;
    pub fn lw_ff_width(dec: *const LwDecoderRaw) -> c_int;
    pub fn lw_ff_height(dec: *const LwDecoderRaw) -> c_int;
    pub fn lw_ff_fps(dec: *const LwDecoderRaw) -> c_double;
    pub fn lw_ff_duration(dec: *const LwDecoderRaw) -> c_double;
    pub fn lw_ff_seek(dec: *mut LwDecoderRaw, target_sec: c_double) -> c_int;
    pub fn lw_ff_next_frame(dec: *mut LwDecoderRaw, out: *mut LwDecodedFrameRaw) -> c_int;
    pub fn lw_ff_version_info() -> *const c_char;
}

pub fn ffmpeg_version() -> String {
    unsafe {
        let p = lw_ff_version_info();
        if p.is_null() {
            "unknown".to_string()
        } else {
            CStr::from_ptr(p).to_string_lossy().to_string()
        }
    }
}

fn cstr_buf(buf: &[c_char]) -> String {
    unsafe {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let bytes: &[u8] = std::slice::from_raw_parts(buf.as_ptr() as *const u8, len);
        String::from_utf8_lossy(bytes).to_string()
    }
}

/// Validates that a user/API-supplied path is a safe, existing local regular file.
/// Rejects remote/UNC/device paths, control characters, and missing files.
pub fn validate_local_video_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("File path is empty.".to_string());
    }
    if trimmed.len() > 1024 {
        return Err("File path exceeds maximum allowed length.".to_string());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("File path contains invalid control characters.".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("ftp://")
        || lower.starts_with("rtsp://")
        || lower.starts_with("\\\\.\\")
        || lower.starts_with("\\\\?\\unc\\")
    {
        return Err("Remote URLs and device paths are not permitted; choose a local file.".to_string());
    }
    if trimmed.starts_with("\\\\") && !trimmed.starts_with("\\\\?\\") {
        return Err("UNC network paths are not permitted; choose a local file.".to_string());
    }
    let p = Path::new(trimmed);
    if !p.exists() {
        return Err(format!("File does not exist: {trimmed}"));
    }
    let canon = std::fs::canonicalize(p)
        .map_err(|e| format!("Failed to resolve path '{trimmed}': {e}"))?;
    let meta = std::fs::metadata(&canon)
        .map_err(|e| format!("Failed to inspect file '{trimmed}': {e}"))?;
    if !meta.is_file() {
        return Err("Selected path is not a regular file.".to_string());
    }
    if meta.len() == 0 {
        return Err("File is empty (0 bytes).".to_string());
    }
    // Strip verbatim prefix `\\?\` when passing to FFmpeg/display strings.
    let s = canon.to_string_lossy().to_string();
    if let Some(stripped) = s.strip_prefix("\\\\?\\") {
        if stripped.starts_with("UNC\\") || stripped.starts_with("unc\\") {
            return Err("Network UNC paths are not permitted.".to_string());
        }
        Ok(PathBuf::from(stripped))
    } else {
        Ok(canon)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub path: String,
    pub ok: bool,
    pub error: Option<String>,
    pub container: String,
    pub codec: String,
    pub codec_long: String,
    pub pix_fmt: String,
    pub width: i32,
    pub height: i32,
    pub bit_depth: i32,
    pub rotation_deg: i32,
    pub fps: f64,
    pub duration_sec: f64,
    pub bit_rate: i64,
    pub has_audio: bool,
    pub encrypted: bool,
    pub hw_supported_d3d11: bool,
    pub needs_conversion_recommended: bool,
    pub conversion_reason: Option<String>,
}

pub fn probe_video_file(path: &str) -> ProbeInfo {
    let clean = match validate_local_video_path(path) {
        Ok(p) => p,
        Err(e) => {
            return ProbeInfo {
                path: path.to_string(),
                ok: false,
                error: Some(e),
                container: String::new(),
                codec: String::new(),
                codec_long: String::new(),
                pix_fmt: String::new(),
                width: 0,
                height: 0,
                bit_depth: 0,
                rotation_deg: 0,
                fps: 0.0,
                duration_sec: 0.0,
                bit_rate: 0,
                has_audio: false,
                encrypted: false,
                hw_supported_d3d11: false,
                needs_conversion_recommended: false,
                conversion_reason: None,
            };
        }
    };

    let clean_str = clean.to_string_lossy().to_string();
    let c_path = match CString::new(clean_str.as_str()) {
        Ok(c) => c,
        Err(_) => {
            return ProbeInfo {
                path: clean_str,
                ok: false,
                error: Some("Path contains an interior NUL byte.".to_string()),
                container: String::new(),
                codec: String::new(),
                codec_long: String::new(),
                pix_fmt: String::new(),
                width: 0,
                height: 0,
                bit_depth: 0,
                rotation_deg: 0,
                fps: 0.0,
                duration_sec: 0.0,
                bit_rate: 0,
                has_audio: false,
                encrypted: false,
                hw_supported_d3d11: false,
                needs_conversion_recommended: false,
                conversion_reason: None,
            };
        }
    };

    let mut raw: LwProbeResultRaw = unsafe { std::mem::zeroed() };
    let status = unsafe { lw_ff_probe(c_path.as_ptr(), &mut raw) };
    let err_str = cstr_buf(&raw.error);
    let container = cstr_buf(&raw.container);
    let codec = cstr_buf(&raw.codec);
    let codec_long = cstr_buf(&raw.codec_long);
    let pix_fmt = cstr_buf(&raw.pix_fmt);

    let mut rec = false;
    let mut rec_reason = None;
    if status == LW_ERR_NONE {
        let is_4k_or_more = raw.width * raw.height >= 3840 * 2000;
        let is_hw_pixfmt = matches!(
            pix_fmt.as_str(),
            "yuv420p" | "nv12" | "yuvj420p" | "yuv420p10le" | "p010le"
        );
        if raw.hw_supported_d3d11 == 0 {
            rec = true;
            rec_reason = Some(format!(
                "Codec '{codec}' has no D3D11 hardware decode path; converting to H.264 MP4 is recommended for smooth playback."
            ));
        } else if !is_hw_pixfmt && is_4k_or_more {
            rec = true;
            rec_reason = Some(format!(
                "Pixel format '{pix_fmt}' at {}x{} may force software decode; converting to 8-bit NV12 H.264 MP4 is recommended.",
                raw.width, raw.height
            ));
        } else if raw.bit_depth > 10 {
            rec = true;
            rec_reason = Some(format!(
                "{}-bit video is not supported by standard hardware decode; converting to compatible H.264 MP4 is recommended.",
                raw.bit_depth
            ));
        }
    }

    ProbeInfo {
        path: clean_str,
        ok: status == LW_ERR_NONE,
        error: if status == LW_ERR_NONE {
            None
        } else {
            Some(if err_str.is_empty() {
                "File could not be decoded as a valid video.".to_string()
            } else {
                err_str
            })
        },
        container,
        codec,
        codec_long,
        pix_fmt,
        width: raw.width,
        height: raw.height,
        bit_depth: raw.bit_depth,
        rotation_deg: raw.rotation_deg,
        fps: raw.fps,
        duration_sec: raw.duration_sec,
        bit_rate: raw.bit_rate,
        has_audio: raw.has_audio != 0,
        encrypted: raw.encrypted != 0 || status == LW_ERR_ENCRYPTED,
        hw_supported_d3d11: raw.hw_supported_d3d11 != 0,
        needs_conversion_recommended: rec,
        conversion_reason: rec_reason,
    }
}
