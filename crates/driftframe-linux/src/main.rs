//! Driftframe Linux controller (KDE Plasma 6 on Wayland).
//!
//! Architecture:
//! - Reuses `driftframe-core` for settings, recents, path validation, playback policy,
//!   and the loopback-only `/api/v1/*` REST API with Bearer auth.
//! - Pairs with the native KDE Plasma 6 wallpaper plugin (`linux/plasma6-plugin`,
//!   package ID `io.github.driftframe.wallpaper`) so playback runs inside Plasma's
//!   own containment layer behind desktop icons (never a fake bottommost window).
//! - Uses opt-in XDG autostart (`~/.config/autostart/driftframe.desktop`).
//! - Monitors `org.freedesktop.login1` via `gdbus` for real session lock/unlock/sleep.
//! - Explicitly reports the Wayland limitation: unprivileged clients cannot globally
//!   read arbitrary foreground window state without compositor-specific protocols;
//!   GNOME, X11, and other Wayland compositors are marked untested/unsupported.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("driftframe-linux must be built on Linux (KDE Plasma 6 on Wayland).");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod linux {
    use driftframe_core::api::{ApiAction, ApiBackend, ApiServer, StatusSnapshot};
    use driftframe_core::config::{
        load_config, load_or_create_api_token, save_config, AppConfig, FitMode,
    };
    use driftframe_core::paths::validate_local_video_path;
    use driftframe_core::policy::{
        compute_effective_pause, evaluate_unload_action, ForegroundState, PausePolicyInputs,
        UnloadAction, IDLE_UNLOAD_DELAY_MS,
    };
    use driftframe_core::types::{
        ConversionStatus, LaunchAnimationStatus, PlaybackMetrics, ProbeInfo,
    };
    use parking_lot::Mutex;
    use std::io::{BufRead, BufReader};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    fn autostart_desktop_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("autostart").join("driftframe.desktop"))
    }

    fn is_xdg_autostart_enabled() -> bool {
        autostart_desktop_path()
            .map(|p| p.is_file())
            .unwrap_or(false)
    }

    fn set_xdg_autostart(enabled: bool) -> Result<(), String> {
        let path = autostart_desktop_path()
            .ok_or_else(|| "Could not determine XDG config directory.".to_string())?;
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("Failed to locate executable: {e}"))?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create autostart directory: {e}"))?;
            }
            let entry = format!(
                "[Desktop Entry]\n\
Type=Application\n\
Name=Driftframe\n\
Comment=Native live video wallpaper controller\n\
Exec=\"{}\" --quiet\n\
Terminal=false\n\
X-KDE-AutostartPhase=2\n",
                exe.display()
            );
            std::fs::write(&path, entry)
                .map_err(|e| format!("Failed to write XDG autostart file: {e}"))?;
        } else if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| format!("Failed to remove XDG autostart file: {e}"))?;
        }
        Ok(())
    }

    fn process_rss_mb() -> f64 {
        let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
            return 0.0;
        };
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(kb_str) = rest.split_whitespace().next() {
                    if let Ok(kb) = kb_str.parse::<f64>() {
                        return kb / 1024.0;
                    }
                }
            }
        }
        0.0
    }

    fn probe_with_ffprobe(path: &str) -> ProbeInfo {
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
        let out = Command::new("ffprobe")
            .arg("-v")
            .arg("quiet")
            .arg("-protocol_whitelist")
            .arg("file")
            .arg("-print_format")
            .arg("json")
            .arg("-show_format")
            .arg("-show_streams")
            .arg("-select_streams")
            .arg("v:0")
            .arg(&clean)
            .output();
        let Ok(out) = out else {
            return ProbeInfo {
                path: clean,
                ok: false,
                error: Some("ffprobe not found; install ffmpeg.".to_string()),
                ..Default::default()
            };
        };
        if !out.status.success() {
            return ProbeInfo {
                path: clean,
                ok: false,
                error: Some("Video file could not be probed (corrupt or unsupported).".to_string()),
                ..Default::default()
            };
        }
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
            return ProbeInfo {
                path: clean,
                ok: false,
                error: Some("Failed to parse ffprobe JSON.".to_string()),
                ..Default::default()
            };
        };
        let Some(st) = val.get("streams").and_then(|s| s.get(0)) else {
            return ProbeInfo {
                path: clean,
                ok: false,
                error: Some("No readable video stream found.".to_string()),
                ..Default::default()
            };
        };
        let width = st.get("width").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let height = st.get("height").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let codec = st
            .get("codec_name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let pix_fmt = st
            .get("pix_fmt")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let fps = st
            .get("avg_frame_rate")
            .or_else(|| st.get("r_frame_rate"))
            .and_then(|v| v.as_str())
            .and_then(|r| {
                let (n, d) = r.split_once('/')?;
                let num = n.parse::<f64>().ok()?;
                let den = d.parse::<f64>().ok()?;
                if den > 0.0 && num > 0.0 {
                    Some(num / den)
                } else {
                    None
                }
            })
            .unwrap_or(30.0);
        let duration_sec = val
            .get("format")
            .and_then(|f| f.get("duration"))
            .and_then(|d| d.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);

        ProbeInfo {
            path: clean,
            ok: width > 0 && height > 0,
            error: if width > 0 && height > 0 {
                None
            } else {
                Some("Invalid video dimensions.".to_string())
            },
            container: val
                .get("format")
                .and_then(|f| f.get("format_name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            codec,
            pix_fmt,
            width,
            height,
            fps,
            duration_sec,
            hw_supported_d3d11: false,
            ..Default::default()
        }
    }

    fn pick_video_file() -> Option<String> {
        // Use KDE's native kdialog first; fall back to zenity (no shell invocation).
        let out = Command::new("kdialog")
            .arg("--getopenfilename")
            .arg(std::env::var("HOME").unwrap_or_else(|_| ".".to_string()))
            .arg("*.mp4 *.mkv *.webm *.mov *.avi |Video Files")
            .output()
            .or_else(|_| {
                Command::new("zenity")
                    .arg("--file-selection")
                    .arg("--title=Choose Driftframe Wallpaper")
                    .output()
            })
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    struct State {
        config: AppConfig,
        manual_paused: bool,
        locked_or_sleeping: bool,
        fg_state: ForegroundState,
        unloaded: bool,
        unload_count: u64,
        last_unload_reason: Option<String>,
        pause_since: Option<Instant>,
        api_bind: String,
        stop: bool,
        last_probe: Option<ProbeInfo>,
    }

    struct Core {
        st: Mutex<State>,
    }

    impl Core {
        fn sync_unload_state(&self) {
            let mut s = self.st.lock();
            let (paused, reason) = compute_effective_pause(PausePolicyInputs {
                pause_when_app_in_front: s.config.pause_when_app_in_front,
                pause_on_lock_or_sleep: s.config.pause_on_lock_or_sleep,
                manual_paused: s.manual_paused,
                locked_or_sleeping: s.locked_or_sleeping,
                fullscreen_in_front: false,
                fg_state: &s.fg_state,
            });
            match evaluate_unload_action(paused, reason.as_deref(), false) {
                UnloadAction::Cancel => {
                    s.pause_since = None;
                    s.unloaded = false;
                }
                UnloadAction::UnloadNow(why) => {
                    if !s.unloaded {
                        s.unload_count += 1;
                    }
                    s.unloaded = s.config.video_path.is_some();
                    s.last_unload_reason = Some(why);
                    s.pause_since = None;
                }
                UnloadAction::ArmDelayed => {
                    let since = s.pause_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_millis(IDLE_UNLOAD_DELAY_MS as u64)
                        && !s.unloaded
                    {
                        s.unloaded = s.config.video_path.is_some();
                        s.unload_count += 1;
                        s.last_unload_reason = Some("out_of_focus_10s".to_string());
                    }
                }
            }
        }

        fn snapshot(&self) -> StatusSnapshot {
            self.sync_unload_state();
            let s = self.st.lock();
            let (paused, reason) = compute_effective_pause(PausePolicyInputs {
                pause_when_app_in_front: s.config.pause_when_app_in_front,
                pause_on_lock_or_sleep: s.config.pause_on_lock_or_sleep,
                manual_paused: s.manual_paused,
                locked_or_sleeping: s.locked_or_sleeping,
                fullscreen_in_front: false,
                fg_state: &s.fg_state,
            });
            let rss = process_rss_mb();
            let (sw, sh, sfps, sdur, scodec) = s
                .last_probe
                .as_ref()
                .map(|p| (p.width, p.height, p.fps, p.duration_sec, p.codec.clone()))
                .unwrap_or((0, 0, 0.0, 0.0, String::new()));

            StatusSnapshot {
                app: "Driftframe",
                version: "v1",
                attach_mode: "kde_plasma6_wayland_plugin".to_string(),
                attached: true,
                attach_error: None,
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
                    active: s.config.video_path.is_some(),
                    playing: s.config.video_path.is_some() && !paused,
                    paused,
                    pause_reason: reason,
                    file_path: s.config.video_path.clone(),
                    decoder_name: if scodec.is_empty() {
                        "qt6-multimedia".to_string()
                    } else {
                        format!("{scodec} (qt6-multimedia/hw-auto)")
                    },
                    hw_accel: true,
                    source_width: sw,
                    source_height: sh,
                    source_fps: sfps,
                    duration_sec: sdur,
                    unloaded: s.unloaded,
                    unload_count: s.unload_count,
                    last_unload_reason: s.last_unload_reason.clone(),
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
            probe_with_ffprobe(path)
        }
        fn execute(&self, action: ApiAction) -> Result<StatusSnapshot, (u16, String)> {
            match action {
                ApiAction::SelectWallpaper {
                    path,
                    trim_start,
                    trim_end,
                    fit_mode,
                } => {
                    let info = probe_with_ffprobe(&path);
                    if !info.ok {
                        return Err((
                            400,
                            info.error
                                .unwrap_or_else(|| "Unsupported video file.".to_string()),
                        ));
                    }
                    let mut s = self.0.st.lock();
                    s.config.video_path = Some(info.path.clone());
                    if let Some(ts) = trim_start {
                        s.config.trim_start_sec = ts.max(0.0);
                    }
                    if let Some(te) = trim_end {
                        s.config.trim_end_sec = te;
                    }
                    if let Some(fm) = fit_mode {
                        s.config.fit_mode = fm;
                    }
                    s.config.upsert_recent(
                        info.path.clone(),
                        info.width,
                        info.height,
                        info.fps,
                        info.duration_sec,
                        info.codec.clone(),
                        None,
                    );
                    s.last_probe = Some(info);
                    s.unloaded = false;
                    s.pause_since = None;
                    let _ = save_config(&s.config);
                }
                ApiAction::SetPlayback { action } => {
                    let mut s = self.0.st.lock();
                    match action.as_str() {
                        "pause" => {
                            s.manual_paused = true;
                            s.config.paused = true;
                            let _ = save_config(&s.config);
                        }
                        "resume" => {
                            s.manual_paused = false;
                            s.config.paused = false;
                            s.pause_since = None;
                            s.unloaded = false;
                            let _ = save_config(&s.config);
                        }
                        "toggle" => {
                            s.manual_paused = !s.manual_paused;
                            s.config.paused = s.manual_paused;
                            let _ = save_config(&s.config);
                        }
                        "stop" => {
                            s.config.video_path = None;
                            s.unloaded = false;
                            let _ = save_config(&s.config);
                        }
                        _ => return Err((400, "Invalid action".to_string())),
                    }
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
                        set_xdg_autostart(en).map_err(|e| (500, e))?;
                    }
                    let mut s = self.0.st.lock();
                    if let Some(fm) = fit_mode {
                        s.config.fit_mode = fm;
                    }
                    if let Some(ts) = trim_start_sec {
                        s.config.trim_start_sec = ts.max(0.0);
                    }
                    if let Some(te) = trim_end_sec {
                        s.config.trim_end_sec = te;
                    }
                    if let Some(p) = pause_when_app_in_front {
                        s.config.pause_when_app_in_front = p;
                    }
                    if let Some(p) = pause_on_lock_or_sleep {
                        s.config.pause_on_lock_or_sleep = p;
                    }
                    if let Some(sw) = start_with_windows {
                        s.config.start_with_windows = sw;
                    }
                    s.config.sanitize();
                    let _ = save_config(&s.config);
                }
                ApiAction::ClearHistory => {
                    let mut s = self.0.st.lock();
                    s.config.clear_recent_history();
                    let _ = save_config(&s.config);
                }
                ApiAction::StartConversion { .. } | ApiAction::CancelConversion => {
                    return Err((
                        501,
                        "Compatible-copy conversion is not yet wired on Linux; use H.264/HEVC MP4.".to_string(),
                    ));
                }
            }
            Ok(self.0.snapshot())
        }
    }

    fn spawn_logind_monitor(core: Arc<Core>, running: Arc<AtomicBool>) {
        thread::spawn(move || {
            let child = Command::new("gdbus")
                .arg("monitor")
                .arg("--system")
                .arg("--dest")
                .arg("org.freedesktop.login1")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            let Ok(mut child) = child else {
                return;
            };
            if let Some(stdout) = child.stdout.take() {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    if !running.load(Ordering::Relaxed) {
                        break;
                    }
                    if line.contains("PrepareForSleep") {
                        let sleeping = line.contains("true");
                        core.st.lock().locked_or_sleeping = sleeping;
                        core.sync_unload_state();
                    } else if line.contains("Lock ()") || line.contains("LockedHint': <true>") {
                        core.st.lock().locked_or_sleeping = true;
                        core.sync_unload_state();
                    } else if line.contains("Unlock ()") || line.contains("LockedHint': <false>") {
                        core.st.lock().locked_or_sleeping = false;
                        core.sync_unload_state();
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        });
    }

    pub fn run() {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--pick") {
            if let Some(p) = pick_video_file() {
                println!("{p}");
                return;
            }
            std::process::exit(1);
        }
        if args.iter().any(|a| a == "--set-login") {
            let on = args.iter().any(|a| a == "on" || a == "true");
            match set_xdg_autostart(on) {
                Ok(()) => return,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }

        let quiet = args.iter().any(|a| a == "--quiet");
        let mut cfg = load_config();
        cfg.start_with_windows = is_xdg_autostart_enabled();
        let port = cfg.api_port;
        let last_probe = cfg
            .video_path
            .as_deref()
            .filter(|p| Path::new(p).is_file())
            .map(probe_with_ffprobe);

        let core = Arc::new(Core {
            st: Mutex::new(State {
                manual_paused: cfg.paused,
                locked_or_sleeping: false,
                fg_state: ForegroundState::Desktop,
                unloaded: false,
                unload_count: 0,
                last_unload_reason: None,
                pause_since: None,
                api_bind: format!("127.0.0.1:{port}"),
                stop: false,
                last_probe,
                config: cfg,
            }),
        });

        let tok = load_or_create_api_token().expect("create API token");
        let api = ApiServer::start(port, tok, Arc::new(Backend(Arc::clone(&core))))
            .expect("start loopback REST API");
        core.st.lock().api_bind = api.bind_addr().to_string();

        if !quiet {
            eprintln!("Driftframe Linux controller listening on http://{}", api.bind_addr());
            eprintln!("Note: On Wayland, global foreground app detection requires a compositor protocol (KWin scripting / org_kde_plasma_window_management). Session lock/sleep is monitored via systemd-logind.");
        }

        let running = Arc::new(AtomicBool::new(true));
        spawn_logind_monitor(Arc::clone(&core), Arc::clone(&running));

        while !core.st.lock().stop {
            core.sync_unload_state();
            thread::sleep(Duration::from_millis(500));
        }
        running.store(false, Ordering::SeqCst);
    }
}

#[cfg(target_os = "linux")]
fn main() {
    linux::run();
}
