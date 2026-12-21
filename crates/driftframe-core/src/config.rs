use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_API_PORT: u16 = 47831;
pub const MAX_RECENT_ITEMS: usize = 30;

#[cfg(target_os = "windows")]
pub const DATA_DIR_NAME: &str = "LiveWallpaper";
#[cfg(target_os = "macos")]
pub const DATA_DIR_NAME: &str = "Driftframe";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub const DATA_DIR_NAME: &str = "driftframe";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FitMode {
    Fit,
    Fill,
}

impl Default for FitMode {
    fn default() -> Self {
        FitMode::Fill
    }
}

impl FitMode {
    pub fn toggle(self) -> Self {
        match self {
            FitMode::Fit => FitMode::Fill,
            FitMode::Fill => FitMode::Fit,
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            FitMode::Fit => "Fit",
            FitMode::Fill => "Fill",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentItem {
    pub path: String,
    pub file_name: String,
    pub width: i32,
    pub height: i32,
    pub fps: f64,
    pub duration_sec: f64,
    pub codec: String,
    pub thumbnail_path: Option<String>,
    pub last_used_unix: u64,
}

impl RecentItem {
    pub fn short_resolution(&self) -> String {
        if self.width >= 3840 || self.height >= 2160 {
            "4K".to_string()
        } else if self.width >= 2560 || self.height >= 1440 {
            "1440p".to_string()
        } else if self.width >= 1920 || self.height >= 1080 {
            "1080p".to_string()
        } else if self.width >= 1280 || self.height >= 720 {
            "720p".to_string()
        } else if self.width > 0 && self.height > 0 {
            format!("{}x{}", self.width, self.height)
        } else {
            "Unknown".to_string()
        }
    }

    pub fn summary_meta(&self) -> String {
        let fps = if (self.fps - self.fps.round()).abs() < 0.05 {
            format!("{:.0} fps", self.fps.round())
        } else {
            format!("{:.2} fps", self.fps)
        };
        format!("{} · {fps}", self.short_resolution())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub video_path: Option<String>,
    /// Optional cached converted path used for playback without modifying `video_path`.
    pub cached_playback_path: Option<String>,
    pub fit_mode: FitMode,
    pub trim_start_sec: f64,
    pub trim_end_sec: Option<f64>,
    pub paused: bool,
    /// Default On: pause wallpaper decoding whenever another regular app or Driftframe UI is foreground.
    pub pause_when_app_in_front: bool,
    /// Default On: pause on session lock or sleep.
    pub pause_on_lock_or_sleep: bool,
    /// Default Off: reversible login startup (--quiet). Field name kept for Windows JSON compatibility.
    pub start_with_windows: bool,
    pub muted: bool,
    pub api_port: u16,
    /// Optional monitor identifier (None = primary monitor).
    pub monitor: Option<String>,
    /// Local recent history list (metadata + cached thumbnail paths).
    pub recent: Vec<RecentItem>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            video_path: None,
            cached_playback_path: None,
            fit_mode: FitMode::Fill,
            trim_start_sec: 0.0,
            trim_end_sec: None,
            paused: false,
            pause_when_app_in_front: true,
            pause_on_lock_or_sleep: true,
            start_with_windows: false,
            muted: true,
            api_port: DEFAULT_API_PORT,
            monitor: None,
            recent: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn effective_playback_path(&self) -> Option<&str> {
        if let Some(ref c) = self.cached_playback_path {
            if Path::new(c).is_file() {
                return Some(c.as_str());
            }
        }
        self.video_path.as_deref()
    }

    pub fn sanitize(&mut self) {
        if !self.trim_start_sec.is_finite() || self.trim_start_sec < 0.0 {
            self.trim_start_sec = 0.0;
        }
        if let Some(end) = self.trim_end_sec {
            if !end.is_finite() || end <= self.trim_start_sec + 0.1 {
                self.trim_end_sec = None;
            }
        }
        self.muted = true;
        if self.api_port == 0 {
            self.api_port = DEFAULT_API_PORT;
        }
        if self.recent.len() > MAX_RECENT_ITEMS {
            self.recent.truncate(MAX_RECENT_ITEMS);
        }
    }

    pub fn upsert_recent(
        &mut self,
        path: String,
        width: i32,
        height: i32,
        fps: f64,
        duration_sec: f64,
        codec: String,
        thumbnail_path: Option<String>,
    ) {
        let file_name = Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.clone());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if cfg!(target_os = "windows") {
            self.recent.retain(|r| !r.path.eq_ignore_ascii_case(&path));
        } else {
            self.recent.retain(|r| r.path != path);
        }
        self.recent.insert(
            0,
            RecentItem {
                path,
                file_name,
                width,
                height,
                fps,
                duration_sec,
                codec,
                thumbnail_path,
                last_used_unix: now,
            },
        );
        if self.recent.len() > MAX_RECENT_ITEMS {
            self.recent.truncate(MAX_RECENT_ITEMS);
        }
    }

    pub fn clear_recent_history(&mut self) {
        self.recent.clear();
    }
}

pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        return base.join(DATA_DIR_NAME);
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(DATA_DIR_NAME);
        }
        return PathBuf::from(".").join(DATA_DIR_NAME);
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join(DATA_DIR_NAME);
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join(DATA_DIR_NAME);
        }
        PathBuf::from(".").join(DATA_DIR_NAME)
    }
}

pub fn cache_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Caches")
                .join(DATA_DIR_NAME);
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join(DATA_DIR_NAME);
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".cache").join(DATA_DIR_NAME);
        }
    }
    app_data_dir().join("cache")
}

pub fn thumbnail_dir() -> PathBuf {
    cache_dir().join("thumbnails")
}

pub fn config_path() -> PathBuf {
    app_data_dir().join("config.json")
}

pub fn token_path() -> PathBuf {
    app_data_dir().join("api_token")
}

pub fn load_config() -> AppConfig {
    let p = config_path();
    let Ok(text) = fs::read_to_string(&p) else {
        return AppConfig::default();
    };
    let mut cfg: AppConfig = serde_json::from_str(&text).unwrap_or_default();
    cfg.sanitize();
    cfg
}

pub fn save_config(cfg: &AppConfig) -> Result<(), String> {
    let dir = app_data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create app data directory: {e}"))?;
    let mut clean = cfg.clone();
    clean.sanitize();
    let json = serde_json::to_string_pretty(&clean)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    let p = config_path();
    let tmp = p.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("Failed to write temp config: {e}"))?;
    fs::rename(&tmp, &p).map_err(|e| format!("Failed to commit config: {e}"))?;
    Ok(())
}

pub fn load_or_create_api_token() -> Result<String, String> {
    let dir = app_data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create app data directory: {e}"))?;
    let p = token_path();
    if let Ok(existing) = fs::read_to_string(&p) {
        let trimmed = existing.trim();
        if trimmed.len() >= 32 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(trimmed.to_string());
        }
    }
    let mut bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut bytes);
    let token = hex::encode(bytes);
    fs::write(&p, &token).map_err(|e| format!("Failed to write API token: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
    }
    Ok(token)
}

/// Computes a stable short cache key for a source file path + size + mtime.
pub fn file_cache_key(source_path: &str) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let meta = fs::metadata(source_path)
        .map_err(|e| format!("Cannot stat source file for cache key: {e}"))?;
    let mut hasher = Sha256::new();
    if cfg!(target_os = "windows") {
        hasher.update(source_path.to_ascii_lowercase().as_bytes());
    } else {
        hasher.update(source_path.as_bytes());
    }
    hasher.update(meta.len().to_le_bytes());
    if let Ok(m) = meta.modified() {
        if let Ok(d) = m.duration_since(UNIX_EPOCH) {
            hasher.update(d.as_secs().to_le_bytes());
        }
    }
    let digest = hex::encode(hasher.finalize());
    Ok(digest[..16].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_fixes_invalid_trim_and_forces_muted() {
        let mut cfg = AppConfig::default();
        cfg.trim_start_sec = -5.0;
        cfg.trim_end_sec = Some(0.05);
        cfg.muted = false;
        cfg.api_port = 0;
        cfg.sanitize();
        assert_eq!(cfg.trim_start_sec, 0.0);
        assert_eq!(cfg.trim_end_sec, None);
        assert!(cfg.muted);
        assert_eq!(cfg.api_port, DEFAULT_API_PORT);
    }

    #[test]
    fn recent_items_bounded_and_deduplicated() {
        let mut cfg = AppConfig::default();
        for i in 0..(MAX_RECENT_ITEMS + 5) {
            cfg.upsert_recent(
                format!("/videos/clip_{i}.mp4"),
                3840,
                2160,
                60.0,
                10.0,
                "h264".to_string(),
                None,
            );
        }
        assert_eq!(cfg.recent.len(), MAX_RECENT_ITEMS);
        assert_eq!(cfg.recent[0].short_resolution(), "4K");
        assert_eq!(cfg.recent[0].summary_meta(), "4K · 60 fps");
    }
}
