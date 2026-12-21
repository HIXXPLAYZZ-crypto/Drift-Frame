use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, SetForegroundWindow,
    TrackPopupMenu, IDI_APPLICATION, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
    TPM_RETURNCMD, WM_APP,
};

pub const WM_TRAYICON: u32 = WM_APP + 10;
pub const TRAY_ICON_ID: u32 = 1;

pub const ID_TRAY_OPEN: usize = 2001;
pub const ID_TRAY_TOGGLE_PAUSE: usize = 2002;
pub const ID_TRAY_QUIT: usize = 2003;

fn copy_tip(dst: &mut [u16; 128], text: &str) {
    let wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
    let n = wide.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&wide[..n]);
    dst[n] = 0;
}

pub fn add_tray_icon(hwnd: HWND, tip: &str) -> Result<(), String> {
    unsafe {
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAYICON;
        nid.hIcon = {
            let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok();
            // Load embedded Driftframe icon (resource ID 1 from winresource); fall back cleanly.
            let embedded = hinst
                .and_then(|h| LoadIconW(h, PCWSTR(1 as *const u16)).ok())
                .filter(|ic| !ic.0.is_null());
            embedded
                .or_else(|| LoadIconW(None, IDI_APPLICATION).ok())
                .unwrap_or_default()
        };
        copy_tip(&mut nid.szTip, tip);
        if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            Ok(())
        } else {
            Err("Shell_NotifyIconW(NIM_ADD) failed.".to_string())
        }
    }
}

pub fn update_tray_tip(hwnd: HWND, tip: &str) {
    unsafe {
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_TIP;
        copy_tip(&mut nid.szTip, tip);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn remove_tray_icon(hwnd: HWND) {
    unsafe {
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_ID;
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn show_tray_menu(hwnd: HWND, is_paused: bool) -> Option<usize> {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return None;
        };
        let open = wide_null("Open");
        let toggle = wide_null(if is_paused { "Resume" } else { "Pause" });
        let quit = wide_null("Quit");
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN, PCWSTR(open.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_TOGGLE_PAUSE, PCWSTR(toggle.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_QUIT, PCWSTR(quit.as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        if cmd.0 > 0 {
            Some(cmd.0 as usize)
        } else {
            None
        }
    }
}
