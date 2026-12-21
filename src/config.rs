use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DATA_DIR_NAME: &str = "LiveWallpaper";
pub const DEFAULT_API_PORT: u16 = 47831;
pub const MAX_RECENT_ITEMS: usize = 30;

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
    /// Optional cached converted path used for playback without modifying video_path.
    pub cached_playback_path: Option<String>,
    pub fit_mode: FitMode,
    pub trim_start_sec: f64,
    pub trim_end_sec: Option<f64>,
    pub paused: bool,
    /// Default On: pause wallpaper decoding whenever any regular app / File Explorer / Driftframe UI is foreground.
    pub pause_when_app_in_front: bool,
    /// Default On: pause on Windows lock or sleep.
    pub pause_on_lock_or_sleep: bool,
    /// Default Off: reversible HKCU sign-in startup (--quiet).
    pub start_with_windows: bool,
    pub muted: bool,
    pub api_port: u16,
    /// Optional monitor device name (None = primary monitor).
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
        self.recent.retain(|r| !r.path.eq_ignore_ascii_case(&path));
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
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(DATA_DIR_NAME)
}

pub fn cache_dir() -> PathBuf {
    app_data_dir().join("cache")
}

pub fn thumbnail_dir() -> PathBuf {
    app_data_dir().join("thumbnails")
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
    Ok(token)
}
