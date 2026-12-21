//! Event-driven Windows foreground detector.
//!
//! Uses `SetWinEventHook` for `EVENT_SYSTEM_FOREGROUND` and
//! `EVENT_SYSTEM_MINIMIZEEND` so there is ZERO continuous window-scanning loop.
//! Whenever the foreground changes, we notify our controller window with
//! `WM_FOREGROUND_CHANGED`.

use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetAncestor, GetForegroundWindow, GetParent, GetTopWindow,
    GetWindow, GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible, PostMessageW,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, GA_ROOT, GWL_EXSTYLE, GW_HWNDNEXT,
    WINEVENT_OUTOFCONTEXT, WM_APP, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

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

#[derive(Debug, Clone)]
pub struct ForegroundClassification {
    pub state: ForegroundState,
    pub fg_hwnd: isize,
    pub fg_class: String,
    pub cloaked: u32,
    pub visible: bool,
    pub transient: bool,
    pub used_zorder_fallback: bool,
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

fn get_window_cloaked(hwnd: HWND) -> u32 {
    unsafe {
        let mut cloaked: u32 = 0;
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if hr.is_ok() {
            cloaked
        } else {
            0
        }
    }
}

fn is_transient_shell_class(cls: &str) -> bool {
    matches!(
        cls,
        "ForegroundStaging"
            | "XamlExplorerHostIslandWindow"
            | "MultitaskingViewFrame"
            | "TaskListThumbnailWnd"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "DV2ControlHost"
            | "TopLevelWindowForOverflowXamlIsland"
            | "EdgeUiInputTopWndClass"
            | "EdgeUiInputWndClass"
    )
}

fn is_desktop_class(hwnd: HWND, cls: &str) -> bool {
    unsafe {
        if matches!(cls, "Progman" | "SHELLDLL_DefView") {
            return true;
        }
        if cls == "SysListView32" {
            let p = GetParent(hwnd).unwrap_or_default();
            if get_window_class(p) == "SHELLDLL_DefView" {
                return true;
            }
        }
        if cls == "WorkerW" && is_desktop_workerw(hwnd) {
            return true;
        }
        false
    }
}

/// Single event-triggered Z-order pass used ONLY when the foreground window is null,
/// invisible, DWM-cloaked (e.g. Windows 11 notification CoreWindow after closing the last
/// app with X), or a transient shell surface. Never called continuously.
fn find_top_visible_surface(own_ui_hwnd: HWND) -> ForegroundState {
    unsafe {
        let mut cur = match GetTopWindow(None) {
            Ok(h) => h,
            Err(_) => return ForegroundState::Desktop,
        };
        let mut steps = 0usize;
        while !cur.0.is_null() && steps < 512 {
            steps += 1;
            let next = GetWindow(cur, GW_HWNDNEXT).unwrap_or_default();

            if !IsWindowVisible(cur).as_bool() || IsIconic(cur).as_bool() {
                cur = next;
                continue;
            }
            if get_window_cloaked(cur) != 0 {
                cur = next;
                continue;
            }

            if !own_ui_hwnd.0.is_null() && cur == own_ui_hwnd {
                return ForegroundState::DriftframeUi;
            }

            let cls = get_window_class(cur);
            if cls == "DriftframeSurfaceWnd" {
                cur = next;
                continue;
            }
            if is_desktop_class(cur, &cls) {
                // Reached the desktop layer without hitting any visible app above it.
                return ForegroundState::Desktop;
            }
            if is_transient_shell_class(&cls) {
                cur = next;
                continue;
            }

            let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
            if (ex & WS_EX_TOOLWINDOW.0) != 0 {
                cur = next;
                continue;
            }
            if (ex & WS_EX_TRANSPARENT.0) != 0 && (ex & WS_EX_LAYERED.0) != 0 {
                cur = next;
                continue;
            }

            let mut wr = RECT::default();
            if GetWindowRect(cur, &mut wr).is_err() {
                cur = next;
                continue;
            }
            let w = wr.right - wr.left;
            let h = wr.bottom - wr.top;
            if w < 64 || h < 64 {
                cur = next;
                continue;
            }

            // Found a real visible, uncloaked, non-shell top-level window above the desktop.
            let label = if !cls.is_empty() {
                cls
            } else {
                "window".to_string()
            };
            return ForegroundState::AppInFront(label);
        }
        ForegroundState::Desktop
    }
}

/// Detailed foreground classifier invoked strictly on foreground/session events or
/// a short, capped transition recheck.
pub fn classify_foreground_detailed(own_ui_hwnd: HWND) -> ForegroundClassification {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            // Transient null foreground (e.g. closing last window, Alt+Tab, or lock transition).
            let fallback = find_top_visible_surface(own_ui_hwnd);
            return ForegroundClassification {
                state: fallback,
                fg_hwnd: 0,
                fg_class: "null".to_string(),
                cloaked: 0,
                visible: false,
                transient: true,
                used_zorder_fallback: true,
            };
        }

        let root = GetAncestor(fg, GA_ROOT);
        let target = if !root.0.is_null() { root } else { fg };
        let fg_cls = get_window_class(fg);
        let root_cls = if target != fg {
            get_window_class(target)
        } else {
            fg_cls.clone()
        };
        let label_cls = if !root_cls.is_empty() {
            root_cls.clone()
        } else {
            fg_cls.clone()
        };

        if !own_ui_hwnd.0.is_null() && (fg == own_ui_hwnd || target == own_ui_hwnd) {
            return ForegroundClassification {
                state: ForegroundState::DriftframeUi,
                fg_hwnd: target.0 as isize,
                fg_class: label_cls,
                cloaked: 0,
                visible: true,
                transient: false,
                used_zorder_fallback: false,
            };
        }

        let cloaked = get_window_cloaked(target).max(get_window_cloaked(fg));
        let visible = IsWindowVisible(target).as_bool() && !IsIconic(target).as_bool();

        if is_desktop_class(fg, &fg_cls) || is_desktop_class(target, &root_cls) {
            return ForegroundClassification {
                state: ForegroundState::Desktop,
                fg_hwnd: target.0 as isize,
                fg_class: label_cls,
                cloaked,
                visible,
                transient: false,
                used_zorder_fallback: false,
            };
        }

        let is_shell_transient = is_transient_shell_class(&fg_cls)
            || is_transient_shell_class(&root_cls);

        let ex_style = GetWindowLongW(target, GWL_EXSTYLE) as u32;
        let is_tool_window = (ex_style & WS_EX_TOOLWINDOW.0) != 0;
        let mut wr = RECT::default();
        let is_tiny_or_empty = if GetWindowRect(target, &mut wr).is_ok() {
            (wr.right - wr.left) < 64 || (wr.bottom - wr.top) < 64
        } else {
            false
        };

        // Windows 11 quirk: closing the last foreground window with X often leaves
        // GetForegroundWindow() pointing at ShellExperienceHost's Windows.UI.Core.CoreWindow
        // ("New notification", 396x22) — sometimes cloaked (clk=2) and sometimes momentarily
        // uncloaked (clk=0) — or a hidden/staging/tool window.
        // Inspect the real visible Z-order stack once so we resume when the desktop
        // is truly exposed, while staying paused if a real app is still visible behind it.
        if cloaked != 0 || !visible || is_shell_transient || is_tool_window || is_tiny_or_empty {
            let fallback = find_top_visible_surface(own_ui_hwnd);
            return ForegroundClassification {
                state: fallback,
                fg_hwnd: target.0 as isize,
                fg_class: label_cls,
                cloaked,
                visible,
                transient: true,
                used_zorder_fallback: true,
            };
        }

        // Everything else — including File Explorer (CabinetWClass), small non-maximized
        // windows, and maximized apps — pauses playback immediately.
        let label = if !label_cls.is_empty() {
            label_cls.clone()
        } else {
            "window".to_string()
        };
        ForegroundClassification {
            state: ForegroundState::AppInFront(label),
            fg_hwnd: target.0 as isize,
            fg_class: label_cls,
            cloaked,
            visible,
            transient: false,
            used_zorder_fallback: false,
        }
    }
}

/// Convenience wrapper returning just the classified `ForegroundState`.
#[allow(dead_code)]
pub fn classify_foreground_window(own_ui_hwnd: HWND) -> ForegroundState {
    classify_foreground_detailed(own_ui_hwnd).state
}

/// Event-driven check: returns true if the current foreground window is a non-shell,
/// non-Driftframe visible, uncloaked window covering the full bounds of its monitor
/// (fullscreen game, video player, or borderless fullscreen app).
pub fn is_fullscreen_foreground(own_ui_hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, WS_CAPTION, WS_MAXIMIZE};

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
        if get_window_cloaked(target) != 0 {
            return false;
        }
        let ex_style = GetWindowLongW(target, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return false;
        }
        let cls = get_window_class(target);
        if is_desktop_class(target, &cls) || is_transient_shell_class(&cls) {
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
