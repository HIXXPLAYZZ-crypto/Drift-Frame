use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversionStatus {
    pub running: bool,
    pub progress: f32, // 0.0 ..= 100.0
    pub encoder: String,
    pub source_path: Option<String>,
    pub output_path: Option<String>,
    pub error: Option<String>,
    pub cancelled: bool,
    pub completed: bool,
}

impl Default for ConversionStatus {
    fn default() -> Self {
        Self {
            running: false,
            progress: 0.0,
            encoder: String::new(),
            source_path: None,
            output_path: None,
            error: None,
            cancelled: false,
            completed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchAnimationStatus {
    pub consumed: bool,
    pub played: bool,
    pub active: bool,
    pub timer_running: bool,
    pub skipped_reason: Option<String>,
    pub windows_animations_enabled: bool,
    pub duration_ms: u32,
    pub start_opacity: f64,
    pub start_offset_px: f64,
    pub current_opacity: f64,
    pub current_offset_px: f64,
    pub progress: f64,
    pub ticks: u64,
}

impl Default for LaunchAnimationStatus {
    fn default() -> Self {
        Self {
            consumed: false,
            played: false,
            active: false,
            timer_running: false,
            skipped_reason: None,
            windows_animations_enabled: true,
            duration_ms: 180,
            start_opacity: 0.88,
            start_offset_px: 6.0,
            current_opacity: 1.0,
            current_offset_px: 0.0,
            progress: 1.0,
            ticks: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackMetrics {
    pub active: bool,
    pub playing: bool,
    pub paused: bool,
    pub pause_reason: Option<String>,
    pub file_path: Option<String>,
    pub decoder_name: String,
    pub hw_accel: bool,
    pub gpu_adapter: String,
    pub source_width: i32,
    pub source_height: i32,
    pub source_fps: f64,
    pub presented_fps: f64,
    pub duration_sec: f64,
    pub position_sec: f64,
    pub total_frames: u64,
    pub decode_calls: u64,
    pub present_calls: u64,
    pub renderer_ticks: u64,
    pub active_renderers: u32,
    pub unloaded: bool,
    pub unload_count: u64,
    pub last_unload_reason: Option<String>,
    pub last_resume_ms: f64,
    pub queued_cmds: usize,
    pub dropped_frames: u64,
    pub failed_presents: u64,
    pub missed_presents: u64,
    pub steady_overruns: u64,
    pub decode_avg_ms: f64,
    pub decode_max_ms: f64,
    pub lock_wait_avg_ms: f64,
    pub lock_wait_max_ms: f64,
    pub present_avg_ms: f64,
    pub present_max_ms: f64,
    pub loop_boundary_avg_ms: f64,
    pub loop_boundary_max_ms: f64,
    pub resume_max_ms: f64,
    pub resume_count: u64,
    pub time_to_first_frame_ms: f64,
    pub last_resume_was_cold: bool,
    pub prebuffer_stale_dropped: u64,
    pub last_present_hr: Option<String>,
    pub loop_count: u64,
    pub last_loop_gap_ms: f64,
    pub worst_loop_gap_ms: f64,
    pub last_error: Option<String>,
}

impl Default for PlaybackMetrics {
    fn default() -> Self {
        Self {
            active: false,
            playing: false,
            paused: false,
            pause_reason: None,
            file_path: None,
            decoder_name: String::new(),
            hw_accel: false,
            gpu_adapter: String::new(),
            source_width: 0,
            source_height: 0,
            source_fps: 0.0,
            presented_fps: 0.0,
            duration_sec: 0.0,
            position_sec: 0.0,
            total_frames: 0,
            decode_calls: 0,
            present_calls: 0,
            renderer_ticks: 0,
            active_renderers: 0,
            unloaded: false,
            unload_count: 0,
            last_unload_reason: None,
            last_resume_ms: 0.0,
            queued_cmds: 0,
            dropped_frames: 0,
            failed_presents: 0,
            missed_presents: 0,
            steady_overruns: 0,
            decode_avg_ms: 0.0,
            decode_max_ms: 0.0,
            lock_wait_avg_ms: 0.0,
            lock_wait_max_ms: 0.0,
            present_avg_ms: 0.0,
            present_max_ms: 0.0,
            loop_boundary_avg_ms: 0.0,
            loop_boundary_max_ms: 0.0,
            resume_max_ms: 0.0,
            resume_count: 0,
            time_to_first_frame_ms: 0.0,
            last_resume_was_cold: false,
            prebuffer_stale_dropped: 0,
            last_present_hr: None,
            loop_count: 0,
            last_loop_gap_ms: 0.0,
            worst_loop_gap_ms: 0.0,
            last_error: None,
        }
    }
}
