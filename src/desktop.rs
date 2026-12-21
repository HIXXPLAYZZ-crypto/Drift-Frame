//! Isolated Explorer desktop attachment module.
//!
//! Undocumented Windows Shell integration is confined strictly to this file.
//!
//! Supported desktop layouts:
//! 1. Windows 11 24H2+ / Build 26100+ ("Raised Desktop", including Build 26300):
//!    `SHELLDLL_DefView` and a background `WorkerW` are both direct children of
//!    `Progman`. We parent our click-through, non-activating wallpaper window to
//!    `Progman` directly *below* `SHELLDLL_DefView` in Z-order (and above the
//!    static wallpaper `WorkerW`, or inside it if needed). On teardown we only
//!    destroy our own window and never destroy Explorer's `WorkerW`.
//! 2. Classic Windows 10 / Windows 11 < 24H2:
//!    Sending undocumented message `0x052C` (wParam=`0xD`, lParam=`0x1`) to
//!    `Progman` spawns a top-level sibling `WorkerW` behind the window that
//!    hosts `SHELLDLL_DefView`. We parent our window to that `WorkerW`.
//!
//! Known limits:
//! - Relies on Explorer's `Progman` / `SHELLDLL_DefView` / `WorkerW` hierarchy
//!   and message `0x052C`, which are not officially documented Win32 contracts
//!   and may change in future Windows builds.
//! - If another desktop wallpaper app already hosts a window below
//!   `SHELLDLL_DefView`, Z-order placement relative to `SHELLDLL_DefView`
//!   places our window immediately behind the desktop icons.
//! - If attachment fails for any reason, we NEVER create a covering top-level
//!   window; the normal desktop is preserved untouched.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, InvalidateRect, RedrawWindow, HDC, HMONITOR,
    MONITORINFOEXW, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, GetParent, GetWindow, GetWindowRect,
    IsWindow, SendMessageTimeoutW, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, GWL_EXSTYLE, GWL_STYLE, GW_HWNDNEXT, SMTO_ABORTIFHUNG, SMTO_NORMAL,
    SPIF_SENDCHANGE, SPI_SETDESKWALLPAPER, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_DISABLED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

const PROGMAN_SPAWN_WORKER_MSG: u32 = 0x052C;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachMode {
    /// Windows 11 24H2+ / Build 26100+ raised desktop (child of Progman behind SHELLDLL_DefView).
    RaisedDesktopProgman,
    /// Classic Windows 10 / 11 < 24H2 (child of top-level WorkerW behind SHELLDLL_DefView).
    ClassicWorkerW,
}

impl AttachMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            AttachMode::RaisedDesktopProgman => "raised_desktop_progman",
            AttachMode::ClassicWorkerW => "classic_workerw",
        }
    }
}

#[derive(Debug, Clone)]
pub struct MonitorRect {
    pub device_name: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub is_primary: bool,
}

impl MonitorRect {
    pub fn width(&self) -> i32 {
        (self.right - self.left).max(1)
    }
    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(1)
    }
}

#[derive(Debug, Clone)]
pub struct DesktopAttachInfo {
    pub mode: AttachMode,
    pub progman: isize,
    pub defview: isize,
    pub host_parent: isize,
    pub workerw: Option<isize>,
    /// Coordinates in `host_parent` client/screen space.
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn enumerate_monitors() -> Vec<MonitorRect> {
    let mut monitors: Vec<MonitorRect> = Vec::new();
    unsafe extern "system" fn cb(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let vec = &mut *(data.0 as *mut Vec<MonitorRect>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() {
            let name_len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let name = OsString::from_wide(&info.szDevice[..name_len])
                .to_string_lossy()
                .to_string();
            let r = info.monitorInfo.rcMonitor;
            let is_primary = (info.monitorInfo.dwFlags & 1) != 0; // MONITORINFOF_PRIMARY
            vec.push(MonitorRect {
                device_name: name,
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
                is_primary,
            });
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(cb),
            LPARAM(&mut monitors as *mut _ as isize),
        );
    }
    monitors
}

pub fn select_monitor(preferred: Option<&str>) -> Option<MonitorRect> {
    let mons = enumerate_monitors();
    if let Some(name) = preferred {
        if let Some(m) = mons.iter().find(|m| m.device_name.eq_ignore_ascii_case(name)) {
            return Some(m.clone());
        }
    }
    mons.iter()
        .find(|m| m.is_primary)
        .or_else(|| mons.first())
        .cloned()
}

fn find_progman() -> Option<HWND> {
    let h = unsafe { FindWindowW(w!("Progman"), PCWSTR::null()) }.ok()?;
    if h.0.is_null() {
        None
    } else {
        Some(h)
    }
}

fn find_worker_window_classic() -> Option<(HWND, HWND)> {
    struct SearchCtx {
        defview_host: HWND,
        defview: HWND,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut SearchCtx);
        if let Ok(dv) = FindWindowExW(hwnd, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
        {
            if !dv.0.is_null() {
                ctx.defview_host = hwnd;
                ctx.defview = dv;
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut ctx = SearchCtx {
        defview_host: HWND::default(),
        defview: HWND::default(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    if ctx.defview.0.is_null() {
        return None;
    }
    let worker =
        unsafe { FindWindowExW(HWND::default(), ctx.defview_host, w!("WorkerW"), PCWSTR::null()) }
            .ok()?;
    if worker.0.is_null() {
        None
    } else {
        Some((ctx.defview, worker))
    }
}

pub fn is_valid_window(hwnd: HWND) -> bool {
    !hwnd.0.is_null() && unsafe { IsWindow(hwnd).as_bool() }
}

fn spawn_workerw(progman: HWND, wparam: usize, lparam: isize) {
    let mut result: usize = 0;
    let _ = unsafe {
        SendMessageTimeoutW(
            progman,
            PROGMAN_SPAWN_WORKER_MSG,
            WPARAM(wparam),
            LPARAM(lparam),
            SMTO_NORMAL | SMTO_ABORTIFHUNG,
            1000,
            Some(&mut result),
        )
    };
}

fn find_desktop_target_once(
    progman: HWND,
    mon: &MonitorRect,
) -> Option<DesktopAttachInfo> {
    // Mode 1: Raised Desktop (Windows 11 24H2+ / Build 26100+ / 26300).
    if let Ok(defview) =
        unsafe { FindWindowExW(progman, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()) }
    {
        if !defview.0.is_null() {
            let workerw = unsafe {
                FindWindowExW(progman, HWND::default(), w!("WorkerW"), PCWSTR::null())
            }
            .ok()
            .filter(|h| !h.0.is_null());

            let mut pr = RECT::default();
            let _ = unsafe { GetWindowRect(progman, &mut pr) };
            let x = mon.left - pr.left;
            let y = mon.top - pr.top;

            return Some(DesktopAttachInfo {
                mode: AttachMode::RaisedDesktopProgman,
                progman: progman.0 as isize,
                defview: defview.0 as isize,
                host_parent: progman.0 as isize,
                workerw: workerw.map(|h| h.0 as isize),
                x,
                y,
                width: mon.width(),
                height: mon.height(),
            });
        }
    }

    // Mode 2: Classic Desktop (Windows 10 1809-22H2 / Windows 11 < 24H2).
    if let Some((defview, workerw)) = find_worker_window_classic() {
        let mut wr = RECT::default();
        let _ = unsafe { GetWindowRect(workerw, &mut wr) };
        let x = mon.left - wr.left;
        let y = mon.top - wr.top;
        return Some(DesktopAttachInfo {
            mode: AttachMode::ClassicWorkerW,
            progman: progman.0 as isize,
            defview: defview.0 as isize,
            host_parent: workerw.0 as isize,
            workerw: Some(workerw.0 as isize),
            x,
            y,
            width: mon.width(),
            height: mon.height(),
        });
    }

    None
}

fn is_window_below_sibling(upper: HWND, candidate: HWND) -> bool {
    unsafe {
        let mut cur = GetWindow(upper, GW_HWNDNEXT).unwrap_or_default();
        let mut steps = 0usize;
        while !cur.0.is_null() && steps < 256 {
            if cur == candidate {
                return true;
            }
            cur = GetWindow(cur, GW_HWNDNEXT).unwrap_or_default();
            steps += 1;
        }
    }
    false
}

pub fn probe_desktop_target(preferred_monitor: Option<&str>) -> Result<DesktopAttachInfo, String> {
    let progman = find_progman().ok_or_else(|| {
        "E_PROGMAN_NOT_FOUND: Explorer Progman window not found. Desktop may not be initialized."
            .to_string()
    })?;

    let mon = select_monitor(preferred_monitor)
        .ok_or_else(|| "E_NO_MONITOR: No active display monitor found.".to_string())?;

    // Ask Explorer to ensure the desktop WorkerW layer exists (undocumented message).
    // Route A: wParam=0xD, lParam=0x1 (Windows 10 1903+ & Windows 11).
    spawn_workerw(progman, 0xD, 0x1);
    if let Some(info) = find_desktop_target_once(progman, &mon) {
        return Ok(info);
    }

    // Route B fallback: wParam=0, lParam=0 (older Windows 10 builds such as 1809 LTSC
    // or freshly restarted Explorer shells).
    spawn_workerw(progman, 0, 0);
    if let Some(info) = find_desktop_target_once(progman, &mon) {
        return Ok(info);
    }

    Err(
        "E_DEFVIEW_NOT_FOUND: Could not locate SHELLDLL_DefView / WorkerW desktop attachment host."
            .to_string(),
    )
}

/// Attaches an already-created wallpaper window behind desktop icons with
/// click-through, disabled input, and non-activating styles.
pub fn attach_wallpaper_window(
    hwnd: HWND,
    preferred_monitor: Option<&str>,
) -> Result<DesktopAttachInfo, String> {
    if !is_valid_window(hwnd) {
        return Err("E_TARGET_INVALID: Wallpaper surface window is no longer valid.".to_string());
    }
    let info = probe_desktop_target(preferred_monitor)?;
    let host = HWND(info.host_parent as *mut _);
    let defview = HWND(info.defview as *mut _);

    unsafe {
        if !is_valid_window(host) {
            return Err(
                "E_HOST_INVALID: Desktop host window became invalid before attachment."
                    .to_string(),
            );
        }

        // Convert to disabled child window so it never steals clicks or keyboard focus.
        let style = (WS_CHILD.0 | WS_CLIPSIBLINGS.0 | WS_CLIPCHILDREN.0 | WS_DISABLED.0) as isize;
        let ex_style = (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0) as isize;

        let _ = ShowWindow(hwnd, SW_HIDE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style);

        let prev = SetParent(hwnd, host);
        if prev.is_err() {
            // Revert to non-visible popup so we never cover the user's desktop.
            SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as isize);
            return Err(
                "E_SETPARENT_FAILED: SetParent to desktop host failed; normal desktop preserved."
                    .to_string(),
            );
        }

        let insert_after = match info.mode {
            AttachMode::RaisedDesktopProgman => defview,
            AttachMode::ClassicWorkerW => HWND::default(),
        };

        SetWindowPos(
            hwnd,
            insert_after,
            info.x,
            info.y,
            info.width,
            info.height,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        )
        .map_err(|e| format!("E_SETWINDOWPOS_FAILED: SetWindowPos on desktop host failed: {e}"))?;

        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        // Verify attachment really placed us under the intended host and behind icons.
        let actual_parent = GetParent(hwnd).unwrap_or_default();
        if actual_parent != host {
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = SetParent(hwnd, HWND::default());
            SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as isize);
            return Err(
                "E_PARENT_VERIFY_FAILED: Attached parent did not match desktop host; desktop preserved."
                    .to_string(),
            );
        }
        if info.mode == AttachMode::RaisedDesktopProgman
            && !is_window_below_sibling(defview, hwnd)
        {
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = SetParent(hwnd, HWND::default());
            SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as isize);
            return Err(
                "E_ZORDER_VERIFY_FAILED: Wallpaper window was not placed behind desktop icons; desktop preserved."
                    .to_string(),
            );
        }
    }

    Ok(info)
}

/// Ensures our attached window remains directly behind `SHELLDLL_DefView` (no duplicates).
pub fn refresh_wallpaper_bounds(
    hwnd: HWND,
    info: &DesktopAttachInfo,
    preferred_monitor: Option<&str>,
) -> Result<DesktopAttachInfo, String> {
    if !is_valid_window(hwnd) {
        return Err("E_TARGET_INVALID: Wallpaper surface window is no longer valid.".to_string());
    }
    let host = HWND(info.host_parent as *mut _);
    if !is_valid_window(host) {
        return attach_wallpaper_window(hwnd, preferred_monitor);
    }
    let mon = select_monitor(preferred_monitor)
        .ok_or_else(|| "E_NO_MONITOR: No active display monitor found.".to_string())?;
    let mut hr = RECT::default();
    let _ = unsafe { GetWindowRect(host, &mut hr) };
    let x = mon.left - hr.left;
    let y = mon.top - hr.top;
    let insert_after = match info.mode {
        AttachMode::RaisedDesktopProgman => HWND(info.defview as *mut _),
        AttachMode::ClassicWorkerW => HWND::default(),
    };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            insert_after,
            x,
            y,
            mon.width(),
            mon.height(),
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
        );
    }
    let mut updated = info.clone();
    updated.x = x;
    updated.y = y;
    updated.width = mon.width();
    updated.height = mon.height();
    Ok(updated)
}

/// Forces Explorer to repaint the normal desktop wallpaper after our window closes.
pub fn restore_normal_desktop() {
    unsafe {
        if let Some(progman) = find_progman() {
            let _ = InvalidateRect(progman, None, BOOL(1));
            let _ = RedrawWindow(
                progman,
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
        }
        // Ask Windows to re-broadcast the current desktop wallpaper without changing it.
        let _ = SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            None,
            SPIF_SENDCHANGE,
        );
    }
}

pub fn get_window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    OsString::from_wide(&buf[..len as usize])
        .to_string_lossy()
        .to_string()
}
