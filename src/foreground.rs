//! Event-driven Windows foreground detector.
//!
//! Uses `SetWinEventHook` for `EVENT_SYSTEM_FOREGROUND` and
//! `EVENT_SYSTEM_MINIMIZEEND` so there is ZERO continuous window-scanning loop.
//! Whenever the foreground changes, we notify our controller window with
//! `WM_FOREGROUND_CHANGED`.

use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetAncestor, GetForegroundWindow, GetParent, PostMessageW,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, GA_ROOT, WINEVENT_OUTOFCONTEXT, WM_APP,
};
use windows::core::PCWSTR;

use crate::desktop::get_window_class;

pub const WM_FOREGROUND_CHANGED: u32 = WM_APP + 25;

static NOTIFY_HWND: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForegroundState {
    /// Desktop shell surface (Progman, desktop WorkerW, SHELLDLL_DefView, FolderView).
    Desktop,
    /// Driftframe's own control/settings window is in front (keep wallpaper renderer idle).
    DriftframeUi,
    /// Any other regular app, File Explorer window, Alt+Tab switcher, etc.
    AppInFront(String),
}

unsafe extern "system" fn win_event_cb(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Only react to top-level window events (OBJID_WINDOW == 0).
    if id_object != 0 {
        return;
    }
    let target = NOTIFY_HWND.load(Ordering::Relaxed);
    if target != 0 {
        let _ = PostMessageW(
            HWND(target as *mut _),
            WM_FOREGROUND_CHANGED,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

pub struct ForegroundMonitor {
    hooks: Vec<HWINEVENTHOOK>,
}

impl ForegroundMonitor {
    pub fn start(notify_hwnd: HWND) -> Self {
        NOTIFY_HWND.store(notify_hwnd.0 as isize, Ordering::SeqCst);
        let mut hooks = Vec::new();
        unsafe {
            let h1 = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(win_event_cb),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            if !h1.0.is_null() {
                hooks.push(h1);
            }
            let h2 = SetWinEventHook(
                EVENT_SYSTEM_MINIMIZEEND,
                EVENT_SYSTEM_MINIMIZEEND,
                None,
                Some(win_event_cb),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            if !h2.0.is_null() {
                hooks.push(h2);
            }
        }
        Self { hooks }
    }
}

impl Drop for ForegroundMonitor {
    fn drop(&mut self) {
        NOTIFY_HWND.store(0, Ordering::SeqCst);
        unsafe {
            for h in self.hooks.drain(..) {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

fn is_desktop_workerw(hwnd: HWND) -> bool {
    unsafe {
        if let Ok(prog) = FindWindowW(w!("Progman"), PCWSTR::null()) {
            if !prog.0.is_null() {
                if let Ok(parent) = GetParent(hwnd) {
                    if parent == prog {
                        return true;
                    }
                }
            }
        }
        if let Ok(dv) = FindWindowExW(hwnd, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
        {
            if !dv.0.is_null() {
                return true;
            }
        }
        false
    }
}

/// Classifies the current Windows foreground window using pure class/hierarchy inspection.
/// Never scans the window list continuously.
pub fn classify_foreground_window(own_ui_hwnd: HWND) -> ForegroundState {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            // Transient null foreground (e.g., during Alt+Tab switch or lock transition).
            return ForegroundState::AppInFront("transition".to_string());
        }
        if fg == own_ui_hwnd {
            return ForegroundState::DriftframeUi;
        }
        let root = GetAncestor(fg, GA_ROOT);
        if !own_ui_hwnd.0.is_null() && root == own_ui_hwnd {
            return ForegroundState::DriftframeUi;
        }

        let cls = get_window_class(fg);
        let root_cls = if !root.0.is_null() && root != fg {
            get_window_class(root)
        } else {
            cls.clone()
        };

        if matches!(
            cls.as_str(),
            "Progman" | "SHELLDLL_DefView" | "SysListView32"
        ) {
            if cls == "SysListView32" {
                let p = GetParent(fg).unwrap_or_default();
                let pc = get_window_class(p);
                if pc == "SHELLDLL_DefView" {
                    return ForegroundState::Desktop;
                }
            } else {
                return ForegroundState::Desktop;
            }
        }
        if cls == "WorkerW" && is_desktop_workerw(fg) {
            return ForegroundState::Desktop;
        }
        if matches!(root_cls.as_str(), "Progman" | "SHELLDLL_DefView") {
            return ForegroundState::Desktop;
        }
        if root_cls == "WorkerW" && is_desktop_workerw(root) {
            return ForegroundState::Desktop;
        }

        // Everything else — including File Explorer (CabinetWClass), taskbar popups,
        // Alt+Tab switcher, small non-maximized windows, and maximized apps — pauses playback.
        let label = if !root_cls.is_empty() {
            root_cls
        } else if !cls.is_empty() {
            cls
        } else {
            "window".to_string()
        };
        ForegroundState::AppInFront(label)
    }
}

/// Event-driven check: returns true if the current foreground window is a non-shell,
/// non-Driftframe visible window covering the full bounds of its monitor (fullscreen game,
/// video player, or borderless fullscreen app). Never scans all windows continuously.
pub fn is_fullscreen_foreground(own_ui_hwnd: HWND) -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible, GWL_EXSTYLE, GWL_STYLE,
        WS_CAPTION, WS_EX_TOOLWINDOW, WS_MAXIMIZE,
    };

    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == own_ui_hwnd {
            return false;
        }
        let root = GetAncestor(fg, GA_ROOT);
        let target = if !root.0.is_null() { root } else { fg };
        if !own_ui_hwnd.0.is_null() && target == own_ui_hwnd {
            return false;
        }
        if !IsWindowVisible(target).as_bool() || IsIconic(target).as_bool() {
            return false;
        }
        let ex_style = GetWindowLongW(target, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return false;
        }
        let cls = get_window_class(target);
        if matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "SHELLDLL_DefView"
                | "SysListView32"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
        ) {
            return false;
        }
        let mut wr = RECT::default();
        if GetWindowRect(target, &mut wr).is_err() {
            return false;
        }
        let hmon = MonitorFromWindow(target, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return false;
        }
        let mr = mi.rcMonitor;
        let covers_monitor =
            wr.left <= mr.left && wr.top <= mr.top && wr.right >= mr.right && wr.bottom >= mr.bottom;
        if !covers_monitor {
            return false;
        }
        // Treat a normal maximized window with a title bar as a regular app (10s unload delay);
        // treat captionless/exclusive/borderless fullscreen windows as true fullscreen (immediate unload).
        let style = GetWindowLongW(target, GWL_STYLE) as u32;
        if (style & WS_CAPTION.0) != 0 && (style & WS_MAXIMIZE.0) != 0 {
            return false;
        }
        true
    }
}
