//! Driftframe native macOS controller (Apple Silicon / macOS 13+).
//! Reuses `driftframe-core` for settings, recents, path validation, playback policy,
//! and the loopback-only `/api/v1/*` REST API.

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("driftframe-macos must be built on macOS (Apple Silicon / macOS 13+).");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
mod mac {
    use driftframe_core::api::{ApiAction, ApiBackend, ApiServer, StatusSnapshot};
    use driftframe_core::config::{load_config, load_or_create_api_token, save_config, AppConfig, FitMode};
    use driftframe_core::paths::validate_local_video_path;
    use driftframe_core::policy::{
        compute_effective_pause, evaluate_unload_action, ForegroundState, PausePolicyInputs,
        UnloadAction, IDLE_UNLOAD_DELAY_MS,
    };
    use driftframe_core::types::{ConversionStatus, LaunchAnimationStatus, PlaybackMetrics, ProbeInfo};
    use parking_lot::Mutex;
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int, c_void};
    use std::path::Path;
    use std::sync::Arc;

    #[repr(C)]
    struct DfMacProbeResult {
        ok: c_int,
        encrypted: c_int,
        width: c_int,
        height: c_int,
        rotation_deg: c_int,
        fps: f64,
        duration_sec: f64,
        hw_supported: c_int,
        codec: [c_char; 64],
        error: [c_char; 256],
    }

    #[repr(C)]
    struct DfMacMetrics {
        active: c_int,
        playing: c_int,
        paused: c_int,
        unloaded: c_int,
        hw_accel: c_int,
        source_width: c_int,
        source_height: c_int,
        source_fps: f64,
        duration_sec: f64,
        position_sec: f64,
        last_resume_ms: f64,
        loop_count: u64,
        dropped_frames: u64,
        decoder_name: [c_char; 64],
    }

    type DfEventCallback = extern "C" fn(*mut c_void, c_int, *const c_char);

    extern "C" {
        fn df_mac_init(cb: DfEventCallback, ctx: *mut c_void, quiet: c_int) -> c_int;
        fn df_mac_run_loop();
        fn df_mac_shutdown();
        fn df_mac_attach_desktop(monitor: *const c_char, err: *mut c_char, len: c_int) -> c_int;
        fn df_mac_detach_desktop();
        fn df_mac_probe(path: *const c_char, out: *mut DfMacProbeResult) -> c_int;
        fn df_mac_load_video(path: *const c_char, ts: f64, te: f64, fit_fill: c_int) -> c_int;
        fn df_mac_set_fit_mode(fit_fill: c_int);
        fn df_mac_set_paused(paused: c_int);
        fn df_mac_release_memory();
        fn df_mac_stop();
        fn df_mac_get_metrics(out: *mut DfMacMetrics);
        fn df_mac_schedule_unload_timer(delay_ms: u32);
        fn df_mac_cancel_unload_timer();
        fn df_mac_login_is_enabled() -> c_int;
        fn df_mac_login_set_enabled(enabled: c_int, err: *mut c_char, len: c_int) -> c_int;
        fn df_mac_pick_video_file(out: *mut c_char, len: c_int) -> c_int;
        fn df_mac_show_ui(
            status: *const c_char,
            video: *const c_char,
            paused: c_int,
            fit_fill: c_int,
            pause_app: c_int,
            pause_lock: c_int,
            login_on: c_int,
        );
        fn df_mac_update_status(status: *const c_char, paused: c_int);
        fn df_mac_process_rss_mb() -> f64;
    }

    const DF_EV_FG_DESKTOP: c_int = 1;
    const DF_EV_FG_SELF: c_int = 2;
    const DF_EV_FG_APP: c_int = 3;
    const DF_EV_LOCKED: c_int = 4;
    const DF_EV_UNLOCKED: c_int = 5;
    const DF_EV_SLEEP: c_int = 6;
    const DF_EV_WAKE: c_int = 7;
    const DF_EV_TRAY_OPEN: c_int = 10;
    const DF_EV_TRAY_TOGGLE_PAUSE: c_int = 11;
    const DF_EV_TRAY_QUIT: c_int = 12;
    const DF_EV_UI_CHOOSE_FILE: c_int = 14;
    const DF_EV_UI_TOGGLE_FIT: c_int = 15;
    const DF_EV_UI_TOGGLE_PAUSE_APP: c_int = 16;
    const DF_EV_UI_TOGGLE_PAUSE_LOCK: c_int = 17;
    const DF_EV_UI_TOGGLE_LOGIN: c_int = 18;
    const DF_EV_UI_CLEAR_HISTORY: c_int = 19;
    const DF_EV_UNLOAD_TIMER_FIRED: c_int = 20;

    fn cbuf(b: &[c_char]) -> String {
        unsafe { CStr::from_ptr(b.as_ptr()).to_string_lossy().to_string() }
    }

    fn probe_mac(path: &str) -> ProbeInfo {
        let clean = match validate_local_video_path(path) {
            Ok(p) => p.to_string_lossy().to_string(),
            Err(e) => {
                return ProbeInfo {
                    path: path.to_string(),
                    ok: false,
                    error: Some(e),
                    ..Default::default()
                }
            }
        };
        let Ok(cpath) = CString::new(clean.as_str()) else {
            return ProbeInfo {
                path: clean,
                ok: false,
                error: Some("Path contains NUL byte.".to_string()),
                ..Default::default()
            };
        };
        let mut raw: DfMacProbeResult = unsafe { std::mem::zeroed() };
        let rc = unsafe { df_mac_probe(cpath.as_ptr(), &mut raw) };
        ProbeInfo {
            path: clean,
            ok: rc == 0 && raw.ok != 0,
            error: if rc == 0 { None } else { Some(cbuf(&raw.error)) },
            container: "avfoundation".to_string(),
            codec: cbuf(&raw.codec),
            width: raw.width,
            height: raw.height,
            fps: raw.fps,
            duration_sec: raw.duration_sec,
            encrypted: raw.encrypted != 0,
            hw_supported_d3d11: raw.hw_supported != 0,
            ..Default::default()
        }
    }

    struct State {
        config: AppConfig,
        fg_state: ForegroundState,
        manual_paused: bool,
        locked_or_sleeping: bool,
        attached: bool,
        attach_error: Option<String>,
        api_bind: String,
    }

    struct Core {
        st: Mutex<State>,
    }

    impl Core {
        fn pause_tuple(&self) -> (bool, Option<String>) {
            let s = self.st.lock();
            compute_effective_pause(PausePolicyInputs {
                pause_when_app_in_front: s.config.pause_when_app_in_front,
                pause_on_lock_or_sleep: s.config.pause_on_lock_or_sleep,
                manual_paused: s.manual_paused,
                locked_or_sleeping: s.locked_or_sleeping,
                fullscreen_in_front: false,
                fg_state: &s.fg_state,
            })
        }

        fn apply_pause(&self) {
            let (paused, reason) = self.pause_tuple();
            unsafe { df_mac_set_paused(if paused { 1 } else { 0 }) };
            match evaluate_unload_action(paused, reason.as_deref(), false) {
                UnloadAction::Cancel => unsafe { df_mac_cancel_unload_timer() },
                UnloadAction::UnloadNow(_) => unsafe {
                    df_mac_cancel_unload_timer();
                    df_mac_release_memory();
                },
                UnloadAction::ArmDelayed => unsafe {
                    df_mac_schedule_unload_timer(IDLE_UNLOAD_DELAY_MS);
                },
            }
            let text = if paused {
                format!("Paused — {}", reason.unwrap_or_else(|| "idle".to_string()))
            } else {
                "Playing on desktop".to_string()
            };
            if let Ok(c) = CString::new(text) {
                unsafe { df_mac_update_status(c.as_ptr(), if paused { 1 } else { 0 }) };
            }
        }

        fn load_path(&self, path: String, ts: f64, te: Option<f64>, fm: FitMode) -> Result<(), String> {
            let info = probe_mac(&path);
            if !info.ok {
                return Err(info.error.unwrap_or_else(|| "Unsupported video.".to_string()));
            }
            {
                let mut s = self.st.lock();
                s.config.video_path = Some(info.path.clone());
                s.config.trim_start_sec = ts.max(0.0);
                s.config.trim_end_sec = te;
                s.config.fit_mode = fm;
                s.config.upsert_recent(
                    info.path.clone(),
                    info.width,
                    info.height,
                    info.fps,
                    info.duration_sec,
                    info.codec,
                    None,
                );
                let _ = save_config(&s.config);
            }
            let cpath = CString::new(info.path).map_err(|_| "Invalid path".to_string())?;
            let fit_fill = if matches!(fm, FitMode::Fill) { 1 } else { 0 };
            unsafe { df_mac_load_video(cpath.as_ptr(), ts.max(0.0), te.unwrap_or(0.0), fit_fill) };
            self.apply_pause();
            Ok(())
        }

        fn show_ui(&self) {
            let (paused, reason) = self.pause_tuple();
            let s = self.st.lock();
            let st_text = if paused {
                format!("Paused — {}", reason.unwrap_or_else(|| "idle".to_string()))
            } else {
                "Playing on desktop".to_string()
            };
            let vname = s
                .config
                .video_path
                .as_deref()
                .and_then(|p| Path::new(p).file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "No wallpaper applied".to_string());
            let cs = CString::new(st_text).unwrap_or_default();
            let cv = CString::new(vname).unwrap_or_default();
            let login_on = unsafe { df_mac_login_is_enabled() };
            unsafe {
                df_mac_show_ui(
                    cs.as_ptr(),
                    cv.as_ptr(),
                    if paused { 1 } else { 0 },
                    if matches!(s.config.fit_mode, FitMode::Fill) { 1 } else { 0 },
                    if s.config.pause_when_app_in_front { 1 } else { 0 },
                    if s.config.pause_on_lock_or_sleep { 1 } else { 0 },
                    login_on,
                );
            }
        }

        fn snapshot(&self) -> StatusSnapshot {
            let mut m: DfMacMetrics = unsafe { std::mem::zeroed() };
            unsafe { df_mac_get_metrics(&mut m) };
            let s = self.st.lock();
            let rss = unsafe { df_mac_process_rss_mb() };
            StatusSnapshot {
                app: "Driftframe",
                version: "v1",
                attach_mode: "nswindow_kcgdesktop".to_string(),
                attached: s.attached,
                attach_error: s.attach_error.clone(),
                missing_file: s
                    .config
                    .video_path
                    .as_deref()
                    .map(|p| !Path::new(p).is_file())
                    .unwrap_or(false),
                foreground_state: s.fg_state.label(),
                manual_paused: s.manual_paused,
                config: s.config.clone(),
                playback: PlaybackMetrics {
                    active: m.active != 0,
                    playing: m.playing != 0,
                    paused: m.paused != 0,
                    unloaded: m.unloaded != 0,
                    hw_accel: m.hw_accel != 0,
                    decoder_name: cbuf(&m.decoder_name),
                    source_width: m.source_width,
                    source_height: m.source_height,
                    source_fps: m.source_fps,
                    duration_sec: m.duration_sec,
                    position_sec: m.position_sec,
                    last_resume_ms: m.last_resume_ms,
                    loop_count: m.loop_count,
                    dropped_frames: m.dropped_frames,
                    ..Default::default()
                },
                conversion: ConversionStatus::default(),
                api_bind: s.api_bind.clone(),
                memory_mb: rss,
                private_memory_mb: rss,
                launch_animation: LaunchAnimationStatus::default(),
                fg_recheck_active: false,
                fg_transitions: Vec::new(),
            }
        }
    }

    struct Backend(Arc<Core>);
    impl ApiBackend for Backend {
        fn status(&self) -> StatusSnapshot {
            self.0.snapshot()
        }
        fn probe_file(&self, path: &str) -> ProbeInfo {
            probe_mac(path)
        }
        fn execute(&self, action: ApiAction) -> Result<StatusSnapshot, (u16, String)> {
            match action {
                ApiAction::SelectWallpaper {
                    path,
                    trim_start,
                    trim_end,
                    fit_mode,
                } => {
                    let (ts, te, fm) = {
                        let s = self.0.st.lock();
                        (
                            trim_start.unwrap_or(s.config.trim_start_sec),
                            trim_end.unwrap_or(s.config.trim_end_sec),
                            fit_mode.unwrap_or(s.config.fit_mode),
                        )
                    };
                    self.0.load_path(path, ts, te, fm).map_err(|e| (400, e))?;
                }
                ApiAction::SetPlayback { action } => {
                    match action.as_str() {
                        "pause" => {
                            let mut s = self.0.st.lock();
                            s.manual_paused = true;
                            s.config.paused = true;
                            let _ = save_config(&s.config);
                        }
                        "resume" => {
                            let mut s = self.0.st.lock();
                            s.manual_paused = false;
                            s.config.paused = false;
                            let _ = save_config(&s.config);
                        }
                        "toggle" => {
                            let mut s = self.0.st.lock();
                            s.manual_paused = !s.manual_paused;
                            s.config.paused = s.manual_paused;
                            let _ = save_config(&s.config);
                        }
                        "stop" => unsafe { df_mac_stop() },
                        _ => return Err((400, "Invalid action".to_string())),
                    }
                    self.0.apply_pause();
                }
                ApiAction::UpdateSettings {
                    fit_mode,
                    trim_start_sec,
                    trim_end_sec,
                    pause_when_app_in_front,
                    pause_on_lock_or_sleep,
                    start_with_windows,
                } => {
                    if let Some(en) = start_with_windows {
                        let mut err = [0i8; 256];
                        let rc = unsafe {
                            df_mac_login_set_enabled(if en { 1 } else { 0 }, err.as_mut_ptr(), 256)
                        };
                        if rc != 0 {
                            return Err((500, cbuf(&err)));
                        }
                    }
                    let fm_opt = {
                        let mut s = self.0.st.lock();
                        if let Some(fm) = fit_mode { s.config.fit_mode = fm; }
                        if let Some(ts) = trim_start_sec { s.config.trim_start_sec = ts.max(0.0); }
                        if let Some(te) = trim_end_sec { s.config.trim_end_sec = te; }
                        if let Some(p) = pause_when_app_in_front { s.config.pause_when_app_in_front = p; }
                        if let Some(p) = pause_on_lock_or_sleep { s.config.pause_on_lock_or_sleep = p; }
                        if let Some(sw) = start_with_windows { s.config.start_with_windows = sw; }
                        s.config.sanitize();
                        let _ = save_config(&s.config);
                        fit_mode
                    };
                    if let Some(fm) = fm_opt {
                        unsafe { df_mac_set_fit_mode(if matches!(fm, FitMode::Fill) { 1 } else { 0 }) };
                    }
                    self.0.apply_pause();
                }
                ApiAction::ClearHistory => {
                    let mut s = self.0.st.lock();
                    s.config.clear_recent_history();
                    let _ = save_config(&s.config);
                }
                ApiAction::StartConversion { .. } | ApiAction::CancelConversion => {
                    return Err((501, "Use AVFoundation-compatible H.264/HEVC MP4/MOV on macOS.".to_string()));
                }
            }
            Ok(self.0.snapshot())
        }
    }

    extern "C" fn on_event(ctx: *mut c_void, kind: c_int, detail: *const c_char) {
        if ctx.is_null() {
            return;
        }
        let core = unsafe { &*(ctx as *const Core) };
        let det = if detail.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(detail).to_string_lossy().to_string() }
        };
        match kind {
            DF_EV_FG_DESKTOP => {
                core.st.lock().fg_state = ForegroundState::Desktop;
                core.apply_pause();
            }
            DF_EV_FG_SELF => {
                core.st.lock().fg_state = ForegroundState::DriftframeUi;
                core.apply_pause();
            }
            DF_EV_FG_APP => {
                core.st.lock().fg_state = ForegroundState::AppInFront(det);
                core.apply_pause();
            }
            DF_EV_LOCKED | DF_EV_SLEEP => {
                core.st.lock().locked_or_sleeping = true;
                core.apply_pause();
            }
            DF_EV_UNLOCKED | DF_EV_WAKE => {
                core.st.lock().locked_or_sleeping = false;
                core.apply_pause();
            }
            DF_EV_UNLOAD_TIMER_FIRED => {
                let (p, _) = core.pause_tuple();
                if p {
                    unsafe { df_mac_release_memory() };
                }
            }
            DF_EV_TRAY_OPEN => core.show_ui(),
            DF_EV_TRAY_TOGGLE_PAUSE => {
                {
                    let mut s = core.st.lock();
                    s.manual_paused = !s.manual_paused;
                    s.config.paused = s.manual_paused;
                    let _ = save_config(&s.config);
                }
                core.apply_pause();
            }
            DF_EV_TRAY_QUIT => unsafe { df_mac_shutdown() },
            DF_EV_UI_CHOOSE_FILE => {
                let mut buf = [0i8; 2048];
                if unsafe { df_mac_pick_video_file(buf.as_mut_ptr(), 2048) } == 0 {
                    let chosen = cbuf(&buf);
                    let fm = core.st.lock().config.fit_mode;
                    let _ = core.load_path(chosen, 0.0, None, fm);
                    core.show_ui();
                }
            }
            DF_EV_UI_TOGGLE_FIT => {
                let fm = {
                    let mut s = core.st.lock();
                    s.config.fit_mode = s.config.fit_mode.toggle();
                    let _ = save_config(&s.config);
                    s.config.fit_mode
                };
                unsafe { df_mac_set_fit_mode(if matches!(fm, FitMode::Fill) { 1 } else { 0 }) };
                core.show_ui();
            }
            DF_EV_UI_TOGGLE_PAUSE_APP => {
                {
                    let mut s = core.st.lock();
                    s.config.pause_when_app_in_front = !s.config.pause_when_app_in_front;
                    let _ = save_config(&s.config);
                }
                core.apply_pause();
            }
            DF_EV_UI_TOGGLE_PAUSE_LOCK => {
                {
                    let mut s = core.st.lock();
                    s.config.pause_on_lock_or_sleep = !s.config.pause_on_lock_or_sleep;
                    let _ = save_config(&s.config);
                }
                core.apply_pause();
            }
            DF_EV_UI_TOGGLE_LOGIN => {
                let next = unsafe { df_mac_login_is_enabled() } == 0;
                let mut err = [0i8; 256];
                if unsafe { df_mac_login_set_enabled(if next { 1 } else { 0 }, err.as_mut_ptr(), 256) } == 0 {
                    let mut s = core.st.lock();
                    s.config.start_with_windows = next;
                    let _ = save_config(&s.config);
                }
                core.show_ui();
            }
            DF_EV_UI_CLEAR_HISTORY => {
                let mut s = core.st.lock();
                s.config.clear_recent_history();
                let _ = save_config(&s.config);
            }
            _ => {}
        }
    }

    pub fn run() {
        let args: Vec<String> = std::env::args().collect();
        let quiet = args.iter().any(|a| a == "--quiet");
        let mut cfg = load_config();
        let port = cfg.api_port;
        cfg.start_with_windows = unsafe { df_mac_login_is_enabled() } != 0;

        let core = Arc::new(Core {
            st: Mutex::new(State {
                manual_paused: cfg.paused,
                fg_state: if quiet {
                    ForegroundState::Desktop
                } else {
                    ForegroundState::DriftframeUi
                },
                locked_or_sleeping: false,
                attached: false,
                attach_error: None,
                api_bind: format!("127.0.0.1:{port}"),
                config: cfg,
            }),
        });

        let _api = load_or_create_api_token().ok().and_then(|tok| {
            ApiServer::start(port, tok, Arc::new(Backend(Arc::clone(&core)))).ok().map(|s| {
                core.st.lock().api_bind = s.bind_addr().to_string();
                s
            })
        });

        let core_ptr = Arc::as_ptr(&core) as *mut c_void;
        unsafe { df_mac_init(on_event, core_ptr, if quiet { 1 } else { 0 }) };

        let mut err = [0i8; 256];
        let rc = unsafe { df_mac_attach_desktop(std::ptr::null(), err.as_mut_ptr(), 256) };
        if rc == 0 {
            core.st.lock().attached = true;
            let (vp, ts, te, fm) = {
                let s = core.st.lock();
                (
                    s.config.effective_playback_path().map(str::to_string),
                    s.config.trim_start_sec,
                    s.config.trim_end_sec,
                    s.config.fit_mode,
                )
            };
            if let Some(p) = vp {
                let _ = core.load_path(p, ts, te, fm);
            }
        } else {
            core.st.lock().attach_error = Some(cbuf(&err));
        }

        unsafe {
            df_mac_run_loop();
            df_mac_detach_desktop();
        }
    }
}

#[cfg(target_os = "macos")]
fn main() {
    mac::run();
}
