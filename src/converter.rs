use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use crate::config::cache_dir;

const CREATE_NO_WINDOW: u32 = 0x08000000;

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

pub struct ConverterHandle {
    status: Arc<Mutex<ConversionStatus>>,
    cancel_flag: Arc<AtomicBool>,
    child_pid: Arc<Mutex<Option<u32>>>,
}

impl ConverterHandle {
    pub fn new() -> Self {
        Self {
            status: Arc::new(Mutex::new(ConversionStatus::default())),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            child_pid: Arc::new(Mutex::new(None)),
        }
    }

    pub fn snapshot(&self) -> ConversionStatus {
        self.status.lock().clone()
    }

    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.child_pid.lock() {
            // Terminate ffmpeg child process gracefully without shell invocation.
            unsafe {
                use windows::Win32::Foundation::CloseHandle;
                use windows::Win32::System::Threading::{
                    OpenProcess, TerminateProcess, PROCESS_TERMINATE,
                };
                if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                    let _ = TerminateProcess(h, 1);
                    let _ = CloseHandle(h);
                }
            }
        }
    }

    pub fn start(
        &self,
        source_path: String,
        duration_sec: f64,
        on_done: Option<Box<dyn FnOnce(Result<String, String>) + Send>>,
    ) -> Result<String, String> {
        {
            let st = self.status.lock();
            if st.running {
                return Err("A conversion is already running.".to_string());
            }
        }

        let ffmpeg = locate_ffmpeg_exe()
            .ok_or_else(|| "Bundled ffmpeg.exe not found next to LiveWallpaper.exe.".to_string())?;
        let out_dir = cache_dir();
        std::fs::create_dir_all(&out_dir)
            .map_err(|e| format!("Failed to create cache directory: {e}"))?;

        let out_path = cached_output_path(&out_dir, &source_path)?;
        let tmp_path = out_path.with_extension("mp4.part");

        self.cancel_flag.store(false, Ordering::SeqCst);
        {
            let mut st = self.status.lock();
            *st = ConversionStatus {
                running: true,
                progress: 0.0,
                encoder: "probing".to_string(),
                source_path: Some(source_path.clone()),
                output_path: Some(out_path.to_string_lossy().to_string()),
                error: None,
                cancelled: false,
                completed: false,
            };
        }

        let status = Arc::clone(&self.status);
        let cancel_flag = Arc::clone(&self.cancel_flag);
        let child_pid = Arc::clone(&self.child_pid);
        let out_str = out_path.to_string_lossy().to_string();
        let ret_out = out_str.clone();

        thread::spawn(move || {
            let encoders: &[(&str, &[&str])] = &[
                (
                    "h264_nvenc",
                    &[
                        "-c:v",
                        "h264_nvenc",
                        "-preset",
                        "p4",
                        "-cq",
                        "20",
                        "-pix_fmt",
                        "yuv420p",
                    ],
                ),
                (
                    "h264_mf",
                    &["-c:v", "h264_mf", "-b:v", "20M", "-pix_fmt", "yuv420p"],
                ),
                (
                    "libopenh264",
                    &[
                        "-c:v",
                        "libopenh264",
                        "-b:v",
                        "18M",
                        "-pix_fmt",
                        "yuv420p",
                    ],
                ),
            ];

            let mut last_err = String::from("No compatible encoder succeeded.");
            let mut succeeded = false;

            for (enc_name, enc_args) in encoders {
                if cancel_flag.load(Ordering::SeqCst) {
                    break;
                }
                {
                    let mut st = status.lock();
                    st.encoder = (*enc_name).to_string();
                    st.progress = 0.0;
                }
                let _ = std::fs::remove_file(&tmp_path);

                let mut cmd = Command::new(&ffmpeg);
                cmd.creation_flags(CREATE_NO_WINDOW)
                    .arg("-hide_banner")
                    .arg("-y")
                    .arg("-nostdin")
                    .arg("-protocol_whitelist")
                    .arg("file")
                    .arg("-i")
                    .arg(&source_path)
                    .arg("-map")
                    .arg("0:v:0")
                    .arg("-an")
                    .args(*enc_args)
                    .arg("-movflags")
                    .arg("+faststart")
                    .arg("-f")
                    .arg("mp4")
                    .arg("-progress")
                    .arg("pipe:1")
                    .arg("-nostats")
                    .arg(&tmp_path)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());

                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        last_err = format!("Failed to launch ffmpeg ({enc_name}): {e}");
                        continue;
                    }
                };
                *child_pid.lock() = Some(child.id());

                if let Some(stdout) = child.stdout.take() {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().map_while(Result::ok) {
                        if cancel_flag.load(Ordering::SeqCst) {
                            let _ = child.kill();
                            break;
                        }
                        if let Some(val) = line.strip_prefix("out_time_us=") {
                            if let Ok(us) = val.trim().parse::<f64>() {
                                if duration_sec > 0.1 {
                                    let pct = ((us / 1_000_000.0) / duration_sec * 100.0)
                                        .clamp(0.0, 99.5) as f32;
                                    status.lock().progress = pct;
                                }
                            }
                        } else if let Some(val) = line.strip_prefix("out_time_ms=") {
                            if let Ok(us) = val.trim().parse::<f64>() {
                                if duration_sec > 0.1 {
                                    let pct = ((us / 1_000_000.0) / duration_sec * 100.0)
                                        .clamp(0.0, 99.5) as f32;
                                    status.lock().progress = pct;
                                }
                            }
                        }
                    }
                }

                let exit = child.wait();
                *child_pid.lock() = None;

                if cancel_flag.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_file(&tmp_path);
                    break;
                }
                if matches!(exit, Ok(s) if s.success()) && tmp_path.is_file() {
                    if std::fs::rename(&tmp_path, &out_path).is_ok() {
                        succeeded = true;
                        break;
                    } else {
                        last_err = "Failed to finalize converted cache file.".to_string();
                    }
                } else {
                    last_err = format!("Encoder '{enc_name}' failed for this input.");
                    let _ = std::fs::remove_file(&tmp_path);
                }
            }

            let cancelled = cancel_flag.load(Ordering::SeqCst);
            let result = {
                let mut st = status.lock();
                st.running = false;
                if cancelled {
                    st.cancelled = true;
                    st.error = Some("Conversion cancelled.".to_string());
                    Err("Conversion cancelled.".to_string())
                } else if succeeded {
                    st.progress = 100.0;
                    st.completed = true;
                    st.error = None;
                    Ok(out_str)
                } else {
                    st.error = Some(last_err.clone());
                    Err(last_err)
                }
            };
            if let Some(cb) = on_done {
                cb(result);
            }
        });

        Ok(ret_out)
    }
}

pub fn locate_ffmpeg_exe() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join("ffmpeg.exe");
            if beside.is_file() {
                return Some(beside);
            }
        }
    }
    let dev = Path::new("third_party/ffmpeg/bin/ffmpeg.exe");
    if dev.is_file() {
        return Some(dev.to_path_buf());
    }
    None
}

fn cached_output_path(cache_dir: &Path, source_path: &str) -> Result<PathBuf, String> {
    let meta = std::fs::metadata(source_path)
        .map_err(|e| format!("Cannot stat source file for cache key: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(source_path.to_ascii_lowercase().as_bytes());
    hasher.update(meta.len().to_le_bytes());
    if let Ok(m) = meta.modified() {
        if let Ok(d) = m.duration_since(std::time::UNIX_EPOCH) {
            hasher.update(d.as_secs().to_le_bytes());
        }
    }
    let digest = hex::encode(hasher.finalize());
    Ok(cache_dir.join(format!("{}.mp4", &digest[..16])))
}
