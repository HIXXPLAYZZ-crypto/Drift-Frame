#![windows_subsystem = "windows"]

mod api;
mod config;
mod converter;
mod desktop;
mod foreground;
mod launch_anim;
mod probe;
mod renderer;
mod startup;
mod thumbnails;
mod tray;

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
    InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor, UpdateWindow, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, HBITMAP, HDC, HFONT, PAINTSTRUCT,
    PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetClientRect, GetMessageW, KillTimer, LoadCursorW, MessageBoxW, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SendMessageW, SetForegroundWindow,
    SetTimer, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, MB_ICONERROR,
    MB_OK, MSG, SW_HIDE, SW_RESTORE, SW_SHOW, WM_ACTIVATEAPP, WM_APP, WM_CLOSE, WM_CREATE,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_POWERBROADCAST,
    WM_SIZE, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_CAPTION, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_DISABLED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_POPUP, WS_SYSMENU,
};

use api::{ApiAction, ApiBackend, ApiServer, StatusSnapshot};
use driftframe_core::policy::{
    compute_effective_pause as policy_compute_effective_pause, evaluate_unload_action,
    ForegroundTransition, PausePolicyInputs, UnloadAction, FG_RECHECK_DELAYS_MS,
    IDLE_UNLOAD_DELAY_MS, MAX_FG_TRANSITIONS,
};
use config::{
    load_config, load_or_create_api_token, save_config, AppConfig, FitMode, RecentItem,
};
use converter::ConverterHandle;
use desktop::{
    attach_wallpaper_window, is_valid_window, refresh_wallpaper_bounds, restore_normal_desktop,
    DesktopAttachInfo,
};
use foreground::{
    classify_foreground_detailed, is_fullscreen_foreground, ForegroundMonitor, ForegroundState,
    WM_FOREGROUND_CHANGED,
};
use launch_anim::{
    blend_content_region, LaunchAnimationStatus, LaunchAnimator, TIMER_LAUNCH_ANIM_ID,
};
use probe::{probe_video_file, validate_local_video_path, ProbeInfo};
use renderer::{RenderCmd, RendererHandle};
use startup::{is_start_with_windows_enabled, set_start_with_windows};
use thumbnails::{
    clear_thumbnail_cache, draw_hbitmap_fit, generate_thumbnail, load_bmp_hbitmap, InWindowPreview,
};
use tray::{
    add_tray_icon, remove_tray_icon, show_tray_menu, update_tray_tip, ID_TRAY_OPEN, ID_TRAY_QUIT,
    ID_TRAY_TOGGLE_PAUSE, WM_TRAYICON,
};

const WM_API_SYNC: u32 = WM_APP + 20;
const WM_SHOW_UI: u32 = WM_APP + 21;
const WM_PREVIEW_FRAME: u32 = WM_APP + 22;
const TIMER_UI_REFRESH_ID: usize = 1;
const TIMER_RECOVER_ID: usize = 2;
const TIMER_MEM_RELEASE_ID: usize = 4;
const TIMER_FG_RECHECK_ID: usize = 5;
const MEM_RELEASE_DELAY_MS: u32 = IDLE_UNLOAD_DELAY_MS;
const MAX_THUMB_CACHE: usize = 24;
const WM_ARM_MEM_RELEASE: u32 = WM_APP + 26;
const WM_CANCEL_MEM_RELEASE: u32 = WM_APP + 27;
const WM_ARM_FG_RECHECK: u32 = WM_APP + 28;
const WM_CANCEL_FG_RECHECK: u32 = WM_APP + 29;

const PBT_APMSUSPEND: usize = 0x0004;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;

// Matte black / charcoal / white palette matching Driftframe reference image (RGB macro = 0x00BBGGRR)
const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

const C_BG: COLORREF = rgb(0x14, 0x14, 0x14);
const C_SURFACE: COLORREF = rgb(0x1B, 0x1B, 0x1B);
const C_CARD: COLORREF = rgb(0x1E, 0x1E, 0x1E);
const C_TAB_ACTIVE: COLORREF = rgb(0x2C, 0x2C, 0x2C);
const C_BTN: COLORREF = rgb(0x22, 0x22, 0x22);
const C_BORDER: COLORREF = rgb(0x36, 0x36, 0x36);
const C_BORDER_STRONG: COLORREF = rgb(0x52, 0x52, 0x52);
const C_DIVIDER: COLORREF = rgb(0x29, 0x29, 0x29);
const C_WHITE: COLORREF = rgb(0xF2, 0xF2, 0xF2);
const C_BLACK_TEXT: COLORREF = rgb(0x12, 0x12, 0x12);
const C_MUTED: COLORREF = rgb(0x9A, 0x9A, 0x9A);
const C_TRACK: COLORREF = rgb(0x40, 0x40, 0x40);
const C_BADGE: COLORREF = rgb(0x18, 0x18, 0x18);
const C_TOGGLE_OFF: COLORREF = rgb(0x32, 0x32, 0x32);
const C_MISSING_BG: COLORREF = rgb(0x18, 0x18, 0x18);
const C_ERR_TEXT: COLORREF = rgb(0xE0, 0x80, 0x80);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    NowPlaying,
    Recent,
    Settings,
}

#[derive(Debug, Clone)]
struct PendingPreview {
    path: String,
    probe: ProbeInfo,
    trim_start_sec: f64,
    trim_end_sec: Option<f64>,
    thumbnail_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitTarget {
    TabNowPlaying,
    TabRecent,
    TabSettings,
    ChooseVideo,
    PreviewPlayToggle,
    TrimStartHandle,
    TrimEndHandle,
    PauseResume,
    ApplyWallpaper,
    ConvertCopy,
    CancelConvert,
    RetryAttach,
    CopyDiagnostics,
    RecentRowBtn(usize),
    ClearHistory,
    TogglePauseApp,
    TogglePauseLock,
    ToggleStartWindows,
    ToggleFitFill,
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn fmt_mmss(sec: f64) -> String {
    let s = sec.max(0.0).round() as u64;
    format!("{:02}:{:02}", s / 60, s % 60)
}

fn process_memory_mb() -> f64 {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS::default();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb).is_ok() {
            pmc.WorkingSetSize as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

fn process_private_memory_mb() -> f64 {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            pmc.cb,
        )
        .is_ok()
        {
            pmc.PrivateUsage as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

fn file_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

fn pt_in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

#[repr(C)]
struct OsVersionInfoExW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
    w_service_pack_major: u16,
    w_service_pack_minor: u16,
    w_suite_mask: u16,
    w_product_type: u8,
    w_reserved: u8,
}

#[link(name = "ntdll")]
extern "system" {
    fn RtlGetVersion(lpVersionInformation: *mut OsVersionInfoExW) -> i32;
}

extern "system" {
    fn SetDllDirectoryW(lpPathName: *const u16) -> i32;
    fn OpenClipboard(hWndNewOwner: *mut std::ffi::c_void) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(uFormat: u32, hMem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CloseClipboard() -> i32;
    fn GlobalAlloc(uFlags: u32, dwBytes: usize) -> *mut std::ffi::c_void;
    fn GlobalLock(hMem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn GlobalUnlock(hMem: *mut std::ffi::c_void) -> i32;
}

/// Uses `RtlGetVersion` (not `GetVersionExW`, which lies on Win10/11) plus the
/// read-only `UBR` registry DWORD to report the true Windows build string.
fn windows_version_string() -> String {
    let mut info: OsVersionInfoExW = unsafe { std::mem::zeroed() };
    info.dw_os_version_info_size = std::mem::size_of::<OsVersionInfoExW>() as u32;
    let status = unsafe { RtlGetVersion(&mut info) };
    if status != 0 {
        return "unknown".to_string();
    }
    let ubr = read_windows_ubr();
    if let Some(u) = ubr {
        format!(
            "{}.{}.{}.{}",
            info.dw_major_version, info.dw_minor_version, info.dw_build_number, u
        )
    } else {
        format!(
            "{}.{}.{}",
            info.dw_major_version, info.dw_minor_version, info.dw_build_number
        )
    }
}

fn read_windows_ubr() -> Option<u32> {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_VALUE_TYPE,
    };
    let subkey = wide_null("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let val_name = wide_null("UBR");
    let mut hkey = HKEY::default();
    let ok = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if ok.is_err() {
        return None;
    }
    let mut data: u32 = 0;
    let mut len: u32 = std::mem::size_of::<u32>() as u32;
    let mut ty = REG_VALUE_TYPE(0);
    let q = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut ty),
            Some(&mut data as *mut _ as *mut u8),
            Some(&mut len),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if q.is_ok() {
        Some(data)
    } else {
        None
    }
}

fn apply_immersive_dark_mode(hwnd: HWND) {
    let dark: i32 = 1;
    unsafe {
        // Attr 20 works on Win10 20H1 (19041)+ and Win11; attr 19 covers Win10 1809-1909.
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        )
        .is_err()
        {
            let _ = DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(19),
                &dark as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
}

const REQUIRED_RUNTIME_FILES: &[&str] = &[
    "LiveWallpaper.exe",
    "ffmpeg.exe",
    "avcodec-62.dll",
    "avformat-62.dll",
    "avutil-60.dll",
    "swscale-9.dll",
    "swresample-6.dll",
    "avfilter-11.dll",
    "avdevice-62.dll",
];

fn check_runtime_deps() -> (bool, String, Vec<&'static str>) {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let mut missing = Vec::new();
    let mut detail = String::new();
    for &f in REQUIRED_RUNTIME_FILES {
        let present = exe_dir
            .as_ref()
            .map(|d| d.join(f).is_file())
            .unwrap_or(false);
        if !present {
            missing.push(f);
        }
        detail.push_str(&format!("  {f}: {}\n", if present { "ok" } else { "MISSING" }));
    }
    (missing.is_empty(), detail, missing)
}

fn extract_error_code(msg: &str) -> String {
    for tok in msg.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '=') {
        if tok.starts_with("E_") && tok.len() >= 4 {
            return tok.to_string();
        }
        if tok.starts_with("hr=0x") && tok.len() >= 7 {
            return tok.to_string();
        }
    }
    if let Some(pos) = msg.find("0x") {
        let end = msg[pos..]
            .find(|c: char| !c.is_ascii_hexdigit() && c != 'x' && c != 'X')
            .map(|o| pos + o)
            .unwrap_or(msg.len());
        if end - pos >= 4 {
            return format!("hr={}", &msg[pos..end]);
        }
    }
    "E_UNSPECIFIED".to_string()
}

#[derive(Debug, Clone)]
struct StartupStages {
    runtime_deps: String,
    video_probe: String,
    first_decoded_frame: String,
    desktop_attach: String,
    first_visible_frame: String,
    failed_stage: Option<String>,
    error_code: Option<String>,
}

impl Default for StartupStages {
    fn default() -> Self {
        Self {
            runtime_deps: "pending".to_string(),
            video_probe: "not_run".to_string(),
            first_decoded_frame: "not_run".to_string(),
            desktop_attach: "pending".to_string(),
            first_visible_frame: "not_run".to_string(),
            failed_stage: None,
            error_code: None,
        }
    }
}

/// Ensures Windows loads companion FFmpeg DLLs strictly from the install directory,
/// never from a stale PATH entry or another application's folder.
fn lock_dll_search_to_install_dir() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let wdir = wide_null(&dir.to_string_lossy());
            unsafe {
                let _ = SetDllDirectoryW(wdir.as_ptr());
            }
        }
    }
}

fn copy_text_to_clipboard(owner: HWND, text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    let wide = wide_null(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(owner.0 as *mut _) == 0 {
            return false;
        }
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        let dst = GlobalLock(hmem);
        if !dst.is_null() {
            std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, dst as *mut u8, byte_len);
            let _ = GlobalUnlock(hmem);
        }
        let ok = !SetClipboardData(CF_UNICODETEXT, hmem).is_null();
        let _ = CloseClipboard();
        ok
    }
}

struct SharedState {
    config: AppConfig,
    applied_probe: Option<ProbeInfo>,
    applied_thumb: Option<String>,
    pending: Option<PendingPreview>,
    attach_info: Option<DesktopAttachInfo>,
    attach_error: Option<String>,
    missing_file: bool,
    manual_paused: bool,
    locked_or_sleeping: bool,
    fg_state: ForegroundState,
    status_message: String,
    api_bind: String,
    recovery_attempts: u32,
    launch_anim: LaunchAnimationStatus,
    start_instant: Instant,
    fg_recheck_attempt: u8,
    fg_recheck_active: bool,
    fg_transitions: VecDeque<ForegroundTransition>,
    sw_fallback_used: bool,
    last_apply_error: Option<String>,
    diag_copied_until: Option<Instant>,
    startup_stages: StartupStages,
}

struct AppCore {
    state: Mutex<SharedState>,
    renderer: Mutex<Option<RendererHandle>>,
    converter: Arc<ConverterHandle>,
    ui_hwnd: Mutex<isize>,
    wp_hwnd: Mutex<isize>,
    taskbar_created_msg: u32,
}

impl AppCore {
    fn compute_effective_pause(&self) -> (bool, Option<String>) {
        let st = self.state.lock();
        policy_compute_effective_pause(PausePolicyInputs {
            pause_when_app_in_front: st.config.pause_when_app_in_front,
            pause_on_lock_or_sleep: st.config.pause_on_lock_or_sleep,
            manual_paused: st.manual_paused,
            locked_or_sleeping: st.locked_or_sleeping,
            fullscreen_in_front: false,
            fg_state: &st.fg_state,
        })
    }

    fn apply_pause_state(&self) {
        let (paused, reason) = self.compute_effective_pause();
        let hwnd = HWND(*self.ui_hwnd.lock() as *mut _);
        let is_locked = matches!(reason.as_deref(), Some("session_locked_or_asleep"));
        let is_fullscreen = if paused && !is_locked && !hwnd.0.is_null() {
            let st = self.state.lock();
            let check_fs = st.config.pause_when_app_in_front
                && matches!(st.fg_state, ForegroundState::AppInFront(_));
            drop(st);
            check_fs && is_fullscreen_foreground(hwnd)
        } else {
            false
        };
        let unload_action = evaluate_unload_action(paused, reason.as_deref(), is_fullscreen);

        if let Some(ref r) = *self.renderer.lock() {
            r.send(RenderCmd::SetPaused(paused, reason.clone()));
            if let UnloadAction::UnloadNow(ref why) = unload_action {
                r.send(RenderCmd::ReleaseMemory(why.clone()));
            }
        }

        if !hwnd.0.is_null() {
            unsafe {
                if is_locked || matches!(reason.as_deref(), Some("manual")) {
                    let _ = PostMessageW(hwnd, WM_CANCEL_FG_RECHECK, WPARAM(0), LPARAM(0));
                }
                match unload_action {
                    UnloadAction::Cancel | UnloadAction::UnloadNow(_) => {
                        let _ = PostMessageW(hwnd, WM_CANCEL_MEM_RELEASE, WPARAM(0), LPARAM(0));
                    }
                    UnloadAction::ArmDelayed => {
                        let _ = PostMessageW(hwnd, WM_ARM_MEM_RELEASE, WPARAM(0), LPARAM(0));
                    }
                }
            }
            let tip = if paused {
                "Driftframe (Paused)"
            } else {
                "Driftframe"
            };
            update_tray_tip(hwnd, tip);
        }
    }

    fn refresh_foreground_state(&self) {
        self.refresh_foreground_state_with_attempt(0);
    }

    fn refresh_foreground_state_with_attempt(&self, recheck_attempt: u8) {
        let ui = HWND(*self.ui_hwnd.lock() as *mut _);
        let cl = classify_foreground_detailed(ui);
        let new_fg = cl.state.clone();
        let (changed, skip_recheck, pause_reason) = {
            let mut st = self.state.lock();
            let changed = st.fg_state != new_fg;
            if changed {
                st.fg_state = new_fg.clone();
            }
            let skip_recheck = st.manual_paused
                || (st.config.pause_on_lock_or_sleep && st.locked_or_sleeping)
                || !st.config.pause_when_app_in_front;
            let pr = if st.config.pause_on_lock_or_sleep && st.locked_or_sleeping {
                Some("session_locked_or_asleep".to_string())
            } else if st.manual_paused {
                Some("manual".to_string())
            } else if st.config.pause_when_app_in_front {
                match &new_fg {
                    ForegroundState::Desktop => None,
                    ForegroundState::DriftframeUi => Some("driftframe_in_front".to_string()),
                    ForegroundState::AppInFront(c) => Some(format!("app_in_front:{c}")),
                }
            } else {
                None
            };
            let decision = match &new_fg {
                ForegroundState::Desktop => "desktop".to_string(),
                ForegroundState::DriftframeUi => "driftframe_ui".to_string(),
                ForegroundState::AppInFront(c) => format!("app_in_front:{c}"),
            };
            if changed || cl.transient || recheck_attempt > 0 {
                while st.fg_transitions.len() >= MAX_FG_TRANSITIONS {
                    st.fg_transitions.pop_front();
                }
                let t_ms = st.start_instant.elapsed().as_millis() as u64;
                st.fg_transitions.push_back(ForegroundTransition {
                    t_ms,
                    fg_hwnd: format!("0x{:X}", cl.fg_hwnd),
                    fg_class: cl.fg_class.clone(),
                    cloaked: cl.cloaked,
                    visible: cl.visible,
                    transient: cl.transient,
                    used_zorder_fallback: cl.used_zorder_fallback,
                    recheck_attempt,
                    decision,
                    pause_reason: pr.clone(),
                });
            }
            (changed, skip_recheck, pr)
        };
        let _ = pause_reason;

        if changed {
            self.apply_pause_state();
            if !ui.0.is_null() {
                unsafe {
                    let _ = PostMessageW(ui, WM_API_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        if !ui.0.is_null() {
            let max_tries = FG_RECHECK_DELAYS_MS.len() as u8;
            if cl.transient && !skip_recheck && recheck_attempt < max_tries {
                {
                    let mut st = self.state.lock();
                    st.fg_recheck_attempt = recheck_attempt;
                    st.fg_recheck_active = true;
                }
                unsafe {
                    let _ = PostMessageW(
                        ui,
                        WM_ARM_FG_RECHECK,
                        WPARAM(recheck_attempt as usize),
                        LPARAM(0),
                    );
                }
            } else {
                {
                    let mut st = self.state.lock();
                    st.fg_recheck_attempt = 0;
                    st.fg_recheck_active = false;
                }
                unsafe {
                    let _ = PostMessageW(ui, WM_CANCEL_FG_RECHECK, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    fn load_wallpaper_internal(
        &self,
        path: String,
        trim_start: f64,
        trim_end: Option<f64>,
        fit_mode: FitMode,
        persist_as_source: bool,
        reset_manual_pause: bool,
    ) -> Result<(), String> {
        // 1. Verify desktop attachment before claiming anything was applied.
        let (attached, attach_err_opt) = {
            let st = self.state.lock();
            (st.attach_info.is_some(), st.attach_error.clone())
        };
        if !attached {
            let err = attach_err_opt
                .unwrap_or_else(|| "Starting wallpaper engine — try Apply again in a moment.".to_string());
            let mut st = self.state.lock();
            st.last_apply_error = Some(err.clone());
            st.status_message = err.clone();
            st.startup_stages.desktop_attach = format!("failed ({})", extract_error_code(&err));
            st.startup_stages.failed_stage = Some("desktop_attach".to_string());
            st.startup_stages.error_code = Some(extract_error_code(&err));
            drop(st);
            self.write_startup_log();
            return Err(err);
        }

        // 2. Probe media contents first (never mutates previous applied wallpaper on failure).
        let info = probe_video_file(&path);
        if !info.ok {
            let err = info
                .error
                .clone()
                .unwrap_or_else(|| "Unsupported or corrupt video file.".to_string());
            let mut st = self.state.lock();
            st.last_apply_error = Some(err.clone());
            st.status_message = err.clone();
            st.startup_stages.video_probe = format!("failed ({})", extract_error_code(&err));
            st.startup_stages.failed_stage = Some("video_probe".to_string());
            st.startup_stages.error_code = Some(extract_error_code(&err));
            if persist_as_source && st.config.video_path.as_deref() == Some(path.as_str()) {
                st.missing_file = !Path::new(&path).is_file();
            }
            drop(st);
            self.write_startup_log();
            return Err(err);
        }
        {
            let mut st = self.state.lock();
            st.startup_stages.video_probe = format!(
                "ok ({} {}x{} @ {:.2} fps)",
                info.codec, info.width, info.height, info.fps
            );
        }

        let effective_end = trim_end.filter(|&e| {
            e.is_finite()
                && e > trim_start + 0.1
                && (info.duration_sec <= 0.1 || e <= info.duration_sec + 0.05)
        });

        // 3. Synchronously ask the renderer to open the decoder and decode frame 0.
        //    If this fails, the renderer keeps the previous wallpaper untouched.
        let load_res = {
            let r_guard = self.renderer.lock();
            let Some(ref r) = *r_guard else {
                let err = "E_RENDERER_MISSING: GPU playback engine is not ready — click Retry to reconnect.".to_string();
                let mut st = self.state.lock();
                st.last_apply_error = Some(err.clone());
                st.status_message = err.clone();
                st.startup_stages.first_decoded_frame = "failed (E_RENDERER_MISSING)".to_string();
                st.startup_stages.failed_stage = Some("first_decoded_frame".to_string());
                st.startup_stages.error_code = Some("E_RENDERER_MISSING".to_string());
                drop(st);
                self.write_startup_log();
                return Err(err);
            };
            r.load_sync(
                info.path.clone(),
                trim_start.max(0.0),
                effective_end,
                fit_mode,
                std::time::Duration::from_secs(6),
            )
        };

        let started = match load_res {
            Ok(ok) => ok,
            Err(err) => {
                let mut st = self.state.lock();
                st.last_apply_error = Some(err.clone());
                st.status_message = format!("Apply failed — previous wallpaper kept ({err})");
                st.startup_stages.first_decoded_frame =
                    format!("failed ({})", extract_error_code(&err));
                st.startup_stages.failed_stage = Some("first_decoded_frame".to_string());
                st.startup_stages.error_code = Some(extract_error_code(&err));
                drop(st);
                self.write_startup_log();
                return Err(err);
            }
        };

        let thumb = generate_thumbnail(&info.path, trim_start.max(0.25));

        {
            let mut st = self.state.lock();
            if persist_as_source {
                st.config.video_path = Some(info.path.clone());
                st.config.cached_playback_path = None;
                st.config.upsert_recent(
                    info.path.clone(),
                    info.width,
                    info.height,
                    info.fps,
                    info.duration_sec,
                    info.codec.clone(),
                    thumb.clone(),
                );
            }
            st.config.trim_start_sec = trim_start.max(0.0);
            st.config.trim_end_sec = effective_end;
            st.config.fit_mode = fit_mode;
            if reset_manual_pause {
                st.config.paused = false;
                st.manual_paused = false;
            }
            st.missing_file = false;
            st.applied_probe = Some(info.clone());
            st.applied_thumb = thumb;
            st.pending = None;
            st.last_apply_error = None;
            st.sw_fallback_used = !started.hw_accel;
            st.startup_stages.first_decoded_frame = if started.hw_accel {
                format!("ok (hw: {})", started.decoder_name)
            } else {
                format!("ok (sw_fallback: {})", started.decoder_name)
            };
            st.startup_stages.failed_stage = None;
            st.startup_stages.error_code = None;
            st.status_message = if !started.hw_accel {
                format!(
                    "Applied {} (software decode fallback)",
                    file_name_of(&info.path)
                )
            } else {
                format!("Applied {}", file_name_of(&info.path))
            };
            let _ = save_config(&st.config);
        }

        // Respect foreground/lock/manual pause immediately after loading!
        self.apply_pause_state();
        self.refresh_first_visible_stage();
        self.write_startup_log();
        Ok(())
    }

    fn ensure_live_wallpaper_window(&self) -> (HWND, bool) {
        let existing = HWND(*self.wp_hwnd.lock() as *mut _);
        if is_valid_window(existing) {
            return (existing, false);
        }
        // Explorer restart destroys child windows parented to Progman/WorkerW.
        // Recreate cleanly on the caller (UI) thread so there is never a duplicate.
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wp_cls = w!("DriftframeSurfaceWnd");
            let fresh = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                wp_cls,
                w!("DriftframeSurface"),
                WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN | WS_DISABLED,
                0,
                0,
                1920,
                1080,
                None,
                None,
                hinst,
                None,
            )
            .unwrap_or_default();
            *self.wp_hwnd.lock() = fresh.0 as isize;
            (fresh, true)
        }
    }

    fn refresh_first_visible_stage(&self) {
        let pb = self
            .renderer
            .lock()
            .as_ref()
            .map(|r| r.metrics())
            .unwrap_or_default();
        let mut st = self.state.lock();
        if pb.total_frames > 0 && pb.failed_presents == 0 {
            let hr = pb.last_present_hr.as_deref().unwrap_or("0x00000000");
            st.startup_stages.first_visible_frame = format!("ok (hr={hr})");
            if st.startup_stages.failed_stage.as_deref() == Some("first_visible_frame") {
                st.startup_stages.failed_stage = None;
                st.startup_stages.error_code = None;
            }
        } else if pb.failed_presents > 0 {
            let hr = pb.last_present_hr.as_deref().unwrap_or("0xFFFFFFFF");
            st.startup_stages.first_visible_frame = format!("failed (hr={hr})");
            st.startup_stages.failed_stage = Some("first_visible_frame".to_string());
            st.startup_stages.error_code = Some(format!("hr={hr}"));
        } else if pb.paused {
            let reason = pb.pause_reason.as_deref().unwrap_or("paused");
            st.startup_stages.first_visible_frame = format!("pending_paused ({reason})");
        }
    }

    fn write_startup_log(&self) {
        let text = self.build_sanitized_diagnostics();
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            let dir = Path::new(&base).join("LiveWallpaper");
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("startup.log"), text);
        }
    }

    fn retry_attach_and_restore(&self) -> Result<(), String> {
        let (wp, recreated) = self.ensure_live_wallpaper_window();
        let pref = self.state.lock().config.monitor.clone();
        match attach_wallpaper_window(wp, pref.as_deref()) {
            Ok(info) => {
                let mut r_guard = self.renderer.lock();
                if recreated {
                    // Old swapchain was bound to the destroyed HWND; rebuild cleanly.
                    *r_guard = None;
                }
                if r_guard.is_none() {
                    match RendererHandle::spawn(wp, info.width as u32, info.height as u32) {
                        Ok(r) => *r_guard = Some(r),
                        Err(e) => {
                            let code = extract_error_code(&e);
                            let mut st = self.state.lock();
                            st.attach_info = Some(info);
                            st.attach_error = Some(format!("GPU renderer failed: {e}"));
                            st.last_apply_error = st.attach_error.clone();
                            st.startup_stages.failed_stage = Some("d3d_init".to_string());
                            st.startup_stages.error_code = Some(code);
                            drop(st);
                            drop(r_guard);
                            self.write_startup_log();
                            return Err(e);
                        }
                    }
                } else if let Some(ref r) = *r_guard {
                    r.send(RenderCmd::Resize {
                        width: info.width as u32,
                        height: info.height as u32,
                    });
                }
                drop(r_guard);
                {
                    let mut st = self.state.lock();
                    st.startup_stages.desktop_attach = format!("ok ({})", info.mode.as_str());
                    if st.startup_stages.failed_stage.as_deref() == Some("desktop_attach") {
                        st.startup_stages.failed_stage = None;
                        st.startup_stages.error_code = None;
                    }
                    st.attach_info = Some(info);
                    st.attach_error = None;
                    st.last_apply_error = None;
                    st.recovery_attempts = 0;
                    st.status_message = "Desktop attached — restoring wallpaper…".to_string();
                }
                self.restore_saved_wallpaper();
                self.refresh_foreground_state();
                self.refresh_first_visible_stage();
                self.write_startup_log();
                Ok(())
            }
            Err(e) => {
                let code = extract_error_code(&e);
                let mut st = self.state.lock();
                st.attach_info = None;
                st.attach_error = Some(e.clone());
                st.last_apply_error = Some(e.clone());
                st.startup_stages.desktop_attach = format!("failed ({code})");
                st.startup_stages.failed_stage = Some("desktop_attach".to_string());
                st.startup_stages.error_code = Some(code);
                st.status_message = format!("Desktop attach failed: {e}");
                drop(st);
                self.write_startup_log();
                Err(e)
            }
        }
    }

    fn build_sanitized_diagnostics(&self) -> String {
        let st = self.state.lock();
        let pb = self
            .renderer
            .lock()
            .as_ref()
            .map(|r| r.metrics())
            .unwrap_or_default();
        let (_deps_ok, dll_status, _missing) = check_runtime_deps();
        let attach_mode = st
            .attach_info
            .as_ref()
            .map(|i| i.mode.as_str())
            .unwrap_or("detached");
        let attached = st.attach_info.is_some();
        let attach_err = st.attach_error.as_deref().unwrap_or("none");
        let apply_err = st.last_apply_error.as_deref().unwrap_or("none");
        let pause_reason = pb.pause_reason.as_deref().unwrap_or("none");
        let unload_reason = pb.last_unload_reason.as_deref().unwrap_or("none");
        let fg_lbl = match &st.fg_state {
            ForegroundState::Desktop => "desktop".to_string(),
            ForegroundState::DriftframeUi => "driftframe_ui".to_string(),
            ForegroundState::AppInFront(c) => format!("app_in_front:{c}"),
        };
        let os_arch = std::env::consts::ARCH;
        let win_ver = windows_version_string();
        let failed_stage = st.startup_stages.failed_stage.as_deref().unwrap_or("none");
        let error_code = st.startup_stages.error_code.as_deref().unwrap_or("none");
        let visible_stage = if pb.total_frames > 0 && pb.failed_presents == 0 {
            format!("ok (hr={})", pb.last_present_hr.as_deref().unwrap_or("0x00000000"))
        } else if pb.failed_presents > 0 {
            format!("failed (hr={})", pb.last_present_hr.as_deref().unwrap_or("0xFFFFFFFF"))
        } else {
            st.startup_stages.first_visible_frame.clone()
        };
        // Strictly excludes API tokens, usernames, and personal file paths.
        format!(
            "Driftframe Diagnostics (sanitized — no tokens or file paths)\n\
app_version: 0.1.0\n\
windows_version: {win_ver}\n\
arch: {os_arch}\n\
failed_stage: {failed_stage}\n\
error_code: {error_code}\n\
ffmpeg_version: {}\n\
startup_stages:\n\
  runtime_deps: {}\n\
  video_probe: {}\n\
  first_decoded_frame: {}\n\
  desktop_attach: {}\n\
  first_visible_frame: {visible_stage}\n\
attached: {attached}\n\
attach_mode: {attach_mode}\n\
attach_error: {attach_err}\n\
last_apply_error: {apply_err}\n\
has_video_configured: {}\n\
missing_file: {}\n\
foreground_state: {fg_lbl}\n\
manual_paused: {}\n\
pause_when_app_in_front: {}\n\
pause_on_lock_or_sleep: {}\n\
fit_mode: {}\n\
decoder: {}\n\
hw_accel: {}\n\
sw_fallback_used: {}\n\
gpu_adapter: {}\n\
source: {}x{} @ {:.2} fps\n\
presented_fps: {:.2}\n\
total_frames: {}\n\
dropped_frames: {}\n\
failed_presents: {}\n\
missed_presents: {}\n\
steady_overruns: {}\n\
paused: {} (reason: {pause_reason})\n\
unloaded: {} (reason: {unload_reason})\n\
last_present_hr: {}\n\
private_commit_mb: {:.2}\n\
bundled_runtime_files:\n{dll_status}",
            probe::ffmpeg_version(),
            st.startup_stages.runtime_deps,
            st.startup_stages.video_probe,
            st.startup_stages.first_decoded_frame,
            st.startup_stages.desktop_attach,
            st.config.video_path.is_some(),
            st.missing_file,
            st.manual_paused,
            st.config.pause_when_app_in_front,
            st.config.pause_on_lock_or_sleep,
            st.config.fit_mode.display_label(),
            if pb.decoder_name.is_empty() { "none" } else { &pb.decoder_name },
            pb.hw_accel,
            st.sw_fallback_used,
            if pb.gpu_adapter.is_empty() { "unknown" } else { &pb.gpu_adapter },
            pb.source_width,
            pb.source_height,
            pb.source_fps,
            pb.presented_fps,
            pb.total_frames,
            pb.dropped_frames,
            pb.failed_presents,
            pb.missed_presents,
            pb.steady_overruns,
            pb.paused,
            pb.unloaded,
            pb.last_present_hr.as_deref().unwrap_or("none"),
            process_private_memory_mb(),
        )
    }

    fn select_pending_preview(&self, path: String) -> Result<PendingPreview, String> {
        let info = probe_video_file(&path);
        if !info.ok {
            let err = info
                .error
                .clone()
                .unwrap_or_else(|| "Unsupported or corrupt video file.".to_string());
            self.state.lock().status_message = err.clone();
            return Err(err);
        }
        let thumb = generate_thumbnail(&info.path, 0.25);
        let prev = PendingPreview {
            path: info.path.clone(),
            probe: info.clone(),
            trim_start_sec: 0.0,
            trim_end_sec: if info.duration_sec > 0.2 {
                Some(info.duration_sec)
            } else {
                None
            },
            thumbnail_path: thumb.clone(),
        };
        let mut st = self.state.lock();
        st.config.upsert_recent(
            info.path,
            info.width,
            info.height,
            info.fps,
            info.duration_sec,
            info.codec,
            thumb,
        );
        let _ = save_config(&st.config);
        st.pending = Some(prev.clone());
        st.last_apply_error = None;
        st.status_message = "Preview ready — click Apply wallpaper to set it on your desktop.".to_string();
        Ok(prev)
    }

    fn restore_saved_wallpaper(&self) {
        let (path_opt, ts, te, fm, paused) = {
            let st = self.state.lock();
            (
                st.config.effective_playback_path().map(str::to_string),
                st.config.trim_start_sec,
                st.config.trim_end_sec,
                st.config.fit_mode,
                st.config.paused,
            )
        };
        let Some(p) = path_opt else {
            self.state.lock().status_message = "No wallpaper applied".to_string();
            return;
        };
        if !Path::new(&p).is_file() {
            let mut st = self.state.lock();
            st.missing_file = true;
            st.status_message = "Missing file — use Locate to restore".to_string();
            return;
        }
        if paused {
            self.state.lock().manual_paused = true;
        }
        let _ = self.load_wallpaper_internal(p, ts, te, fm, false, false);
        self.apply_pause_state();
    }

    fn status_snapshot(&self) -> StatusSnapshot {
        let st = self.state.lock();
        let playback = self
            .renderer
            .lock()
            .as_ref()
            .map(|r| r.metrics())
            .unwrap_or_default();
        let fg_label = match &st.fg_state {
            ForegroundState::Desktop => "desktop".to_string(),
            ForegroundState::DriftframeUi => "driftframe_ui".to_string(),
            ForegroundState::AppInFront(c) => format!("app_in_front:{c}"),
        };
        StatusSnapshot {
            app: "Driftframe",
            version: "v1",
            attach_mode: st
                .attach_info
                .as_ref()
                .map(|i| i.mode.as_str().to_string())
                .unwrap_or_else(|| "detached".to_string()),
            attached: st.attach_info.is_some(),
            attach_error: st.attach_error.clone(),
            missing_file: st.missing_file,
            foreground_state: fg_label,
            manual_paused: st.manual_paused,
            config: st.config.clone(),
            playback,
            conversion: self.converter.snapshot(),
            api_bind: st.api_bind.clone(),
            memory_mb: process_memory_mb(),
            private_memory_mb: process_private_memory_mb(),
            launch_animation: st.launch_anim.clone(),
            fg_recheck_active: st.fg_recheck_active,
            fg_transitions: st.fg_transitions.iter().cloned().collect(),
        }
    }

    fn runtime_status_text(&self) -> String {
        let (attached, attach_err, apply_err, missing, has_video, sw_fb, has_pending) = {
            let st = self.state.lock();
            (
                st.attach_info.is_some(),
                st.attach_error.clone(),
                st.last_apply_error.clone(),
                st.missing_file,
                st.config.video_path.is_some(),
                st.sw_fallback_used,
                st.pending.is_some(),
            )
        };
        if !attached {
            return if let Some(e) = attach_err {
                format!("Desktop attach failed — {e}")
            } else {
                "Starting wallpaper engine…".to_string()
            };
        }
        if let Some(err) = apply_err {
            return format!("Apply failed — {err}");
        }
        if missing {
            return "Missing file — click Locate to restore".to_string();
        }
        if !has_video {
            return if has_pending {
                "Preview ready — click Apply wallpaper".to_string()
            } else {
                "No wallpaper applied".to_string()
            };
        }
        let (paused, reason) = self.compute_effective_pause();
        if paused {
            match reason.as_deref() {
                Some("manual") => "Paused — manual".to_string(),
                Some("driftframe_in_front") => {
                    "Applied — minimize or close this window to view wallpaper".to_string()
                }
                Some("session_locked_or_asleep") => "Paused — session locked or asleep".to_string(),
                Some(r) if r.starts_with("app_in_front:") => {
                    let cls = r.strip_prefix("app_in_front:").unwrap_or("app");
                    format!("Paused — app in front ({cls})")
                }
                _ => "Paused".to_string(),
            }
        } else {
            let m = self
                .renderer
                .lock()
                .as_ref()
                .map(|r| r.metrics())
                .unwrap_or_default();
            if m.active {
                if sw_fb || !m.hw_accel {
                    "Playing on desktop (software decode fallback)".to_string()
                } else {
                    "Playing on desktop".to_string()
                }
            } else {
                "Ready".to_string()
            }
        }
    }
}

struct BackendImpl {
    core: Arc<AppCore>,
}

impl ApiBackend for BackendImpl {
    fn status(&self) -> StatusSnapshot {
        self.core.status_snapshot()
    }

    fn probe_file(&self, path: &str) -> ProbeInfo {
        probe_video_file(path)
    }

    fn execute(&self, action: ApiAction) -> Result<StatusSnapshot, (u16, String)> {
        match action {
            ApiAction::SelectWallpaper {
                path,
                trim_start,
                trim_end,
                fit_mode,
            } => {
                let (cur_ts, cur_te, cur_fm) = {
                    let st = self.core.state.lock();
                    (
                        st.config.trim_start_sec,
                        st.config.trim_end_sec,
                        st.config.fit_mode,
                    )
                };
                let ts = trim_start.unwrap_or(cur_ts);
                let te = trim_end.unwrap_or(cur_te);
                let fm = fit_mode.unwrap_or(cur_fm);
                self.core
                    .load_wallpaper_internal(path, ts, te, fm, true, true)
                    .map_err(|e| (400, e))?;
            }
            ApiAction::SetPlayback { action } => {
                match action.as_str() {
                    "pause" => {
                        let mut st = self.core.state.lock();
                        st.manual_paused = true;
                        st.config.paused = true;
                        let _ = save_config(&st.config);
                    }
                    "resume" => {
                        let mut st = self.core.state.lock();
                        st.manual_paused = false;
                        st.config.paused = false;
                        let _ = save_config(&st.config);
                    }
                    "toggle" => {
                        let mut st = self.core.state.lock();
                        st.manual_paused = !st.manual_paused;
                        st.config.paused = st.manual_paused;
                        let _ = save_config(&st.config);
                    }
                    "stop" => {
                        if let Some(ref r) = *self.core.renderer.lock() {
                            r.send(RenderCmd::Stop);
                        }
                        self.core.state.lock().status_message = "Stopped".to_string();
                    }
                    _ => return Err((400, "Invalid playback action.".to_string())),
                }
                self.core.apply_pause_state();
            }
            ApiAction::UpdateSettings {
                fit_mode,
                trim_start_sec,
                trim_end_sec,
                pause_when_app_in_front,
                pause_on_lock_or_sleep,
                start_with_windows,
            } => {
                if let Some(sw) = start_with_windows {
                    set_start_with_windows(sw).map_err(|e| (500, e))?;
                }
                let (new_fm, new_ts, new_te) = {
                    let mut st = self.core.state.lock();
                    if let Some(fm) = fit_mode {
                        st.config.fit_mode = fm;
                    }
                    if let Some(ts) = trim_start_sec {
                        st.config.trim_start_sec = ts.max(0.0);
                    }
                    if let Some(te) = trim_end_sec {
                        st.config.trim_end_sec = te;
                    }
                    if let Some(pa) = pause_when_app_in_front {
                        st.config.pause_when_app_in_front = pa;
                    }
                    if let Some(pl) = pause_on_lock_or_sleep {
                        st.config.pause_on_lock_or_sleep = pl;
                    }
                    if let Some(sw) = start_with_windows {
                        st.config.start_with_windows = sw;
                    }
                    st.config.sanitize();
                    let _ = save_config(&st.config);
                    (
                        st.config.fit_mode,
                        st.config.trim_start_sec,
                        st.config.trim_end_sec,
                    )
                };
                if let Some(ref r) = *self.core.renderer.lock() {
                    r.send(RenderCmd::SetFitMode(new_fm));
                    r.send(RenderCmd::SetTrim {
                        start: new_ts,
                        end: new_te,
                    });
                }
                self.core.apply_pause_state();
            }
            ApiAction::ClearHistory => {
                self.core.state.lock().config.clear_recent_history();
                let cfg = self.core.state.lock().config.clone();
                let _ = save_config(&cfg);
                clear_thumbnail_cache();
            }
            ApiAction::StartConversion { path } => {
                let src = match path {
                    Some(p) => p,
                    None => self
                        .core
                        .state
                        .lock()
                        .pending
                        .as_ref()
                        .map(|p| p.path.clone())
                        .or_else(|| self.core.state.lock().config.video_path.clone())
                        .ok_or_else(|| (400, "No video selected to convert.".to_string()))?,
                };
                let probe = probe_video_file(&src);
                if !probe.ok {
                    return Err((
                        400,
                        probe
                            .error
                            .unwrap_or_else(|| "Source video is not readable.".to_string()),
                    ));
                }
                let core_done = Arc::clone(&self.core);
                self.core
                    .converter
                    .start(
                        probe.path,
                        probe.duration_sec,
                        Some(Box::new(move |res| {
                            if let Ok(cached_path) = res {
                                let (ts, te, fm) = {
                                    let mut st = core_done.state.lock();
                                    st.config.cached_playback_path = Some(cached_path.clone());
                                    let _ = save_config(&st.config);
                                    (
                                        st.config.trim_start_sec,
                                        st.config.trim_end_sec,
                                        st.config.fit_mode,
                                    )
                                };
                                let _ = core_done.load_wallpaper_internal(
                                    cached_path,
                                    ts,
                                    te,
                                    fm,
                                    false,
                                    false,
                                );
                            }
                            let ui = HWND(*core_done.ui_hwnd.lock() as *mut _);
                            if !ui.0.is_null() {
                                unsafe {
                                    let _ = PostMessageW(ui, WM_API_SYNC, WPARAM(0), LPARAM(0));
                                }
                            }
                        })),
                    )
                    .map_err(|e| (409, e))?;
            }
            ApiAction::CancelConversion => {
                self.core.converter.cancel();
            }
        }
        let ui = HWND(*self.core.ui_hwnd.lock() as *mut _);
        if !ui.0.is_null() {
            unsafe {
                let _ = PostMessageW(ui, WM_API_SYNC, WPARAM(0), LPARAM(0));
            }
        }
        Ok(self.core.status_snapshot())
    }
}

struct HitRegion {
    rect: RECT,
    target: HitTarget,
}

struct UiState {
    core: Arc<AppCore>,
    dpi: u32,
    tab: ActiveTab,
    scroll_y: i32,
    hits: Vec<HitRegion>,
    dragging_trim: Option<HitTarget>,
    trim_track_rect: RECT,
    preview_player: InWindowPreview,
    thumb_cache: std::collections::HashMap<String, Option<HBITMAP>>,
    thumb_order: std::collections::VecDeque<String>,
    font_title: HFONT,
    font_heading: HFONT,
    font_body: HFONT,
    font_body_bold: HFONT,
    font_small: HFONT,
    font_small_bold: HFONT,
    launch_animator: LaunchAnimator,
    _fg_monitor: Option<ForegroundMonitor>,
}

impl UiState {
    fn s(&self, px: i32) -> i32 {
        (px * self.dpi as i32) / 96
    }

    fn get_thumb(&mut self, path: &str) -> Option<HBITMAP> {
        if let Some(entry) = self.thumb_cache.get(path) {
            return *entry;
        }
        let bmp = load_bmp_hbitmap(path);
        // Strictly bound in-memory GDI thumbnail bitmaps.
        while self.thumb_cache.len() >= MAX_THUMB_CACHE {
            if let Some(old_key) = self.thumb_order.pop_front() {
                if let Some(Some(old_bmp)) = self.thumb_cache.remove(&old_key) {
                    unsafe {
                        let _ = DeleteObject(old_bmp);
                    }
                }
            } else {
                break;
            }
        }
        self.thumb_order.push_back(path.to_string());
        self.thumb_cache.insert(path.to_string(), bmp);
        bmp
    }

    fn clear_thumb_bitmaps(&mut self) {
        self.thumb_order.clear();
        unsafe {
            for (_, v) in self.thumb_cache.drain() {
                if let Some(b) = v {
                    let _ = DeleteObject(b);
                }
            }
        }
    }

    fn active_display_duration(&self) -> f64 {
        let st = self.core.state.lock();
        if let Some(ref p) = st.pending {
            p.probe.duration_sec.max(1.0)
        } else if let Some(ref p) = st.applied_probe {
            p.duration_sec.max(1.0)
        } else {
            12.0
        }
    }

    fn active_trim(&self) -> (f64, f64, f64) {
        let st = self.core.state.lock();
        let dur = if let Some(ref p) = st.pending {
            p.probe.duration_sec.max(1.0)
        } else if let Some(ref p) = st.applied_probe {
            p.duration_sec.max(1.0)
        } else {
            0.0
        };
        if let Some(ref p) = st.pending {
            let e = p.trim_end_sec.unwrap_or(dur).clamp(0.1, dur.max(0.1));
            (p.trim_start_sec.clamp(0.0, e), e, dur)
        } else {
            let e = st
                .config
                .trim_end_sec
                .unwrap_or(dur)
                .clamp(0.1, dur.max(0.1));
            (st.config.trim_start_sec.clamp(0.0, e), e, dur)
        }
    }
}

fn make_font(face: &str, px: i32, weight: i32) -> HFONT {
    let wf = wide_null(face);
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            PCWSTR(wf.as_ptr()),
        )
    }
}

unsafe fn fill_round_rect(
    dc: HDC,
    r: RECT,
    radius: i32,
    fill: COLORREF,
    border: Option<COLORREF>,
) {
    let br = CreateSolidBrush(fill);
    let pen = if let Some(bc) = border {
        CreatePen(PS_SOLID, 1, bc)
    } else {
        CreatePen(PS_SOLID, 1, fill)
    };
    let old_br = SelectObject(dc, br);
    let old_pen = SelectObject(dc, pen);
    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(dc, old_br);
    SelectObject(dc, old_pen);
    let _ = DeleteObject(br);
    let _ = DeleteObject(pen);
}

unsafe fn draw_text_in(
    dc: HDC,
    text: &str,
    mut r: RECT,
    font: HFONT,
    color: COLORREF,
    flags: u32,
) {
    let mut w = wide_null(text);
    w.pop();
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, color);
    let old = SelectObject(dc, font);
    DrawTextW(
        dc,
        &mut w,
        &mut r,
        windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(flags | DT_SINGLELINE.0 | 0x00000800), // DT_NOPREFIX
    );
    SelectObject(dc, old);
}

unsafe fn draw_hline(dc: HDC, x1: i32, x2: i32, y: i32, col: COLORREF) {
    let br = CreateSolidBrush(col);
    let r = RECT {
        left: x1,
        top: y,
        right: x2,
        bottom: y + 1,
    };
    FillRect(dc, &r, br);
    let _ = DeleteObject(br);
}

unsafe fn draw_button(
    dc: HDC,
    r: RECT,
    label: &str,
    font: HFONT,
    primary: bool,
    rad: i32,
) {
    if primary {
        fill_round_rect(dc, r, rad, C_WHITE, None);
        draw_text_in(
            dc,
            label,
            r,
            font,
            C_BLACK_TEXT,
            DT_CENTER.0 | DT_VCENTER.0,
        );
    } else {
        fill_round_rect(dc, r, rad, C_BTN, Some(C_BORDER_STRONG));
        draw_text_in(dc, label, r, font, C_WHITE, DT_CENTER.0 | DT_VCENTER.0);
    }
}

unsafe fn draw_toggle(dc: HDC, x: i32, y: i32, w: i32, h: i32, on: bool) {
    let r = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    if on {
        fill_round_rect(dc, r, h, C_WHITE, None);
        let pad = (h / 6).max(2);
        let kd = h - pad * 2;
        let br = CreateSolidBrush(C_BLACK_TEXT);
        let pen = CreatePen(PS_SOLID, 1, C_BLACK_TEXT);
        let ob = SelectObject(dc, br);
        let op = SelectObject(dc, pen);
        let _ = Ellipse(dc, x + w - pad - kd, y + pad, x + w - pad, y + pad + kd);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        let _ = DeleteObject(br);
        let _ = DeleteObject(pen);
    } else {
        fill_round_rect(dc, r, h, C_TOGGLE_OFF, Some(C_BORDER_STRONG));
        let pad = (h / 6).max(2);
        let kd = h - pad * 2;
        let br = CreateSolidBrush(C_MUTED);
        let pen = CreatePen(PS_SOLID, 1, C_MUTED);
        let ob = SelectObject(dc, br);
        let op = SelectObject(dc, pen);
        let _ = Ellipse(dc, x + pad, y + pad, x + pad + kd, y + pad + kd);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        let _ = DeleteObject(br);
        let _ = DeleteObject(pen);
    }
}

unsafe fn paint_ui(hwnd: HWND, ui: &mut UiState) {
    // Latch animation start on the very first WM_PAINT so window creation / DWM mapping
    // never consumes the 180 ms ease-out animation before pixels appear.
    ui.launch_animator.on_paint_start(hwnd);
    if ui.launch_animator.status.active {
        ui.core.state.lock().launch_anim = ui.launch_animator.status.clone();
    }

    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);

    let mem = CreateCompatibleDC(dc);
    let bmp = CreateCompatibleBitmap(dc, w, h);
    let old_bmp = SelectObject(mem, bmp);

    let bg_br = CreateSolidBrush(C_BG);
    FillRect(mem, &rc, bg_br);
    let _ = DeleteObject(bg_br);

    ui.hits.clear();
    let pad = ui.s(20);
    let tab_h = ui.s(46);

    // Top tab bar background & divider
    let bar_rc = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: tab_h,
    };
    let bar_br = CreateSolidBrush(C_SURFACE);
    FillRect(mem, &bar_rc, bar_br);
    let _ = DeleteObject(bar_br);
    draw_hline(mem, 0, w, tab_h, C_DIVIDER);

    let tabs = [
        (ActiveTab::NowPlaying, "Now Playing", HitTarget::TabNowPlaying, 100),
        (ActiveTab::Recent, "Recent", HitTarget::TabRecent, 74),
        (ActiveTab::Settings, "Settings", HitTarget::TabSettings, 80),
    ];
    let mut tx = pad;
    let ty = ui.s(9);
    let th = ui.s(28);
    for (t, label, hit, base_w) in tabs {
        let tw = ui.s(base_w);
        let tr = RECT {
            left: tx,
            top: ty,
            right: tx + tw,
            bottom: ty + th,
        };
        let active = ui.tab == t;
        if active {
            fill_round_rect(mem, tr, ui.s(6), C_TAB_ACTIVE, None);
            draw_text_in(
                mem,
                label,
                tr,
                ui.font_small_bold,
                C_WHITE,
                DT_CENTER.0 | DT_VCENTER.0,
            );
        } else {
            draw_text_in(
                mem,
                label,
                tr,
                ui.font_small,
                C_MUTED,
                DT_CENTER.0 | DT_VCENTER.0,
            );
        }
        ui.hits.push(HitRegion {
            rect: tr,
            target: hit,
        });
        tx += tw + ui.s(8);
    }

    let content_top = tab_h + ui.s(22);

    if let Some((opacity, offset_y)) = ui.launch_animator.active_transform(ui.dpi) {
        // Render ONLY the main content into a separate surface and blend it over solid C_BG
        // shifted down by `offset_y`. Title bar, window bounds, and tab bar stay fixed.
        let c_mem = CreateCompatibleDC(dc);
        let c_bmp = CreateCompatibleBitmap(dc, w, h);
        let old_c = SelectObject(c_mem, c_bmp);
        let c_bg_br = CreateSolidBrush(C_BG);
        FillRect(c_mem, &rc, c_bg_br);
        let _ = DeleteObject(c_bg_br);

        match ui.tab {
            ActiveTab::NowPlaying => paint_now_playing(c_mem, ui, w, h, pad, content_top),
            ActiveTab::Recent => paint_recent(c_mem, ui, w, h, pad, content_top),
            ActiveTab::Settings => paint_settings(c_mem, ui, w, h, pad, content_top),
        }

        let content_y = (tab_h + 1).min(h);
        blend_content_region(mem, c_mem, w, h, content_y, C_BG, opacity, offset_y);
        SelectObject(c_mem, old_c);
        let _ = DeleteObject(c_bmp);
        let _ = DeleteDC(c_mem);
    } else {
        match ui.tab {
            ActiveTab::NowPlaying => paint_now_playing(mem, ui, w, h, pad, content_top),
            ActiveTab::Recent => paint_recent(mem, ui, w, h, pad, content_top),
            ActiveTab::Settings => paint_settings(mem, ui, w, h, pad, content_top),
        }
    }

    let _ = BitBlt(dc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old_bmp);
    let _ = DeleteObject(bmp);
    let _ = DeleteDC(mem);
    let _ = EndPaint(hwnd, &mut ps);
}

unsafe fn paint_now_playing(
    dc: HDC,
    ui: &mut UiState,
    w: i32,
    h: i32,
    pad: i32,
    top: i32,
) {
    let (has_pending, heading, badge_txt, file_name, meta_line, thumb_opt, is_missing, needs_conv, probe_err) = {
        let st = ui.core.state.lock();
        if let Some(ref p) = st.pending {
            let fn_s = file_name_of(&p.path);
            let fps_s = if (p.probe.fps - p.probe.fps.round()).abs() < 0.05 {
                format!("{:.0} fps", p.probe.fps.round())
            } else {
                format!("{:.2} fps", p.probe.fps)
            };
            let meta = if p.probe.ok {
                format!("{} × {} · {fps_s} · {}", p.probe.width, p.probe.height, p.probe.codec)
            } else {
                p.probe.error.clone().unwrap_or_else(|| "Unreadable file".to_string())
            };
            (
                true,
                "Pending preview",
                "Pending preview",
                fn_s,
                meta,
                p.thumbnail_path.clone(),
                false,
                p.probe.needs_conversion_recommended,
                p.probe.error.clone(),
            )
        } else if let Some(ref vp) = st.config.video_path {
            let fn_s = file_name_of(vp);
            if st.missing_file {
                (
                    false,
                    "Currently applied",
                    "Missing",
                    fn_s,
                    "File moved or unavailable".to_string(),
                    None,
                    true,
                    false,
                    Some("File moved or unavailable".to_string()),
                )
            } else if let Some(ref p) = st.applied_probe {
                let fps_s = if (p.fps - p.fps.round()).abs() < 0.05 {
                    format!("{:.0} fps", p.fps.round())
                } else {
                    format!("{:.2} fps", p.fps)
                };
                let meta = format!("{} × {} · {fps_s} · {}", p.width, p.height, p.codec);
                (
                    false,
                    "Currently applied",
                    "Applied",
                    fn_s,
                    meta,
                    st.applied_thumb.clone(),
                    false,
                    p.needs_conversion_recommended,
                    None,
                )
            } else {
                (
                    false,
                    "Currently applied",
                    "Applied",
                    fn_s,
                    String::new(),
                    st.applied_thumb.clone(),
                    false,
                    false,
                    None,
                )
            }
        } else {
            (
                false,
                "Currently applied",
                "",
                "No wallpaper selected".to_string(),
                "Choose a local video file to preview and apply.".to_string(),
                None,
                false,
                false,
                None,
            )
        }
    };

    // Header row
    let choose_w = ui.s(112);
    let choose_h = ui.s(30);
    let choose_r = RECT {
        left: w - pad - choose_w,
        top: top - ui.s(2),
        right: w - pad,
        bottom: top - ui.s(2) + choose_h,
    };
    draw_text_in(
        dc,
        heading,
        RECT {
            left: pad,
            top: top - ui.s(4),
            right: choose_r.left - ui.s(12),
            bottom: top + ui.s(28),
        },
        ui.font_title,
        C_WHITE,
        DT_LEFT.0 | DT_VCENTER.0,
    );
    draw_button(
        dc,
        choose_r,
        if is_missing { "Locate" } else { "Choose video" },
        ui.font_small,
        false,
        ui.s(6),
    );
    ui.hits.push(HitRegion {
        rect: choose_r,
        target: HitTarget::ChooseVideo,
    });

    // 16:9 Preview Card
    let pv_top = top + ui.s(40);
    let pv_w = w - pad * 2;
    let pv_h = ((pv_w as f32) * 9.0 / 16.0).round() as i32;
    let max_pv_h = h - pv_top - ui.s(168);
    let pv_h = pv_h.min(max_pv_h).max(ui.s(120));
    let pv_r = RECT {
        left: pad,
        top: pv_top,
        right: pad + pv_w,
        bottom: pv_top + pv_h,
    };
    fill_round_rect(dc, pv_r, ui.s(8), C_MISSING_BG, Some(C_BORDER));

    let drew_live = if ui.preview_player.running {
        ui.preview_player
            .draw_latest(dc, pv_r.left + 1, pv_r.top + 1, pv_w - 2, pv_h - 2)
    } else {
        false
    };
    if !drew_live {
        if let Some(ref tp) = thumb_opt {
            if let Some(hbmp) = ui.get_thumb(tp) {
                draw_hbitmap_fit(dc, hbmp, pv_r.left + 1, pv_r.top + 1, pv_w - 2, pv_h - 2);
            }
        } else if is_missing {
            draw_text_in(dc, "Missing", pv_r, ui.font_heading, C_MUTED, DT_CENTER.0 | DT_VCENTER.0);
        } else if let Some(ref e) = probe_err {
            draw_text_in(dc, e, pv_r, ui.font_small, C_ERR_TEXT, DT_CENTER.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0);
        } else {
            draw_text_in(
                dc,
                "No video preview",
                pv_r,
                ui.font_body,
                C_MUTED,
                DT_CENTER.0 | DT_VCENTER.0,
            );
        }
    }

    // Top-left badge ("Applied" / "Pending preview" / "Missing")
    if !badge_txt.is_empty() {
        let bw = ui.s(if has_pending { 112 } else { 66 });
        let bh = ui.s(22);
        let br = RECT {
            left: pv_r.left + ui.s(10),
            top: pv_r.top + ui.s(10),
            right: pv_r.left + ui.s(10) + bw,
            bottom: pv_r.top + ui.s(10) + bh,
        };
        fill_round_rect(dc, br, ui.s(5), C_BADGE, Some(C_BORDER_STRONG));
        draw_text_in(dc, badge_txt, br, ui.font_small_bold, C_WHITE, DT_CENTER.0 | DT_VCENTER.0);
    }

    // Optional explicit Play/Stop preview button in bottom-right of preview card
    let can_preview = (has_pending || ui.core.state.lock().config.video_path.is_some()) && !is_missing;
    if can_preview {
        let pb_w = ui.s(92);
        let pb_h = ui.s(24);
        let pb_r = RECT {
            left: pv_r.right - pb_w - ui.s(10),
            top: pv_r.bottom - pb_h - ui.s(10),
            right: pv_r.right - ui.s(10),
            bottom: pv_r.bottom - ui.s(10),
        };
        fill_round_rect(dc, pb_r, ui.s(5), C_BADGE, Some(C_BORDER_STRONG));
        draw_text_in(
            dc,
            if ui.preview_player.running {
                "Stop preview"
            } else {
                "Play preview"
            },
            pb_r,
            ui.font_small,
            C_WHITE,
            DT_CENTER.0 | DT_VCENTER.0,
        );
        ui.hits.push(HitRegion {
            rect: pb_r,
            target: HitTarget::PreviewPlayToggle,
        });
    }

    // Filename & resolution/fps metadata
    let my = pv_r.bottom + ui.s(14);
    let mut slider_y = my + ui.s(54);
    draw_text_in(
        dc,
        &file_name,
        RECT {
            left: pad,
            top: my,
            right: w - pad,
            bottom: my + ui.s(22),
        },
        ui.font_body_bold,
        C_WHITE,
        DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
    );
    draw_text_in(
        dc,
        &meta_line,
        RECT {
            left: pad,
            top: my + ui.s(21),
            right: w - pad,
            bottom: my + ui.s(40),
        },
        ui.font_small,
        if probe_err.is_some() && !is_missing {
            C_ERR_TEXT
        } else {
            C_MUTED
        },
        DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
    );

    // Optional desktop-attachment failure banner with Retry button (only when attach actually failed)
    let attach_err_opt = {
        let st = ui.core.state.lock();
        if st.attach_info.is_none() {
            st.attach_error.clone()
        } else {
            None
        }
    };
    if let Some(aerr) = attach_err_opt {
        let ar = RECT {
            left: pad,
            top: slider_y,
            right: w - pad,
            bottom: slider_y + ui.s(28),
        };
        fill_round_rect(dc, ar, ui.s(6), C_CARD, Some(C_ERR_TEXT));
        draw_text_in(
            dc,
            &format!("Desktop attach failed: {aerr}"),
            RECT {
                left: ar.left + ui.s(10),
                top: ar.top,
                right: ar.right - ui.s(82),
                bottom: ar.bottom,
            },
            ui.font_small,
            C_ERR_TEXT,
            DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
        );
        let retry_r = RECT {
            left: ar.right - ui.s(74),
            top: ar.top + ui.s(3),
            right: ar.right - ui.s(4),
            bottom: ar.bottom - ui.s(3),
        };
        draw_button(dc, retry_r, "Retry", ui.font_small, false, ui.s(4));
        ui.hits.push(HitRegion {
            rect: retry_r,
            target: HitTarget::RetryAttach,
        });
        slider_y += ui.s(38);
    }

    // Optional conversion row if recommended or running
    let conv = ui.core.converter.snapshot();
    if needs_conv || conv.running {
        let cr = RECT {
            left: pad,
            top: slider_y,
            right: w - pad,
            bottom: slider_y + ui.s(28),
        };
        fill_round_rect(dc, cr, ui.s(6), C_CARD, Some(C_BORDER));
        if conv.running {
            let txt = format!("Converting compatible copy… {:.0}% ({})", conv.progress, conv.encoder);
            draw_text_in(
                dc,
                &txt,
                RECT {
                    left: cr.left + ui.s(10),
                    top: cr.top,
                    right: cr.right - ui.s(82),
                    bottom: cr.bottom,
                },
                ui.font_small,
                C_WHITE,
                DT_LEFT.0 | DT_VCENTER.0,
            );
            let cancel_r = RECT {
                left: cr.right - ui.s(74),
                top: cr.top + ui.s(3),
                right: cr.right - ui.s(4),
                bottom: cr.bottom - ui.s(3),
            };
            draw_button(dc, cancel_r, "Cancel", ui.font_small, false, ui.s(4));
            ui.hits.push(HitRegion {
                rect: cancel_r,
                target: HitTarget::CancelConvert,
            });
            // Progress bar along bottom edge
            let pbw = ((cr.right - cr.left - 4) as f32 * (conv.progress / 100.0).clamp(0.0, 1.0)) as i32;
            let pbr = CreateSolidBrush(C_WHITE);
            FillRect(
                dc,
                &RECT {
                    left: cr.left + 2,
                    top: cr.bottom - ui.s(3),
                    right: cr.left + 2 + pbw,
                    bottom: cr.bottom - 1,
                },
                pbr,
            );
            let _ = DeleteObject(pbr);
        } else {
            draw_text_in(
                dc,
                "Compatible H.264 copy recommended for smooth hardware playback.",
                RECT {
                    left: cr.left + ui.s(10),
                    top: cr.top,
                    right: cr.right - ui.s(110),
                    bottom: cr.bottom,
                },
                ui.font_small,
                C_MUTED,
                DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
            );
            let btn_r = RECT {
                left: cr.right - ui.s(102),
                top: cr.top + ui.s(3),
                right: cr.right - ui.s(4),
                bottom: cr.bottom - ui.s(3),
            };
            draw_button(dc, btn_r, "Convert copy", ui.font_small, false, ui.s(4));
            ui.hits.push(HitRegion {
                rect: btn_r,
                target: HitTarget::ConvertCopy,
            });
        }
        slider_y += ui.s(38);
    }

    // Trim slider (00:00  |========|  00:12)
    let (ts, te, dur) = ui.active_trim();
    let label_w = ui.s(44);
    draw_text_in(
        dc,
        &fmt_mmss(ts),
        RECT {
            left: pad,
            top: slider_y,
            right: pad + label_w,
            bottom: slider_y + ui.s(20),
        },
        ui.font_small,
        C_MUTED,
        DT_LEFT.0 | DT_VCENTER.0,
    );
    draw_text_in(
        dc,
        &fmt_mmss(if dur > 0.0 { te } else { 0.0 }),
        RECT {
            left: w - pad - label_w,
            top: slider_y,
            right: w - pad,
            bottom: slider_y + ui.s(20),
        },
        ui.font_small,
        C_MUTED,
        DT_CENTER.0 | DT_VCENTER.0,
    );

    let track_l = pad + label_w + ui.s(6);
    let track_r = w - pad - label_w - ui.s(6);
    let track_cy = slider_y + ui.s(10);
    let track_w = (track_r - track_l).max(1);
    ui.trim_track_rect = RECT {
        left: track_l,
        top: track_cy - ui.s(10),
        right: track_r,
        bottom: track_cy + ui.s(10),
    };

    let tbr = CreateSolidBrush(C_TRACK);
    FillRect(
        dc,
        &RECT {
            left: track_l,
            top: track_cy - ui.s(1),
            right: track_r,
            bottom: track_cy + ui.s(1),
        },
        tbr,
    );
    let _ = DeleteObject(tbr);

    let (f0, f1) = if dur > 0.05 {
        ((ts / dur).clamp(0.0, 1.0), (te / dur).clamp(0.0, 1.0))
    } else {
        (0.0, 1.0)
    };
    let hx0 = track_l + (track_w as f64 * f0) as i32;
    let hx1 = track_l + (track_w as f64 * f1) as i32;

    let abr = CreateSolidBrush(C_WHITE);
    FillRect(
        dc,
        &RECT {
            left: hx0,
            top: track_cy - ui.s(1),
            right: hx1,
            bottom: track_cy + ui.s(2),
        },
        abr,
    );
    let _ = DeleteObject(abr);

    let hw = ui.s(3);
    let hh = ui.s(8);
    let h0_rc = RECT {
        left: hx0 - hw,
        top: track_cy - hh,
        right: hx0 + hw,
        bottom: track_cy + hh,
    };
    let h1_rc = RECT {
        left: hx1 - hw,
        top: track_cy - hh,
        right: hx1 + hw,
        bottom: track_cy + hh,
    };
    fill_round_rect(dc, h0_rc, ui.s(2), C_WHITE, None);
    fill_round_rect(dc, h1_rc, ui.s(2), C_WHITE, None);
    ui.hits.push(HitRegion {
        rect: RECT {
            left: h0_rc.left - ui.s(6),
            top: h0_rc.top - ui.s(6),
            right: h0_rc.right + ui.s(6),
            bottom: h0_rc.bottom + ui.s(6),
        },
        target: HitTarget::TrimStartHandle,
    });
    ui.hits.push(HitRegion {
        rect: RECT {
            left: h1_rc.left - ui.s(6),
            top: h1_rc.top - ui.s(6),
            right: h1_rc.right + ui.s(6),
            bottom: h1_rc.bottom + ui.s(6),
        },
        target: HitTarget::TrimEndHandle,
    });

    // Bottom action row
    let bot_y = h - pad - ui.s(34);
    let apply_w = ui.s(132);
    let pause_w = ui.s(80);
    let bh = ui.s(34);

    let apply_r = RECT {
        left: w - pad - apply_w,
        top: bot_y,
        right: w - pad,
        bottom: bot_y + bh,
    };
    let pause_r = RECT {
        left: apply_r.left - ui.s(10) - pause_w,
        top: bot_y,
        right: apply_r.left - ui.s(10),
        bottom: bot_y + bh,
    };

    let rt_status = ui.core.runtime_status_text();
    draw_text_in(
        dc,
        &rt_status,
        RECT {
            left: pad,
            top: bot_y,
            right: pause_r.left - ui.s(12),
            bottom: bot_y + bh,
        },
        ui.font_small,
        C_MUTED,
        DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
    );

    let manual_paused = ui.core.state.lock().manual_paused;
    draw_button(
        dc,
        pause_r,
        if manual_paused { "Resume" } else { "Pause" },
        ui.font_small,
        false,
        ui.s(6),
    );
    draw_button(dc, apply_r, "Apply wallpaper", ui.font_small_bold, true, ui.s(6));
    ui.hits.push(HitRegion {
        rect: pause_r,
        target: HitTarget::PauseResume,
    });
    ui.hits.push(HitRegion {
        rect: apply_r,
        target: HitTarget::ApplyWallpaper,
    });
}

unsafe fn paint_recent(dc: HDC, ui: &mut UiState, w: i32, h: i32, pad: i32, top: i32) {
    draw_text_in(
        dc,
        "Recent wallpapers",
        RECT {
            left: pad,
            top: top - ui.s(4),
            right: w - pad,
            bottom: top + ui.s(26),
        },
        ui.font_title,
        C_WHITE,
        DT_LEFT.0 | DT_VCENTER.0,
    );
    draw_text_in(
        dc,
        "Pick a recent video to preview it.",
        RECT {
            left: pad,
            top: top + ui.s(26),
            right: w - pad,
            bottom: top + ui.s(46),
        },
        ui.font_small,
        C_MUTED,
        DT_LEFT.0 | DT_VCENTER.0,
    );

    let (items, applied_path): (Vec<RecentItem>, Option<String>) = {
        let st = ui.core.state.lock();
        (st.config.recent.clone(), st.config.video_path.clone())
    };

    let list_top = top + ui.s(58);
    let footer_h = ui.s(60);
    let list_bottom = h - footer_h;

    if items.is_empty() {
        draw_text_in(
            dc,
            "No recent wallpapers yet. Choose a video in Now Playing.",
            RECT {
                left: pad,
                top: list_top,
                right: w - pad,
                bottom: list_bottom,
            },
            ui.font_body,
            C_MUTED,
            DT_CENTER.0 | DT_VCENTER.0,
        );
    } else {
        let card_h = ui.s(82);
        let gap = ui.s(12);
        let mut cy = list_top - ui.scroll_y;
        for (idx, item) in items.iter().enumerate() {
            if cy + card_h < list_top || cy > list_bottom {
                cy += card_h + gap;
                continue;
            }
            let cr = RECT {
                left: pad,
                top: cy,
                right: w - pad,
                bottom: cy + card_h,
            };
            fill_round_rect(dc, cr, ui.s(8), C_CARD, Some(C_BORDER));

            let exists = Path::new(&item.path).is_file();
            let is_applied = applied_path
                .as_deref()
                .map(|a| a.eq_ignore_ascii_case(&item.path))
                .unwrap_or(false);

            // Thumbnail box
            let th_h = card_h - ui.s(20);
            let th_w = ((th_h as f32) * 16.0 / 9.0).round() as i32;
            let tr = RECT {
                left: cr.left + ui.s(12),
                top: cr.top + ui.s(10),
                right: cr.left + ui.s(12) + th_w,
                bottom: cr.top + ui.s(10) + th_h,
            };
            fill_round_rect(dc, tr, ui.s(4), C_MISSING_BG, Some(C_BORDER));
            if exists {
                if let Some(ref tp) = item.thumbnail_path {
                    if let Some(hbmp) = ui.get_thumb(tp) {
                        draw_hbitmap_fit(dc, hbmp, tr.left + 1, tr.top + 1, th_w - 2, th_h - 2);
                    }
                }
            } else {
                draw_text_in(dc, "Missing", tr, ui.font_small, C_MUTED, DT_CENTER.0 | DT_VCENTER.0);
            }

            // Right button
            let bw = ui.s(86);
            let bh = ui.s(30);
            let br = RECT {
                left: cr.right - bw - ui.s(14),
                top: cr.top + (card_h - bh) / 2,
                right: cr.right - ui.s(14),
                bottom: cr.top + (card_h - bh) / 2 + bh,
            };
            let btn_lbl = if !exists {
                "Locate"
            } else if is_applied {
                "Applied"
            } else {
                "Preview"
            };
            draw_button(dc, br, btn_lbl, ui.font_small, false, ui.s(6));
            ui.hits.push(HitRegion {
                rect: br,
                target: HitTarget::RecentRowBtn(idx),
            });

            // Name & metadata
            let tx = tr.right + ui.s(14);
            let tw_max = br.left - ui.s(12);
            draw_text_in(
                dc,
                &item.file_name,
                RECT {
                    left: tx,
                    top: cr.top + ui.s(18),
                    right: tw_max,
                    bottom: cr.top + ui.s(40),
                },
                ui.font_body_bold,
                C_WHITE,
                DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
            );
            let sub = if exists {
                item.summary_meta()
            } else {
                "File moved or unavailable".to_string()
            };
            draw_text_in(
                dc,
                &sub,
                RECT {
                    left: tx,
                    top: cr.top + ui.s(42),
                    right: tw_max,
                    bottom: cr.top + ui.s(62),
                },
                ui.font_small,
                C_MUTED,
                DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
            );

            cy += card_h + gap;
        }
    }

    // Footer divider & clear history
    let div_y = h - footer_h;
    draw_hline(dc, pad, w - pad, div_y, C_DIVIDER);
    let count_lbl = match items.len() {
        1 => "1 recent video".to_string(),
        n => format!("{n} recent videos"),
    };
    draw_text_in(
        dc,
        &count_lbl,
        RECT {
            left: pad,
            top: div_y + ui.s(14),
            right: w - pad - ui.s(130),
            bottom: h - ui.s(12),
        },
        ui.font_small,
        C_MUTED,
        DT_LEFT.0 | DT_VCENTER.0,
    );
    let clr_w = ui.s(114);
    let clr_h = ui.s(30);
    let clr_r = RECT {
        left: w - pad - clr_w,
        top: div_y + (footer_h - clr_h) / 2,
        right: w - pad,
        bottom: div_y + (footer_h - clr_h) / 2 + clr_h,
    };
    draw_button(dc, clr_r, "Clear history", ui.font_small, false, ui.s(6));
    ui.hits.push(HitRegion {
        rect: clr_r,
        target: HitTarget::ClearHistory,
    });
}

unsafe fn paint_settings(dc: HDC, ui: &mut UiState, w: i32, h: i32, pad: i32, top: i32) {
    draw_text_in(
        dc,
        "Settings",
        RECT {
            left: pad,
            top: top - ui.s(4),
            right: w - pad,
            bottom: top + ui.s(28),
        },
        ui.font_title,
        C_WHITE,
        DT_LEFT.0 | DT_VCENTER.0,
    );
    draw_text_in(
        dc,
        "Playback",
        RECT {
            left: pad,
            top: top + ui.s(32),
            right: w - pad,
            bottom: top + ui.s(54),
        },
        ui.font_small_bold,
        C_MUTED,
        DT_LEFT.0 | DT_VCENTER.0,
    );

    let (pause_app, pause_lock, start_win, fit_mode, api_bind) = {
        let st = ui.core.state.lock();
        (
            st.config.pause_when_app_in_front,
            st.config.pause_on_lock_or_sleep,
            st.config.start_with_windows,
            st.config.fit_mode,
            st.api_bind.clone(),
        )
    };

    let tw = ui.s(44);
    let th = ui.s(24);
    let row_h = ui.s(76);
    let mut y = top + ui.s(66);

    let rows = [
        (
            "Pause when an app is in front",
            if pause_app {
                "Stops decoding until desktop returns (off = keep playing behind apps)."
            } else {
                "Off — keep playing behind apps (active playback mode)."
            },
            pause_app,
            HitTarget::TogglePauseApp,
        ),
        (
            "Pause on lock or sleep",
            "Keeps playback stopped while you're away.",
            pause_lock,
            HitTarget::TogglePauseLock,
        ),
        (
            "Start with Windows",
            "Restores the last wallpaper at sign-in.",
            start_win,
            HitTarget::ToggleStartWindows,
        ),
    ];

    for (title, sub, on, hit) in rows {
        draw_text_in(
            dc,
            title,
            RECT {
                left: pad,
                top: y + ui.s(8),
                right: w - pad - tw - ui.s(20),
                bottom: y + ui.s(32),
            },
            ui.font_body_bold,
            C_WHITE,
            DT_LEFT.0 | DT_VCENTER.0,
        );
        draw_text_in(
            dc,
            sub,
            RECT {
                left: pad,
                top: y + ui.s(32),
                right: w - pad - tw - ui.s(20),
                bottom: y + ui.s(54),
            },
            ui.font_small,
            C_MUTED,
            DT_LEFT.0 | DT_VCENTER.0,
        );
        let tx = w - pad - tw;
        let ty = y + (row_h - th) / 2 - ui.s(4);
        draw_toggle(dc, tx, ty, tw, th, on);
        ui.hits.push(HitRegion {
            rect: RECT {
                left: tx - ui.s(6),
                top: ty - ui.s(6),
                right: tx + tw + ui.s(6),
                bottom: ty + th + ui.s(6),
            },
            target: hit,
        });
        draw_hline(dc, pad, w - pad, y + row_h - ui.s(4), C_DIVIDER);
        y += row_h;
    }

    // Display Fit / Fill row
    draw_text_in(
        dc,
        "Display",
        RECT {
            left: pad,
            top: y + ui.s(8),
            right: w - pad - ui.s(120),
            bottom: y + ui.s(32),
        },
        ui.font_body_bold,
        C_WHITE,
        DT_LEFT.0 | DT_VCENTER.0,
    );
    draw_text_in(
        dc,
        "Default fit for newly selected wallpapers.",
        RECT {
            left: pad,
            top: y + ui.s(32),
            right: w - pad - ui.s(120),
            bottom: y + ui.s(54),
        },
        ui.font_small,
        C_MUTED,
        DT_LEFT.0 | DT_VCENTER.0,
    );
    let fw = ui.s(92);
    let fh = ui.s(30);
    let fr = RECT {
        left: w - pad - fw,
        top: y + (row_h - fh) / 2 - ui.s(4),
        right: w - pad,
        bottom: y + (row_h - fh) / 2 - ui.s(4) + fh,
    };
    draw_button(
        dc,
        fr,
        fit_mode.display_label(),
        ui.font_small_bold,
        false,
        ui.s(6),
    );
    ui.hits.push(HitRegion {
        rect: fr,
        target: HitTarget::ToggleFitFill,
    });
    draw_hline(dc, pad, w - pad, y + row_h - ui.s(4), C_DIVIDER);

    // Footer
    let div_y = h - ui.s(56);
    draw_hline(dc, pad, w - pad, div_y, C_DIVIDER);
    let diag_copied = ui
        .core
        .state
        .lock()
        .diag_copied_until
        .map(|t| Instant::now() < t)
        .unwrap_or(false);
    draw_text_in(
        dc,
        if diag_copied {
            "Diagnostics copied (no tokens or paths)"
        } else {
            "Settings saved automatically"
        },
        RECT {
            left: pad,
            top: div_y + ui.s(12),
            right: w - pad - ui.s(138),
            bottom: h - ui.s(12),
        },
        ui.font_small,
        C_MUTED,
        DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
    );
    let diag_w = ui.s(126);
    let diag_h = ui.s(28);
    let diag_r = RECT {
        left: w - pad - diag_w,
        top: div_y + (ui.s(56) - diag_h) / 2,
        right: w - pad,
        bottom: div_y + (ui.s(56) - diag_h) / 2 + diag_h,
    };
    draw_button(
        dc,
        diag_r,
        if diag_copied { "Copied" } else { "Copy diagnostics" },
        ui.font_small,
        false,
        ui.s(6),
    );
    ui.hits.push(HitRegion {
        rect: diag_r,
        target: HitTarget::CopyDiagnostics,
    });
    let _ = api_bind;
}

fn open_file_dialog(owner: HWND) -> Option<String> {
    unsafe {
        let mut buf = vec![0u16; 4096];
        let mut f = wide_null(
            "Video Files (*.mp4;*.mkv;*.webm;*.mov;*.avi)\0*.mp4;*.mkv;*.webm;*.mov;*.avi\0All Files (*.*)\0*.*\0",
        );
        f.push(0);
        let title = wide_null("Choose Wallpaper Video");
        let mut ofn = OPENFILENAMEW::default();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner;
        ofn.lpstrFilter = PCWSTR(f.as_ptr());
        ofn.lpstrFile = windows::core::PWSTR(buf.as_mut_ptr());
        ofn.nMaxFile = buf.len() as u32;
        ofn.lpstrTitle = PCWSTR(title.as_ptr());
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY;
        if GetOpenFileNameW(&mut ofn).as_bool() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..end]))
        } else {
            None
        }
    }
}

fn update_trim_from_x(ui: &mut UiState, x: i32, which: HitTarget) {
    let dur = ui.active_display_duration();
    let w = (ui.trim_track_rect.right - ui.trim_track_rect.left).max(1) as f64;
    let frac = ((x - ui.trim_track_rect.left) as f64 / w).clamp(0.0, 1.0);
    let t = frac * dur;

    let mut st = ui.core.state.lock();
    if let Some(ref mut p) = st.pending {
        let cur_e = p.trim_end_sec.unwrap_or(dur);
        match which {
            HitTarget::TrimStartHandle => {
                p.trim_start_sec = t.min((cur_e - 0.2).max(0.0));
            }
            HitTarget::TrimEndHandle => {
                p.trim_end_sec = Some(t.max((p.trim_start_sec + 0.2).min(dur)));
            }
            _ => {}
        }
    } else {
        let cur_e = st.config.trim_end_sec.unwrap_or(dur);
        match which {
            HitTarget::TrimStartHandle => {
                st.config.trim_start_sec = t.min((cur_e - 0.2).max(0.0));
            }
            HitTarget::TrimEndHandle => {
                st.config.trim_end_sec = Some(t.max((st.config.trim_start_sec + 0.2).min(dur)));
            }
            _ => {}
        }
        let (ts, te) = (st.config.trim_start_sec, st.config.trim_end_sec);
        let _ = save_config(&st.config);
        drop(st);
        if let Some(ref r) = *ui.core.renderer.lock() {
            r.send(RenderCmd::SetTrim { start: ts, end: te });
        }
    }
}

fn handle_click(hwnd: HWND, ui: &mut UiState, target: HitTarget) {
    match target {
        HitTarget::TabNowPlaying => {
            ui.tab = ActiveTab::NowPlaying;
            ui.scroll_y = 0;
        }
        HitTarget::TabRecent => {
            ui.preview_player.stop();
            ui.tab = ActiveTab::Recent;
            ui.scroll_y = 0;
        }
        HitTarget::TabSettings => {
            ui.preview_player.stop();
            ui.tab = ActiveTab::Settings;
            ui.scroll_y = 0;
        }
        HitTarget::ChooseVideo => {
            ui.preview_player.stop();
            if let Some(selected) = open_file_dialog(hwnd) {
                let _ = ui.core.select_pending_preview(selected);
            }
        }
        HitTarget::PreviewPlayToggle => {
            if ui.preview_player.running {
                ui.preview_player.stop();
            } else {
                let (path_opt, ts, te) = {
                    let st = ui.core.state.lock();
                    if let Some(ref p) = st.pending {
                        (Some(p.path.clone()), p.trim_start_sec, p.trim_end_sec)
                    } else {
                        (
                            st.config.effective_playback_path().map(str::to_string),
                            st.config.trim_start_sec,
                            st.config.trim_end_sec,
                        )
                    }
                };
                if let Some(path) = path_opt {
                    let hval = hwnd.0 as isize;
                    ui.preview_player.start(path, ts, te, move || unsafe {
                        let _ = PostMessageW(
                            HWND(hval as *mut _),
                            WM_PREVIEW_FRAME,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    });
                }
            }
        }
        HitTarget::PauseResume => {
            {
                let mut st = ui.core.state.lock();
                st.manual_paused = !st.manual_paused;
                st.config.paused = st.manual_paused;
                let _ = save_config(&st.config);
            }
            ui.core.apply_pause_state();
        }
        HitTarget::ApplyWallpaper => {
            ui.preview_player.stop();
            let pending_opt = ui.core.state.lock().pending.clone();
            let (path, ts, te, fm) = if let Some(p) = pending_opt {
                (
                    Some(p.path),
                    p.trim_start_sec,
                    p.trim_end_sec,
                    ui.core.state.lock().config.fit_mode,
                )
            } else {
                let st = ui.core.state.lock();
                (
                    st.config.video_path.clone(),
                    st.config.trim_start_sec,
                    st.config.trim_end_sec,
                    st.config.fit_mode,
                )
            };
            if let Some(p) = path {
                let _ = ui.core.load_wallpaper_internal(p, ts, te, fm, true, true);
            }
        }
        HitTarget::ConvertCopy => {
            let src_opt = {
                let st = ui.core.state.lock();
                st.pending
                    .as_ref()
                    .map(|p| (p.path.clone(), p.probe.duration_sec))
                    .or_else(|| {
                        st.config
                            .video_path
                            .clone()
                            .zip(st.applied_probe.as_ref().map(|p| p.duration_sec))
                    })
            };
            if let Some((src, dur)) = src_opt {
                let core_done = Arc::clone(&ui.core);
                let _ = ui.core.converter.start(
                    src,
                    dur,
                    Some(Box::new(move |res| {
                        if let Ok(cached_path) = res {
                            let (ts, te, fm) = {
                                let mut st = core_done.state.lock();
                                st.config.cached_playback_path = Some(cached_path.clone());
                                let _ = save_config(&st.config);
                                (
                                    st.config.trim_start_sec,
                                    st.config.trim_end_sec,
                                    st.config.fit_mode,
                                )
                            };
                            let _ = core_done
                                .load_wallpaper_internal(cached_path, ts, te, fm, false, false);
                        }
                        let uih = HWND(*core_done.ui_hwnd.lock() as *mut _);
                        if !uih.0.is_null() {
                            unsafe {
                                let _ = PostMessageW(uih, WM_API_SYNC, WPARAM(0), LPARAM(0));
                            }
                        }
                    })),
                );
            }
        }
        HitTarget::CancelConvert => {
            ui.core.converter.cancel();
        }
        HitTarget::RecentRowBtn(idx) => {
            let item_opt = ui.core.state.lock().config.recent.get(idx).cloned();
            if let Some(item) = item_opt {
                if !Path::new(&item.path).is_file() {
                    // Locate moved file and update history entry without destroying settings.
                    if let Some(new_path) = open_file_dialog(hwnd) {
                        let _ = ui.core.select_pending_preview(new_path);
                        ui.tab = ActiveTab::NowPlaying;
                    }
                } else {
                    let _ = ui.core.select_pending_preview(item.path);
                    ui.tab = ActiveTab::NowPlaying;
                }
            }
        }
        HitTarget::ClearHistory => {
            // Never deletes video files and never unsets the active wallpaper.
            ui.core.state.lock().config.clear_recent_history();
            let cfg = ui.core.state.lock().config.clone();
            let _ = save_config(&cfg);
            ui.clear_thumb_bitmaps();
            clear_thumbnail_cache();
        }
        HitTarget::TogglePauseApp => {
            {
                let mut st = ui.core.state.lock();
                st.config.pause_when_app_in_front = !st.config.pause_when_app_in_front;
                let _ = save_config(&st.config);
            }
            ui.core.apply_pause_state();
        }
        HitTarget::TogglePauseLock => {
            {
                let mut st = ui.core.state.lock();
                st.config.pause_on_lock_or_sleep = !st.config.pause_on_lock_or_sleep;
                let _ = save_config(&st.config);
            }
            ui.core.apply_pause_state();
        }
        HitTarget::ToggleStartWindows => {
            let next = !ui.core.state.lock().config.start_with_windows;
            if set_start_with_windows(next).is_ok() {
                let mut st = ui.core.state.lock();
                st.config.start_with_windows = next;
                let _ = save_config(&st.config);
            }
        }
        HitTarget::RetryAttach => {
            let _ = ui.core.retry_attach_and_restore();
        }
        HitTarget::CopyDiagnostics => {
            let text = ui.core.build_sanitized_diagnostics();
            if copy_text_to_clipboard(hwnd, &text) {
                ui.core.state.lock().diag_copied_until =
                    Some(Instant::now() + std::time::Duration::from_secs(3));
            }
        }
        HitTarget::ToggleFitFill => {
            let fm = {
                let mut st = ui.core.state.lock();
                st.config.fit_mode = st.config.fit_mode.toggle();
                let _ = save_config(&st.config);
                st.config.fit_mode
            };
            if let Some(ref r) = *ui.core.renderer.lock() {
                r.send(RenderCmd::SetFitMode(fm));
            }
        }
        HitTarget::TrimStartHandle | HitTarget::TrimEndHandle => {}
    }
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

unsafe extern "system" fn wallpaper_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(-1),     // HTTRANSPARENT
        WM_MOUSEACTIVATE => LRESULT(3),  // MA_NOACTIVATE
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn ui_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
        hwnd,
        windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
    ) as *mut UiState;

    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
        let ui_ptr = cs.lpCreateParams as *mut UiState;
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ui_ptr as isize,
        );
        let ui = &mut *ui_ptr;
        ui.dpi = GetDpiForWindow(hwnd).max(96);
        ui.font_title = make_font("Segoe UI", ui.s(26), 600);
        ui.font_heading = make_font("Segoe UI", ui.s(18), 600);
        ui.font_body = make_font("Segoe UI", ui.s(14), 400);
        ui.font_body_bold = make_font("Segoe UI", ui.s(14), 600);
        ui.font_small = make_font("Segoe UI", ui.s(13), 400);
        ui.font_small_bold = make_font("Segoe UI", ui.s(13), 600);

        // Enable Windows 10/11 dark title bar (attr 20 with Win10 1809-1909 attr 19 fallback).
        apply_immersive_dark_mode(hwnd);

        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        // Event-driven foreground monitor (zero polling!).
        ui._fg_monitor = Some(ForegroundMonitor::start(hwnd));
        return LRESULT(0);
    }

    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ui = &mut *ptr;

    if msg == ui.core.taskbar_created_msg && msg != 0 {
        let _ = add_tray_icon(hwnd, "Driftframe");
        ui.core.state.lock().recovery_attempts = 0;
        SetTimer(hwnd, TIMER_RECOVER_ID, 800, None);
        return LRESULT(0);
    }

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint_ui(hwnd, ui);
            LRESULT(0)
        }
        WM_ACTIVATEAPP => {
            // Immediate foreground transition notification for our own window.
            ui.core.refresh_foreground_state();
            let active = wparam.0 != 0;
            if !active {
                ui.preview_player.stop();
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_FOREGROUND_CHANGED => {
            ui.core.refresh_foreground_state();
            LRESULT(0)
        }
        WM_PREVIEW_FRAME => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_API_SYNC => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_ARM_MEM_RELEASE => {
            let (paused, reason) = ui.core.compute_effective_pause();
            if paused && !matches!(reason.as_deref(), Some("session_locked_or_asleep")) {
                let already_unloaded = ui
                    .core
                    .renderer
                    .lock()
                    .as_ref()
                    .map(|r| r.metrics().unloaded)
                    .unwrap_or(true);
                if !already_unloaded {
                    SetTimer(hwnd, TIMER_MEM_RELEASE_ID, MEM_RELEASE_DELAY_MS, None);
                }
            }
            LRESULT(0)
        }
        WM_CANCEL_MEM_RELEASE => {
            let _ = KillTimer(hwnd, TIMER_MEM_RELEASE_ID);
            LRESULT(0)
        }
        WM_ARM_FG_RECHECK => {
            let idx = (wparam.0).min(FG_RECHECK_DELAYS_MS.len() - 1);
            let delay = FG_RECHECK_DELAYS_MS[idx];
            SetTimer(hwnd, TIMER_FG_RECHECK_ID, delay, None);
            LRESULT(0)
        }
        WM_CANCEL_FG_RECHECK => {
            let _ = KillTimer(hwnd, TIMER_FG_RECHECK_ID);
            LRESULT(0)
        }
        WM_SHOW_UI => {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
            SetTimer(hwnd, TIMER_UI_REFRESH_ID, 350, None);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let hit = ui
                .hits
                .iter()
                .rev()
                .find(|h| pt_in_rect(&h.rect, x, y))
                .map(|h| h.target);
            if let Some(target) = hit {
                if matches!(target, HitTarget::TrimStartHandle | HitTarget::TrimEndHandle) {
                    ui.dragging_trim = Some(target);
                    SetCapture(hwnd);
                } else {
                    handle_click(hwnd, ui, target);
                }
            } else if ui.tab == ActiveTab::NowPlaying && pt_in_rect(&ui.trim_track_rect, x, y) {
                // Click anywhere on trim track moves nearest handle.
                let (ts, te, dur) = ui.active_trim();
                let frac = ((x - ui.trim_track_rect.left) as f64
                    / (ui.trim_track_rect.right - ui.trim_track_rect.left).max(1) as f64)
                    .clamp(0.0, 1.0);
                let t = frac * dur;
                let which = if (t - ts).abs() <= (t - te).abs() {
                    HitTarget::TrimStartHandle
                } else {
                    HitTarget::TrimEndHandle
                };
                update_trim_from_x(ui, x, which);
                ui.dragging_trim = Some(which);
                SetCapture(hwnd);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(which) = ui.dragging_trim {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                update_trim_from_x(ui, x, which);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if ui.dragging_trim.is_some() {
                ui.dragging_trim = None;
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if ui.tab == ActiveTab::Recent {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                ui.scroll_y = (ui.scroll_y - delta / 3).max(0);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let ctrl = (GetKeyState(0x11) as u16 & 0x8000) != 0;
            if vk == 0x1B {
                // Esc hides window to tray & drops UI-only caches/preview buffers immediately.
                ui.preview_player.release();
                ui.clear_thumb_bitmaps();
                ui.hits.clear();
                ui.hits.shrink_to_fit();
                ui.launch_animator.stop(hwnd);
                ui.core.state.lock().launch_anim = ui.launch_animator.status.clone();
                let _ = KillTimer(hwnd, TIMER_UI_REFRESH_ID);
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else if ctrl && vk == '1' as u32 {
                handle_click(hwnd, ui, HitTarget::TabNowPlaying);
            } else if ctrl && vk == '2' as u32 {
                handle_click(hwnd, ui, HitTarget::TabRecent);
            } else if ctrl && vk == '3' as u32 {
                handle_click(hwnd, ui, HitTarget::TabSettings);
            } else if vk == 0x20 && ui.tab == ActiveTab::NowPlaying {
                handle_click(hwnd, ui, HitTarget::PauseResume);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            // Stop launch animation ticks immediately if minimized.
            if wparam.0 == 1 /* SIZE_MINIMIZED */ && ui.launch_animator.status.active {
                ui.launch_animator.stop(hwnd);
                ui.core.state.lock().launch_anim = ui.launch_animator.status.clone();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_MEM_RELEASE_ID {
                // One-shot: kill immediately so zero idle ticks run after unload.
                let _ = KillTimer(hwnd, TIMER_MEM_RELEASE_ID);
                let (paused, _) = ui.core.compute_effective_pause();
                if paused {
                    if let Some(ref r) = *ui.core.renderer.lock() {
                        r.send(RenderCmd::ReleaseMemory("out_of_focus_10s".to_string()));
                    }
                }
            } else if wparam.0 == TIMER_FG_RECHECK_ID {
                // Short, capped one-shot transition recheck — never continuous polling.
                let _ = KillTimer(hwnd, TIMER_FG_RECHECK_ID);
                let next_attempt = {
                    let st = ui.core.state.lock();
                    if st.manual_paused
                        || (st.config.pause_on_lock_or_sleep && st.locked_or_sleeping)
                        || !st.config.pause_when_app_in_front
                    {
                        None
                    } else {
                        Some(st.fg_recheck_attempt.saturating_add(1))
                    }
                };
                if let Some(att) = next_attempt {
                    ui.core.refresh_foreground_state_with_attempt(att);
                } else {
                    let mut st = ui.core.state.lock();
                    st.fg_recheck_active = false;
                    st.fg_recheck_attempt = 0;
                }
            } else if wparam.0 == TIMER_LAUNCH_ANIM_ID {
                let needs_paint = ui.launch_animator.on_tick(hwnd);
                ui.core.state.lock().launch_anim = ui.launch_animator.status.clone();
                if needs_paint {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            } else if wparam.0 == TIMER_UI_REFRESH_ID {
                if ui.core.converter.snapshot().running {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            } else if wparam.0 == TIMER_RECOVER_ID {
                let attempts = {
                    let mut st = ui.core.state.lock();
                    if st.recovery_attempts >= 5 {
                        let _ = KillTimer(hwnd, TIMER_RECOVER_ID);
                        st.status_message = "Desktop reattachment stopped after 5 retries.".to_string();
                        drop(st);
                        ui.core.write_startup_log();
                        return LRESULT(0);
                    }
                    st.recovery_attempts += 1;
                    st.recovery_attempts
                };
                match ui.core.retry_attach_and_restore() {
                    Ok(()) => {
                        let _ = KillTimer(hwnd, TIMER_RECOVER_ID);
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    Err(_e) => {
                        if attempts >= 5 {
                            let _ = KillTimer(hwnd, TIMER_RECOVER_ID);
                            ui.core.state.lock().status_message =
                                "Desktop reattachment stopped after 5 retries.".to_string();
                            ui.core.write_startup_log();
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            let wp = HWND(*ui.core.wp_hwnd.lock() as *mut _);
            let (cur_info, pref) = {
                let st = ui.core.state.lock();
                (st.attach_info.clone(), st.config.monitor.clone())
            };
            if let Some(ref info) = cur_info {
                if let Ok(updated) = refresh_wallpaper_bounds(wp, info, pref.as_deref()) {
                    ui.core.state.lock().attach_info = Some(updated.clone());
                    if let Some(ref r) = *ui.core.renderer.lock() {
                        r.send(RenderCmd::Resize {
                            width: updated.width as u32,
                            height: updated.height as u32,
                        });
                    }
                }
            }
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE => {
            if wparam.0 == WTS_SESSION_LOCK {
                ui.core.state.lock().locked_or_sleeping = true;
                ui.core.apply_pause_state();
            } else if wparam.0 == WTS_SESSION_UNLOCK {
                ui.core.state.lock().locked_or_sleeping = false;
                ui.core.refresh_foreground_state();
                ui.core.apply_pause_state();
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if wparam.0 == PBT_APMSUSPEND {
                ui.core.state.lock().locked_or_sleeping = true;
                ui.core.apply_pause_state();
            } else if wparam.0 == PBT_APMRESUMEAUTOMATIC || wparam.0 == PBT_APMRESUMESUSPEND {
                ui.core.state.lock().locked_or_sleeping = false;
                ui.core.refresh_foreground_state();
                ui.core.apply_pause_state();
                SetTimer(hwnd, TIMER_RECOVER_ID, 600, None);
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(1)
        }
        WM_TRAYICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            const WM_LBUTTONDBLCLK: u32 = 0x0203;
            const WM_RBUTTONUP: u32 = 0x0205;
            if ev == WM_LBUTTONDBLCLK {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
                SetTimer(hwnd, TIMER_UI_REFRESH_ID, 350, None);
                let _ = InvalidateRect(hwnd, None, false);
            } else if ev == WM_RBUTTONUP {
                let (is_paused, _) = ui.core.compute_effective_pause();
                if let Some(cmd) = show_tray_menu(hwnd, is_paused) {
                    match cmd {
                        ID_TRAY_OPEN => {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                            let _ = SetForegroundWindow(hwnd);
                            SetTimer(hwnd, TIMER_UI_REFRESH_ID, 350, None);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        ID_TRAY_TOGGLE_PAUSE => {
                            {
                                let mut st = ui.core.state.lock();
                                st.manual_paused = !st.manual_paused;
                                st.config.paused = st.manual_paused;
                                let _ = save_config(&st.config);
                            }
                            ui.core.apply_pause_state();
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        ID_TRAY_QUIT => {
                            let _ = DestroyWindow(hwnd);
                        }
                        _ => {}
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // Hide to tray, stop UI/animation timers, and release UI-only thumbnail/preview
            // caches immediately without affecting wallpaper playback.
            ui.preview_player.release();
            ui.clear_thumb_bitmaps();
            ui.hits.clear();
            ui.hits.shrink_to_fit();
            ui.launch_animator.stop(hwnd);
            ui.core.state.lock().launch_anim = ui.launch_animator.status.clone();
            let _ = KillTimer(hwnd, TIMER_UI_REFRESH_ID);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            ui.preview_player.stop();
            ui.launch_animator.stop(hwnd);
            ui.core.state.lock().launch_anim = ui.launch_animator.status.clone();
            ui.clear_thumb_bitmaps();
            ui._fg_monitor = None;
            let _ = KillTimer(hwnd, TIMER_UI_REFRESH_ID);
            let _ = KillTimer(hwnd, TIMER_RECOVER_ID);
            let _ = KillTimer(hwnd, TIMER_MEM_RELEASE_ID);
            let _ = KillTimer(hwnd, TIMER_FG_RECHECK_ID);
            let _ = WTSUnRegisterSessionNotification(hwnd);
            remove_tray_icon(hwnd);
            ui.core.converter.cancel();
            *ui.core.renderer.lock() = None;
            let wp = HWND(*ui.core.wp_hwnd.lock() as *mut _);
            if !wp.0.is_null() {
                let _ = DestroyWindow(wp);
                *ui.core.wp_hwnd.lock() = 0;
            }
            restore_normal_desktop();
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_cli_probe(path: &str) -> i32 {
    let info = probe_video_file(path);
    println!(
        "{}",
        serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".to_string())
    );
    if info.ok { 0 } else { 1 }
}

fn run_cli_prove_desktop() -> i32 {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cls = w!("DriftframeProofWnd");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wallpaper_wndproc),
            hInstance: hinst.into(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let hwnd = match CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            cls,
            w!("DriftframeProof"),
            WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN | WS_DISABLED,
            0,
            0,
            64,
            64,
            None,
            None,
            hinst,
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                println!(r#"{{"ok":false,"error":"CreateWindowExW failed: {}"}}"#, e);
                return 1;
            }
        };

        let result = match attach_wallpaper_window(hwnd, None) {
            Ok(info) => {
                let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd)
                    .unwrap_or_default();
                let ex_style = windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
                ) as u32;
                let style = windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWL_STYLE,
                ) as u32;
                let hit = SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), LPARAM(0)).0;
                let ma = SendMessageW(hwnd, WM_MOUSEACTIVATE, WPARAM(0), LPARAM(0)).0;
                let parent_matches = (parent.0 as isize) == info.host_parent;
                let transparent = (ex_style & WS_EX_TRANSPARENT.0) != 0 && hit == -1;
                let no_activate = (ex_style & WS_EX_NOACTIVATE.0) != 0 && ma == 3;
                let disabled = (style & WS_DISABLED.0) != 0;
                let out = serde_json::json!({
                    "app": "Driftframe",
                    "ok": parent_matches && transparent && no_activate && disabled,
                    "mode": info.mode.as_str(),
                    "progman": format!("0x{:X}", info.progman),
                    "defview": format!("0x{:X}", info.defview),
                    "host_parent": format!("0x{:X}", info.host_parent),
                    "actual_parent": format!("0x{:X}", parent.0 as isize),
                    "workerw": info.workerw.map(|w| format!("0x{:X}", w)),
                    "bounds": { "x": info.x, "y": info.y, "w": info.width, "h": info.height },
                    "parent_matches": parent_matches,
                    "click_through_httransparent": transparent,
                    "no_activate": no_activate,
                    "ws_disabled": disabled,
                    "windows_version": windows_version_string(),
                    "ffmpeg_version": probe::ffmpeg_version(),
                });
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
                let _ = DestroyWindow(hwnd);
                restore_normal_desktop();
                if parent_matches && transparent && no_activate && disabled {
                    0
                } else {
                    1
                }
            }
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({"ok": false, "error": e})).unwrap());
                1
            }
        };
        result
    }
}

fn main() {
    lock_dll_search_to_install_dir();
    let args: Vec<String> = std::env::args().collect();
    let mut quiet = false;
    let mut cli_video: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--quiet" => quiet = true,
            "--prove-desktop" => std::process::exit(run_cli_prove_desktop()),
            "--probe" => {
                if let Some(p) = args.get(i + 1) {
                    std::process::exit(run_cli_probe(p));
                }
                std::process::exit(2);
            }
            "--video" => {
                if let Some(p) = args.get(i + 1) {
                    cli_video = Some(p.clone());
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let mutex_name = w!("Local\\DriftframeSingleInstanceMutex");
        let _mutex = CreateMutexW(None, true, mutex_name);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(existing) = FindWindowW(w!("DriftframeControlWnd"), PCWSTR::null()) {
                if !existing.0.is_null() {
                    let _ = PostMessageW(existing, WM_SHOW_UI, WPARAM(0), LPARAM(0));
                }
            }
            CoUninitialize();
            return;
        }

        let hinst = GetModuleHandleW(None).unwrap_or_default();

        // Wallpaper window behind icons
        let wp_cls = w!("DriftframeSurfaceWnd");
        let wp_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wallpaper_wndproc),
            hInstance: hinst.into(),
            lpszClassName: wp_cls,
            ..Default::default()
        };
        RegisterClassExW(&wp_wc);

        let wp_hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            wp_cls,
            w!("DriftframeSurface"),
            WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN | WS_DISABLED,
            0,
            0,
            1920,
            1080,
            None,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();

        let mut cfg = load_config();
        cfg.start_with_windows = is_start_with_windows_enabled();
        if let Some(ref v) = cli_video {
            if let Ok(valid) = validate_local_video_path(v) {
                cfg.video_path = Some(valid.to_string_lossy().to_string());
                cfg.cached_playback_path = None;
            }
        }

        let api_port = cfg.api_port;
        let monitor_pref = cfg.monitor.clone();
        let taskbar_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

        let core = Arc::new(AppCore {
            state: Mutex::new(SharedState {
                config: cfg,
                applied_probe: None,
                applied_thumb: None,
                pending: None,
                attach_info: None,
                attach_error: None,
                missing_file: false,
                manual_paused: false,
                locked_or_sleeping: false,
                fg_state: if quiet {
                    ForegroundState::Desktop
                } else {
                    ForegroundState::DriftframeUi
                },
                status_message: "Loading…".to_string(),
                api_bind: format!("127.0.0.1:{api_port}"),
                recovery_attempts: 0,
                launch_anim: LaunchAnimationStatus::default(),
                start_instant: Instant::now(),
                fg_recheck_attempt: 0,
                fg_recheck_active: false,
                fg_transitions: VecDeque::new(),
                sw_fallback_used: false,
                last_apply_error: None,
                diag_copied_until: None,
                startup_stages: {
                    let (deps_ok, _detail, missing) = check_runtime_deps();
                    let mut ss = StartupStages::default();
                    if deps_ok {
                        ss.runtime_deps = format!(
                            "ok ({}/{})",
                            REQUIRED_RUNTIME_FILES.len(),
                            REQUIRED_RUNTIME_FILES.len()
                        );
                    } else {
                        ss.runtime_deps = format!("missing: {}", missing.join(", "));
                        ss.failed_stage = Some("runtime_deps".to_string());
                        ss.error_code = Some("E_MISSING_RUNTIME".to_string());
                    }
                    ss
                },
            }),
            renderer: Mutex::new(None),
            converter: Arc::new(ConverterHandle::new()),
            ui_hwnd: Mutex::new(0),
            wp_hwnd: Mutex::new(wp_hwnd.0 as isize),
            taskbar_created_msg: taskbar_msg,
        });

        let _api_server = match load_or_create_api_token() {
            Ok(tok) => {
                let backend = Arc::new(BackendImpl {
                    core: Arc::clone(&core),
                });
                match ApiServer::start(api_port, tok, backend) {
                    Ok(srv) => {
                        core.state.lock().api_bind = srv.bind_addr().to_string();
                        Some(srv)
                    }
                    Err(e) => {
                        core.state.lock().status_message = e;
                        None
                    }
                }
            }
            Err(e) => {
                core.state.lock().status_message = e;
                None
            }
        };

        let ui_cls = w!("DriftframeControlWnd");
        let app_icon = windows::Win32::UI::WindowsAndMessaging::LoadIconW(
            hinst,
            PCWSTR(1 as *const u16),
        )
        .ok()
        .filter(|ic| !ic.0.is_null())
        .unwrap_or_default();
        let ui_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(ui_wndproc),
            hInstance: hinst.into(),
            hIcon: app_icon,
            hIconSm: app_icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: ui_cls,
            ..Default::default()
        };
        RegisterClassExW(&ui_wc);

        let ui_state = Box::new(UiState {
            core: Arc::clone(&core),
            dpi: 96,
            tab: ActiveTab::NowPlaying,
            scroll_y: 0,
            hits: Vec::new(),
            dragging_trim: None,
            trim_track_rect: RECT::default(),
            preview_player: InWindowPreview::new(),
            thumb_cache: std::collections::HashMap::new(),
            thumb_order: std::collections::VecDeque::new(),
            font_title: HFONT::default(),
            font_heading: HFONT::default(),
            font_body: HFONT::default(),
            font_body_bold: HFONT::default(),
            font_small: HFONT::default(),
            font_small_bold: HFONT::default(),
            launch_animator: LaunchAnimator::new(),
            _fg_monitor: None,
        });
        let ui_ptr = Box::into_raw(ui_state);

        let win_style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let ui_hwnd = CreateWindowExW(
            Default::default(),
            ui_cls,
            w!("Driftframe"),
            win_style,
            140,
            100,
            540,
            660,
            None,
            None,
            hinst,
            Some(ui_ptr as *const _),
        )
        .unwrap_or_default();
        *core.ui_hwnd.lock() = ui_hwnd.0 as isize;

        let _ = add_tray_icon(ui_hwnd, "Driftframe");

        // Reveal the window immediately without waiting for GPU init, video probing,
        // thumbnails, or disk reads. Controls accept input right away.
        if !quiet {
            let ui_ref = &mut *ui_ptr;
            ui_ref.launch_animator.begin_if_eligible(ui_hwnd);
            core.state.lock().launch_anim = ui_ref.launch_animator.status.clone();
            let _ = ShowWindow(ui_hwnd, SW_SHOW);
            let _ = UpdateWindow(ui_hwnd);
            let _ = SetForegroundWindow(ui_hwnd);
            core.refresh_foreground_state();
            SetTimer(ui_hwnd, TIMER_UI_REFRESH_ID, 350, None);
        } else {
            let ui_ref = &mut *ui_ptr;
            ui_ref.launch_animator.mark_quiet_startup();
            core.state.lock().launch_anim = ui_ref.launch_animator.status.clone();
            core.refresh_foreground_state();
        }

        // Attach wallpaper surface, create GPU renderer, restore saved video, and warm
        // thumbnails on a background thread so the UI never blocks on cold launch.
        let bg_core = Arc::clone(&core);
        let wp_hwnd_raw = wp_hwnd.0 as isize;
        thread::spawn(move || {
            let wp = HWND(wp_hwnd_raw as *mut _);
            let (attach_info, attach_error) =
                match attach_wallpaper_window(wp, monitor_pref.as_deref()) {
                    Ok(info) => (Some(info), None),
                    Err(e) => (None, Some(e)),
                };
            let mut d3d_err: Option<String> = None;
            let renderer = if let Some(ref info) = attach_info {
                match RendererHandle::spawn(wp, info.width as u32, info.height as u32) {
                    Ok(r) => Some(r),
                    Err(e) => {
                        d3d_err = Some(e.clone());
                        let _ = MessageBoxW(
                            HWND::default(),
                            PCWSTR(
                                wide_null(&format!("GPU renderer initialization failed:\n{e}"))
                                    .as_ptr(),
                            ),
                            w!("Driftframe"),
                            MB_OK | MB_ICONERROR,
                        );
                        None
                    }
                }
            } else {
                None
            };
            {
                let mut st = bg_core.state.lock();
                if let Some(ref info) = attach_info {
                    st.startup_stages.desktop_attach = format!("ok ({})", info.mode.as_str());
                } else if let Some(ref e) = attach_error {
                    let code = extract_error_code(e);
                    st.startup_stages.desktop_attach = format!("failed ({code})");
                    if st.startup_stages.failed_stage.is_none() {
                        st.startup_stages.failed_stage = Some("desktop_attach".to_string());
                        st.startup_stages.error_code = Some(code);
                    }
                }
                if let Some(ref de) = d3d_err {
                    let code = extract_error_code(de);
                    st.startup_stages.failed_stage = Some("d3d_init".to_string());
                    st.startup_stages.error_code = Some(code);
                    st.last_apply_error = Some(de.clone());
                }
                st.attach_info = attach_info;
                st.attach_error = attach_error.or(d3d_err);
            }
            *bg_core.renderer.lock() = renderer;
            // Ensure pause state reflects current foreground BEFORE loading video so
            // the decoder never starts ticking while Driftframe UI is in front.
            bg_core.apply_pause_state();
            bg_core.restore_saved_wallpaper();
            bg_core.refresh_first_visible_stage();
            bg_core.write_startup_log();
            let uih = HWND(*bg_core.ui_hwnd.lock() as *mut _);
            if !uih.0.is_null() {
                let _ = PostMessageW(uih, WM_API_SYNC, WPARAM(0), LPARAM(0));
            }

            let recent = bg_core.state.lock().config.recent.clone();
            let mut changed = false;
            for item in recent {
                if item.thumbnail_path.is_none() && Path::new(&item.path).is_file() {
                    if let Some(tp) = generate_thumbnail(&item.path, 0.25) {
                        let mut st = bg_core.state.lock();
                        if let Some(r) = st.config.recent.iter_mut().find(|r| r.path == item.path) {
                            r.thumbnail_path = Some(tp);
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                let cfg = bg_core.state.lock().config.clone();
                let _ = save_config(&cfg);
                let uih = HWND(*bg_core.ui_hwnd.lock() as *mut _);
                if !uih.0.is_null() {
                    let _ = PostMessageW(uih, WM_API_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = Box::from_raw(ui_ptr);
        CoUninitialize();
    }
}
