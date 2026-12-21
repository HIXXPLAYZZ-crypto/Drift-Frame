//! OS-specific adapter traits and runtime capability reporting for Driftframe.
//!
//! Each target platform implements these adapters in its native crate:
//! - Windows: `LiveWallpaper` (Win32 / D3D11 / FFmpeg d3d11va / HKCU Run)
//! - macOS:   `driftframe-macos` (AppKit / AVFoundation + VideoToolbox / SMAppService)
//! - Linux:   `driftframe-linux` (KDE Plasma 6 Wayland plugin / QtMultimedia / XDG autostart)

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::config::FitMode;
use crate::policy::ForegroundState;
use crate::types::{PlaybackMetrics, ProbeInfo};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformCapabilities {
    pub os: String,
    pub desktop_backend: String,
    pub supports_desktop_attachment: bool,
    pub supports_hw_decode: bool,
    pub can_detect_foreground_app: bool,
    pub can_detect_lock_sleep: bool,
    pub can_detect_partial_exposure: bool,
    pub login_startup_method: String,
    pub notes: Vec<String>,
}

pub trait DesktopAttachment: Send {
    fn attach(&mut self, monitor: Option<&str>) -> Result<String, String>;
    fn detach(&mut self);
}

pub trait ForegroundDetector: Send {
    fn current_state(&self) -> ForegroundState;
    fn is_fullscreen_in_front(&self) -> bool;
}

pub trait LoginStartup: Send + Sync {
    fn is_enabled(&self) -> bool;
    fn set_enabled(&self, enabled: bool) -> Result<(), String>;
}

pub trait FilePicker: Send + Sync {
    fn pick_video_file(&self) -> Option<PathBuf>;
}

pub trait MediaProber: Send + Sync {
    fn probe(&self, path: &str) -> ProbeInfo;
}

pub trait PlaybackBackend: Send {
    fn load(&mut self, path: &str, trim_start: f64, trim_end: Option<f64>, fit_mode: FitMode);
    fn set_fit_mode(&mut self, fit_mode: FitMode);
    fn set_trim(&mut self, trim_start: f64, trim_end: Option<f64>);
    fn set_paused(&mut self, paused: bool, reason: Option<String>);
    fn release_memory(&mut self, reason: &str);
    fn stop(&mut self);
    fn metrics(&self) -> PlaybackMetrics;
}
