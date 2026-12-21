//! Minimal loopback-only versioned REST API (`/api/v1/*`).
//!
//! Security properties:
//! - Binds strictly to `127.0.0.1:<port>` (never `0.0.0.0`, never LAN).
//! - Requires per-user CSPRNG Bearer token (`Authorization: Bearer <token>`) on
//!   all mutating endpoints (`POST`, `PATCH`, `PUT`, `DELETE`).
//! - Constant-time token comparison.
//! - Rejects any request carrying a non-loopback / foreign `Origin` header (`403`).
//! - Never sets wildcard CORS headers (`Access-Control-Allow-Origin: *`).
//! - Validates all file paths (no remote URLs, UNC paths, device paths, or control chars).
//! - Strict header/body size caps and socket read/write timeouts.
//! - Control-only: never streams video bytes over HTTP.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::config::{AppConfig, FitMode};
use crate::paths::validate_local_video_path;
use crate::policy::ForegroundTransition;
use crate::types::{ConversionStatus, LaunchAnimationStatus, PlaybackMetrics, ProbeInfo};

const MAX_HEADER_BYTES: usize = 8192;
const MAX_BODY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct StatusSnapshot {
    pub app: &'static str,
    pub version: &'static str,
    pub attach_mode: String,
    pub attached: bool,
    pub attach_error: Option<String>,
    pub missing_file: bool,
    pub foreground_state: String,
    pub manual_paused: bool,
    pub config: AppConfig,
    pub playback: PlaybackMetrics,
    pub conversion: ConversionStatus,
    pub api_bind: String,
    pub memory_mb: f64,
    pub private_memory_mb: f64,
    pub launch_animation: LaunchAnimationStatus,
    pub fg_recheck_active: bool,
    pub fg_transitions: Vec<ForegroundTransition>,
}

pub enum ApiAction {
    SelectWallpaper {
        path: String,
        trim_start: Option<f64>,
        trim_end: Option<Option<f64>>,
        fit_mode: Option<FitMode>,
    },
    SetPlayback {
        action: String, // "pause" | "resume" | "toggle" | "stop"
    },
    UpdateSettings {
        fit_mode: Option<FitMode>,
        trim_start_sec: Option<f64>,
        trim_end_sec: Option<Option<f64>>,
        pause_when_app_in_front: Option<bool>,
        pause_on_lock_or_sleep: Option<bool>,
        start_with_windows: Option<bool>,
    },
    ClearHistory,
    StartConversion {
        path: Option<String>,
    },
    CancelConversion,
}

pub trait ApiBackend: Send + Sync + 'static {
    fn status(&self) -> StatusSnapshot;
    fn execute(&self, action: ApiAction) -> Result<StatusSnapshot, (u16, String)>;
    fn probe_file(&self, path: &str) -> ProbeInfo;
}

#[derive(Deserialize)]
struct WallpaperReq {
    path: String,
    trim_start_sec: Option<f64>,
    trim_end_sec: Option<Option<f64>>,
    fit_mode: Option<FitMode>,
}

#[derive(Deserialize)]
struct PlaybackReq {
    action: String,
}

#[derive(Deserialize)]
struct SettingsReq {
    fit_mode: Option<FitMode>,
    trim_start_sec: Option<f64>,
    trim_end_sec: Option<Option<f64>>,
    pause_when_app_in_front: Option<bool>,
    pause_on_lock_or_sleep: Option<bool>,
    start_with_windows: Option<bool>,
}

#[derive(Deserialize)]
struct ConvertReq {
    path: Option<String>,
}

#[derive(Deserialize)]
struct ProbeReq {
    path: String,
}

pub struct ApiServer {
    stop: Arc<AtomicBool>,
    bind_addr: String,
}

impl ApiServer {
    pub fn start(
        port: u16,
        token: String,
        backend: Arc<dyn ApiBackend>,
    ) -> Result<Self, String> {
        let addr = format!("127.0.0.1:{port}");
        let listener = TcpListener::bind(&addr)
            .map_err(|e| format!("Failed to bind REST API to {addr}: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| addr.clone());
        let _ = listener.set_nonblocking(true);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let addr_bg = local_addr.clone();

        thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        let tok = token.clone();
                        let be = Arc::clone(&backend);
                        let baddr = addr_bg.clone();
                        thread::spawn(move || {
                            handle_conn(stream, &tok, be.as_ref(), &baddr);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => {
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });

        Ok(Self {
            stop,
            bind_addr: local_addr,
        })
    }

    pub fn bind_addr(&self) -> &str {
        &self.bind_addr
    }
}

impl Drop for ApiServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn const_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn is_origin_allowed(origin: &str, bind_addr: &str) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    if o.is_empty() {
        return true;
    }
    // Only allow loopback self origin; reject all other browser origins (including "null").
    o == format!("http://{bind_addr}").to_ascii_lowercase()
}

fn write_json(stream: &mut TcpStream, status: u16, reason: &str, body: &Value) {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\n\
Content-Type: application/json; charset=utf-8\r\n\
Content-Length: {}\r\n\
Cache-Control: no-store\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\r\n",
        bytes.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.write_all(&bytes);
    let _ = stream.flush();
}

fn handle_conn(mut stream: TcpStream, token: &str, backend: &dyn ApiBackend, bind_addr: &str) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 || req_line.len() > MAX_HEADER_BYTES {
        return;
    }
    let parts: Vec<&str> = req_line.trim_end().split_whitespace().collect();
    if parts.len() < 2 {
        write_json(
            &mut stream,
            400,
            "Bad Request",
            &json!({"error": "Malformed request line"}),
        );
        return;
    }
    let method = parts[0].to_ascii_uppercase();
    let target = parts[1];
    let path = target.split('?').next().unwrap_or(target);

    let mut total_hdr = req_line.len();
    let mut content_len: usize = 0;
    let mut auth_header: Option<String> = None;
    let mut origin_header: Option<String> = None;
    let mut expect_continue = false;

    loop {
        let mut line = String::new();
        let n = match reader.read_line(&mut line) {
            Ok(n) => n,
            Err(_) => return,
        };
        if n == 0 {
            return;
        }
        total_hdr += n;
        if total_hdr > MAX_HEADER_BYTES {
            write_json(
                &mut stream,
                431,
                "Request Header Fields Too Large",
                &json!({"error": "Headers too large"}),
            );
            return;
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "content-length" => {
                    content_len = val.parse::<usize>().unwrap_or(MAX_BODY_BYTES + 1);
                }
                "authorization" => auth_header = Some(val.to_string()),
                "origin" => origin_header = Some(val.to_string()),
                "expect" => {
                    if val.eq_ignore_ascii_case("100-continue") {
                        expect_continue = true;
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(origin) = origin_header.as_deref() {
        if !is_origin_allowed(origin, bind_addr) {
            write_json(
                &mut stream,
                403,
                "Forbidden",
                &json!({"error": "Untrusted Origin header rejected"}),
            );
            return;
        }
    }

    if content_len > MAX_BODY_BYTES {
        write_json(
            &mut stream,
            413,
            "Payload Too Large",
            &json!({"error": "Request body exceeds 64 KB limit"}),
        );
        return;
    }

    if expect_continue && content_len > 0 {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.flush();
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        write_json(
            &mut stream,
            400,
            "Bad Request",
            &json!({"error": "Incomplete request body"}),
        );
        return;
    }

    let is_mutation = matches!(method.as_str(), "POST" | "PATCH" | "PUT" | "DELETE");
    if is_mutation {
        let provided = auth_header
            .as_deref()
            .and_then(|h| h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer ")))
            .map(str::trim)
            .unwrap_or("");
        if !const_time_eq(provided.as_bytes(), token.as_bytes()) {
            write_json(
                &mut stream,
                401,
                "Unauthorized",
                &json!({"error": "Missing or invalid Bearer token"}),
            );
            return;
        }
    }

    match (method.as_str(), path) {
        ("GET", "/api/v1/health") => {
            write_json(&mut stream, 200, "OK", &json!({"ok": true, "version": "v1"}));
        }
        ("GET", "/api/v1/status") => {
            let st = backend.status();
            write_json(
                &mut stream,
                200,
                "OK",
                &serde_json::to_value(st).unwrap_or(json!({})),
            );
        }
        ("GET", "/api/v1/settings") => {
            let st = backend.status();
            write_json(
                &mut stream,
                200,
                "OK",
                &serde_json::to_value(st.config).unwrap_or(json!({})),
            );
        }
        ("POST", "/api/v1/probe") => {
            let req: ProbeReq = match serde_json::from_slice(&body) {
                Ok(r) => r,
                Err(e) => {
                    write_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({"error": format!("Invalid JSON: {e}")}),
                    );
                    return;
                }
            };
            if let Err(e) = validate_local_video_path(&req.path) {
                write_json(&mut stream, 400, "Bad Request", &json!({"error": e}));
                return;
            }
            let info = backend.probe_file(&req.path);
            write_json(
                &mut stream,
                200,
                "OK",
                &serde_json::to_value(info).unwrap_or(json!({})),
            );
        }
        ("POST", "/api/v1/wallpaper") => {
            let req: WallpaperReq = match serde_json::from_slice(&body) {
                Ok(r) => r,
                Err(e) => {
                    write_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({"error": format!("Invalid JSON: {e}")}),
                    );
                    return;
                }
            };
            let clean = match validate_local_video_path(&req.path) {
                Ok(p) => p.to_string_lossy().to_string(),
                Err(e) => {
                    write_json(&mut stream, 400, "Bad Request", &json!({"error": e}));
                    return;
                }
            };
            if let Some(ts) = req.trim_start_sec {
                if !ts.is_finite() || ts < 0.0 {
                    write_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({"error": "Invalid trim_start_sec"}),
                    );
                    return;
                }
            }
            match backend.execute(ApiAction::SelectWallpaper {
                path: clean,
                trim_start: req.trim_start_sec,
                trim_end: req.trim_end_sec,
                fit_mode: req.fit_mode,
            }) {
                Ok(st) => write_json(
                    &mut stream,
                    200,
                    "OK",
                    &serde_json::to_value(st).unwrap_or(json!({})),
                ),
                Err((code, msg)) => {
                    write_json(&mut stream, code, "Error", &json!({"error": msg}))
                }
            }
        }
        ("POST", "/api/v1/playback") => {
            let req: PlaybackReq = match serde_json::from_slice(&body) {
                Ok(r) => r,
                Err(e) => {
                    write_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({"error": format!("Invalid JSON: {e}")}),
                    );
                    return;
                }
            };
            let act = req.action.trim().to_ascii_lowercase();
            if !matches!(act.as_str(), "pause" | "resume" | "toggle" | "stop") {
                write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({"error": "action must be one of: pause, resume, toggle, stop"}),
                );
                return;
            }
            match backend.execute(ApiAction::SetPlayback { action: act }) {
                Ok(st) => write_json(
                    &mut stream,
                    200,
                    "OK",
                    &serde_json::to_value(st).unwrap_or(json!({})),
                ),
                Err((code, msg)) => {
                    write_json(&mut stream, code, "Error", &json!({"error": msg}))
                }
            }
        }
        ("GET", "/api/v1/history") => {
            let st = backend.status();
            write_json(
                &mut stream,
                200,
                "OK",
                &serde_json::to_value(st.config.recent).unwrap_or(json!([])),
            );
        }
        ("POST", "/api/v1/history/clear") => match backend.execute(ApiAction::ClearHistory) {
            Ok(st) => write_json(
                &mut stream,
                200,
                "OK",
                &serde_json::to_value(st).unwrap_or(json!({})),
            ),
            Err((code, msg)) => write_json(&mut stream, code, "Error", &json!({"error": msg})),
        },
        ("PATCH", "/api/v1/settings") => {
            let req: SettingsReq = match serde_json::from_slice(&body) {
                Ok(r) => r,
                Err(e) => {
                    write_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({"error": format!("Invalid JSON: {e}")}),
                    );
                    return;
                }
            };
            if let Some(ts) = req.trim_start_sec {
                if !ts.is_finite() || ts < 0.0 {
                    write_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({"error": "Invalid trim_start_sec"}),
                    );
                    return;
                }
            }
            match backend.execute(ApiAction::UpdateSettings {
                fit_mode: req.fit_mode,
                trim_start_sec: req.trim_start_sec,
                trim_end_sec: req.trim_end_sec,
                pause_when_app_in_front: req.pause_when_app_in_front,
                pause_on_lock_or_sleep: req.pause_on_lock_or_sleep,
                start_with_windows: req.start_with_windows,
            }) {
                Ok(st) => write_json(
                    &mut stream,
                    200,
                    "OK",
                    &serde_json::to_value(st).unwrap_or(json!({})),
                ),
                Err((code, msg)) => {
                    write_json(&mut stream, code, "Error", &json!({"error": msg}))
                }
            }
        }
        ("POST", "/api/v1/convert") => {
            let req: ConvertReq = if body.is_empty() {
                ConvertReq { path: None }
            } else {
                match serde_json::from_slice(&body) {
                    Ok(r) => r,
                    Err(e) => {
                        write_json(
                            &mut stream,
                            400,
                            "Bad Request",
                            &json!({"error": format!("Invalid JSON: {e}")}),
                        );
                        return;
                    }
                }
            };
            if let Some(ref p) = req.path {
                if let Err(e) = validate_local_video_path(p) {
                    write_json(&mut stream, 400, "Bad Request", &json!({"error": e}));
                    return;
                }
            }
            match backend.execute(ApiAction::StartConversion { path: req.path }) {
                Ok(st) => write_json(
                    &mut stream,
                    202,
                    "Accepted",
                    &serde_json::to_value(st).unwrap_or(json!({})),
                ),
                Err((code, msg)) => {
                    write_json(&mut stream, code, "Error", &json!({"error": msg}))
                }
            }
        }
        ("POST", "/api/v1/convert/cancel") => match backend.execute(ApiAction::CancelConversion) {
            Ok(st) => write_json(
                &mut stream,
                200,
                "OK",
                &serde_json::to_value(st).unwrap_or(json!({})),
            ),
            Err((code, msg)) => write_json(&mut stream, code, "Error", &json!({"error": msg})),
        },
        ("OPTIONS", _) => {
            write_json(
                &mut stream,
                403,
                "Forbidden",
                &json!({"error": "Cross-origin requests are not allowed"}),
            );
        }
        _ => {
            write_json(&mut stream, 404, "Not Found", &json!({"error": "Unknown endpoint"}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyBackend;
    impl ApiBackend for DummyBackend {
        fn status(&self) -> StatusSnapshot {
            StatusSnapshot {
                app: "Driftframe",
                version: "v1",
                attach_mode: "test".to_string(),
                attached: true,
                attach_error: None,
                missing_file: false,
                foreground_state: "desktop".to_string(),
                manual_paused: false,
                config: AppConfig::default(),
                playback: PlaybackMetrics::default(),
                conversion: ConversionStatus::default(),
                api_bind: "127.0.0.1:0".to_string(),
                memory_mb: 0.0,
                private_memory_mb: 0.0,
                launch_animation: LaunchAnimationStatus::default(),
                fg_recheck_active: false,
                fg_transitions: Vec::new(),
            }
        }
        fn execute(&self, _action: ApiAction) -> Result<StatusSnapshot, (u16, String)> {
            Ok(self.status())
        }
        fn probe_file(&self, path: &str) -> ProbeInfo {
            ProbeInfo {
                path: path.to_string(),
                ok: false,
                ..Default::default()
            }
        }
    }

    fn send_raw(addr: &str, req: &str) -> String {
        let mut s = TcpStream::connect(addr).expect("connect loopback");
        s.write_all(req.as_bytes()).expect("write");
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    #[test]
    fn loopback_auth_and_origin_enforcement() {
        let srv = ApiServer::start(0, "deadbeef".repeat(4), Arc::new(DummyBackend)).unwrap();
        let addr = srv.bind_addr().to_string();
        assert!(addr.starts_with("127.0.0.1:"));

        // Health works without token.
        let r1 = send_raw(&addr, "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(r1.starts_with("HTTP/1.1 200 OK"));

        // Mutation without token fails 401.
        let body = r#"{"action":"pause"}"#;
        let r2 = send_raw(
            &addr,
            &format!(
                "POST /api/v1/playback HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        assert!(r2.starts_with("HTTP/1.1 401 Unauthorized"));

        // Foreign Origin rejected 403.
        let r3 = send_raw(
            &addr,
            "GET /api/v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\n\r\n",
        );
        assert!(r3.starts_with("HTTP/1.1 403 Forbidden"));

        // Authorized mutation succeeds 200.
        let tok = "deadbeef".repeat(4);
        let r4 = send_raw(
            &addr,
            &format!(
                "POST /api/v1/playback HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {tok}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        assert!(r4.starts_with("HTTP/1.1 200 OK"));

        // Remote URL rejected 400.
        let bad_wp = r#"{"path":"https://example.com/v.mp4"}"#;
        let r5 = send_raw(
            &addr,
            &format!(
                "POST /api/v1/wallpaper HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {tok}\r\nContent-Length: {}\r\n\r\n{bad_wp}",
                bad_wp.len()
            ),
        );
        assert!(r5.starts_with("HTTP/1.1 400 Bad Request"));
    }
}
