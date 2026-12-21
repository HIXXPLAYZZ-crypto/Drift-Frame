#![windows_subsystem = "windows"]

//! Self-contained per-user Windows 11 x64 installer for Driftframe.
//!
//! Payload format appended to the end of `Driftframe-Setup.exe`:
//!   [zip bytes: payload_len]
//!   [sha256 digest of zip bytes: 32 bytes]
//!   [payload_len: u64 little-endian]
//!   [magic: b"DFSFX001" (8 bytes)]
//!
//! Zero admin rights required; installs to `%LOCALAPPDATA%\Programs\Driftframe\`,
//! registers a reversible entry in Windows Installed Apps (HKCU Uninstall),
//! creates Start Menu shortcut (and optional Desktop shortcut), and supports
//! `--silent` / `/S` and `--uninstall`.

use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, InvalidateRect, LineTo, MoveToEx, RoundRect, SelectObject, SetBkMode, SetTextColor,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, HFONT, PAINTSTRUCT, PS_SOLID,
    TRANSPARENT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{IShellLinkW, SHChangeNotify, ShellLink, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    LoadCursorW, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassExW, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
    MSG, SW_SHOW, WM_APP, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN,
    WM_PAINT, WNDCLASSEXW, WS_CAPTION, WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_OVERLAPPED,
    WS_SYSMENU,
};

const MAGIC: &[u8; 8] = b"DFSFX001";
const FOOTER_LEN: u64 = 32 + 8 + 8;
const APP_VERSION: &str = "0.1.0";
const APP_EXE_NAME: &str = "LiveWallpaper.exe";
const CREATE_NO_WINDOW: u32 = 0x08000000;
const WM_PROGRESS: u32 = WM_APP + 50;

const UNINSTALL_KEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Driftframe";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

const C_BG: COLORREF = rgb(0x14, 0x14, 0x14);
const C_CARD: COLORREF = rgb(0x1E, 0x1E, 0x1E);
const C_BTN: COLORREF = rgb(0x24, 0x24, 0x24);
const C_BORDER: COLORREF = rgb(0x46, 0x46, 0x46);
const C_WHITE: COLORREF = rgb(0xF2, 0xF2, 0xF2);
const C_BLACK: COLORREF = rgb(0x12, 0x12, 0x12);
const C_MUTED: COLORREF = rgb(0x9A, 0x9A, 0x9A);
const C_TRACK: COLORREF = rgb(0x30, 0x30, 0x30);
const C_ERR: COLORREF = rgb(0xE0, 0x80, 0x80);

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn install_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Programs").join("Driftframe")
}

fn start_menu_shortcut() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Driftframe.lnk")
}

fn desktop_shortcut() -> PathBuf {
    let base = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Desktop").join("Driftframe.lnk")
}

fn read_embedded_payload() -> Result<Vec<u8>, String> {
    let exe_path =
        std::env::current_exe().map_err(|e| format!("Failed to locate installer executable: {e}"))?;
    let mut f =
        File::open(&exe_path).map_err(|e| format!("Failed to open installer executable: {e}"))?;
    let file_len = f
        .metadata()
        .map_err(|e| format!("Failed to read installer metadata: {e}"))?
        .len();
    if file_len < FOOTER_LEN {
        return Err("Installer payload is missing or corrupted (too small).".to_string());
    }

    f.seek(SeekFrom::End(-(FOOTER_LEN as i64)))
        .map_err(|e| format!("Seek failed: {e}"))?;
    let mut footer = [0u8; 48];
    f.read_exact(&mut footer)
        .map_err(|e| format!("Failed to read payload footer: {e}"))?;
    if &footer[40..48] != MAGIC {
        return Err("Installer payload signature not found. Please re-download Driftframe-Setup.exe.".to_string());
    }

    let expected_sha: [u8; 32] = footer[0..32].try_into().unwrap();
    let payload_len = u64::from_le_bytes(footer[32..40].try_into().unwrap());
    if payload_len == 0 || payload_len + FOOTER_LEN > file_len {
        return Err("Installer payload length is invalid.".to_string());
    }

    f.seek(SeekFrom::End(-((FOOTER_LEN + payload_len) as i64)))
        .map_err(|e| format!("Seek to payload failed: {e}"))?;
    let mut buf = vec![0u8; payload_len as usize];
    f.read_exact(&mut buf)
        .map_err(|e| format!("Failed to read installer payload: {e}"))?;

    let actual_sha = Sha256::digest(&buf);
    if actual_sha.as_slice() != expected_sha {
        return Err("Installer integrity check (SHA-256) failed. The file may be corrupted or incomplete.".to_string());
    }
    Ok(buf)
}

fn stop_running_app() {
    let _ = Command::new("taskkill.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/IM", APP_EXE_NAME, "/F"])
        .status();
    std::thread::sleep(std::time::Duration::from_millis(250));
}

fn create_shortcut(lnk_path: &Path, target: &Path, work_dir: &Path, desc: &str) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance(ShellLink) failed: {e}"))?;
        let wt = wide_null(&target.to_string_lossy());
        let wd = wide_null(&work_dir.to_string_lossy());
        let wdesc = wide_null(desc);
        let _ = link.SetPath(PCWSTR(wt.as_ptr()));
        let _ = link.SetWorkingDirectory(PCWSTR(wd.as_ptr()));
        let _ = link.SetDescription(PCWSTR(wdesc.as_ptr()));
        let _ = link.SetIconLocation(PCWSTR(wt.as_ptr()), 0);

        let pf: IPersistFile = link
            .cast()
            .map_err(|e| format!("IPersistFile cast failed: {e}"))?;
        if let Some(parent) = lnk_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let wl = wide_null(&lnk_path.to_string_lossy());
        pf.Save(PCWSTR(wl.as_ptr()), true)
            .map_err(|e| format!("Failed to save shortcut {}: {e}", lnk_path.display()))?;
        Ok(())
    }
}

fn reg_set_sz(hkey: HKEY, name: &str, value: &str) -> Result<(), String> {
    let wn = wide_null(name);
    let wv = wide_null(value);
    let bytes = unsafe { std::slice::from_raw_parts(wv.as_ptr() as *const u8, wv.len() * 2) };
    unsafe {
        RegSetValueExW(hkey, PCWSTR(wn.as_ptr()), 0, REG_SZ, Some(bytes))
            .ok()
            .map_err(|e| format!("Registry write failed for {name}: {e}"))
    }
}

fn reg_set_dword(hkey: HKEY, name: &str, val: u32) -> Result<(), String> {
    let wn = wide_null(name);
    let bytes = val.to_le_bytes();
    unsafe {
        RegSetValueExW(hkey, PCWSTR(wn.as_ptr()), 0, REG_DWORD, Some(&bytes))
            .ok()
            .map_err(|e| format!("Registry write failed for {name}: {e}"))
    }
}

fn register_uninstaller(dir: &Path, total_bytes: u64) -> Result<(), String> {
    let uninst_exe = dir.join("Uninstall-Driftframe.exe");
    let self_exe = std::env::current_exe().map_err(|e| format!("Cannot locate installer: {e}"))?;
    let _ = fs::copy(&self_exe, &uninst_exe);

    let wk = wide_null(UNINSTALL_KEY);
    let mut hkey = HKEY::default();
    let mut disp = windows::Win32::System::Registry::REG_CREATE_KEY_DISPOSITION(0);
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wk.as_ptr()),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            Some(&mut disp),
        )
        .ok()
        .map_err(|e| format!("Failed to register uninstall key: {e}"))?;
    }

    let app_exe = dir.join(APP_EXE_NAME);
    let uninst_cmd = format!("\"{}\" --uninstall", uninst_exe.display());
    let kb = ((total_bytes / 1024) as u32).max(1);

    let res = (|| {
        reg_set_sz(hkey, "DisplayName", "Driftframe")?;
        reg_set_sz(hkey, "DisplayVersion", APP_VERSION)?;
        reg_set_sz(hkey, "Publisher", "Driftframe")?;
        reg_set_sz(hkey, "InstallLocation", &dir.to_string_lossy())?;
        reg_set_sz(hkey, "DisplayIcon", &app_exe.to_string_lossy())?;
        reg_set_sz(hkey, "UninstallString", &uninst_cmd)?;
        reg_set_dword(hkey, "NoModify", 1)?;
        reg_set_dword(hkey, "NoRepair", 1)?;
        reg_set_dword(hkey, "EstimatedSize", kb)?;
        Ok(())
    })();
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res
}

fn perform_install(
    create_desktop_icon: bool,
    mut on_progress: impl FnMut(f32, &str),
) -> Result<PathBuf, String> {
    on_progress(5.0, "Verifying installer integrity…");
    let zip_bytes = read_embedded_payload()?;

    on_progress(15.0, "Closing any running Driftframe instance…");
    stop_running_app();

    let dir = install_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;

    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| format!("Invalid installer archive: {e}"))?;
    let total = archive.len().max(1);
    let mut total_bytes: u64 = 0;

    for i in 0..total {
        let mut file = archive
            .by_index(i)
            .map_err(|e| format!("Archive read error: {e}"))?;
        let Some(rel) = file.enclosed_name().map(|p| p.to_path_buf()) else {
            return Err("Refused unsafe path inside archive.".to_string());
        };
        let out_path = dir.join(&rel);
        let pct = 18.0 + (i as f32 / total as f32) * 70.0;
        on_progress(pct, &format!("Extracting {}…", rel.display()));

        if file.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("Failed to create directory {}: {e}", out_path.display()))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
            }
            let mut out = File::create(&out_path)
                .map_err(|e| format!("Failed to write {}: {e}", out_path.display()))?;
            let n = io::copy(&mut file, &mut out)
                .map_err(|e| format!("Failed to extract {}: {e}", out_path.display()))?;
            total_bytes += n;
        }
    }

    on_progress(91.0, "Creating Start Menu shortcut…");
    let app_exe = dir.join(APP_EXE_NAME);
    let _ = create_shortcut(
        &start_menu_shortcut(),
        &app_exe,
        &dir,
        "Driftframe — Live Video Wallpaper",
    );
    if create_desktop_icon {
        let _ = create_shortcut(
            &desktop_shortcut(),
            &app_exe,
            &dir,
            "Driftframe — Live Video Wallpaper",
        );
    }

    on_progress(96.0, "Registering Windows Installed Apps entry…");
    let _ = register_uninstaller(&dir, total_bytes);

    // Refresh Windows shell icon cache so Explorer & shortcuts pick up the Driftframe icon immediately.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }

    on_progress(100.0, "Driftframe installed successfully.");
    Ok(app_exe)
}

fn perform_uninstall() -> Result<(), String> {
    stop_running_app();

    // Remove startup entry if present
    unsafe {
        let wk = wide_null(RUN_KEY);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wk.as_ptr()), 0, KEY_SET_VALUE, &mut hkey)
            .is_ok()
        {
            let _ = RegDeleteValueW(hkey, w!("Driftframe"));
            let _ = RegCloseKey(hkey);
        }
        // Remove Uninstall registry entry
        let uk = wide_null(UNINSTALL_KEY);
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(uk.as_ptr()));
    }

    let _ = fs::remove_file(start_menu_shortcut());
    let _ = fs::remove_file(desktop_shortcut());

    let dir = install_dir();
    if dir.exists() {
        // Schedule deletion of the install directory after this process exits.
        // Use raw_arg with outer quotes omitted so cmd.exe handles spaces cleanly.
        use std::os::windows::process::CommandExt as _;
        let raw = format!(
            "/C \"ping -n 3 127.0.0.1 >nul & rmdir /s /q \"\"{}\"\"\"",
            dir.display()
        );
        let _ = Command::new("cmd.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .current_dir(std::env::temp_dir())
            .raw_arg(raw)
            .spawn();
    }
    Ok(())
}

#[derive(Clone)]
struct ProgressState {
    phase: Phase,
    progress: f32,
    message: String,
    installed_exe: Option<PathBuf>,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ready,
    Installing,
    Done,
    Failed,
}

struct InstallerUi {
    dpi: u32,
    create_desktop: bool,
    launch_after: bool,
    shared: Arc<Mutex<ProgressState>>,
    btn_primary: RECT,
    chk_desktop: RECT,
    chk_launch: RECT,
    font_title: HFONT,
    font_body: HFONT,
    font_body_bold: HFONT,
    font_small: HFONT,
}

impl InstallerUi {
    fn s(&self, px: i32) -> i32 {
        (px * self.dpi as i32) / 96
    }
}

fn make_font(face: &str, px: i32, weight: i32) -> HFONT {
    let wf = wide_null(face);
    unsafe { CreateFontW(-px, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, PCWSTR(wf.as_ptr())) }
}

unsafe fn draw_round(dc: windows::Win32::Graphics::Gdi::HDC, r: RECT, rad: i32, fill: COLORREF, border: Option<COLORREF>) {
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border.unwrap_or(fill));
    let ob = SelectObject(dc, br);
    let op = SelectObject(dc, pen);
    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, rad, rad);
    SelectObject(dc, ob);
    SelectObject(dc, op);
    let _ = DeleteObject(br);
    let _ = DeleteObject(pen);
}

unsafe fn draw_checkbox(dc: windows::Win32::Graphics::Gdi::HDC, r: RECT, checked: bool, rad: i32) {
    draw_round(dc, r, rad, if checked { C_WHITE } else { C_BTN }, Some(C_BORDER));
    if checked {
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        let pen = CreatePen(PS_SOLID, 2, C_BLACK);
        let old = SelectObject(dc, pen);
        let _ = MoveToEx(dc, r.left + w / 4, r.top + h / 2, None);
        let _ = LineTo(dc, r.left + (w * 7) / 16, r.top + (h * 3) / 4);
        let _ = LineTo(dc, r.left + (w * 4) / 5, r.top + h / 4);
        SelectObject(dc, old);
        let _ = DeleteObject(pen);
    }
}

unsafe fn draw_txt(dc: windows::Win32::Graphics::Gdi::HDC, text: &str, mut r: RECT, font: HFONT, col: COLORREF, flags: u32) {
    let mut w = wide_null(text);
    w.pop();
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, col);
    let old = SelectObject(dc, font);
    DrawTextW(
        dc,
        &mut w,
        &mut r,
        windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(flags | DT_SINGLELINE.0 | 0x00000800),
    );
    SelectObject(dc, old);
}

fn pt_in(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

fn apply_immersive_dark_mode(hwnd: HWND) {
    let dark: i32 = 1;
    unsafe {
        // Attribute 20 works on Windows 10 20H1 (19041)+ and Windows 11;
        // Attribute 19 works on Windows 10 1809-1909 (17763-18363).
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

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
        hwnd,
        windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
    ) as *mut InstallerUi;

    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
        let p = cs.lpCreateParams as *mut InstallerUi;
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            p as isize,
        );
        let ui = &mut *p;
        ui.dpi = GetDpiForWindow(hwnd).max(96);
        ui.font_title = make_font("Segoe UI", ui.s(24), 600);
        ui.font_body = make_font("Segoe UI", ui.s(13), 400);
        ui.font_body_bold = make_font("Segoe UI", ui.s(13), 600);
        ui.font_small = make_font("Segoe UI", ui.s(12), 400);
        apply_immersive_dark_mode(hwnd);
        return LRESULT(0);
    }

    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ui = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PROGRESS => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            let pad = ui.s(24);

            let bg = CreateSolidBrush(C_BG);
            FillRect(dc, &rc, bg);
            let _ = DeleteObject(bg);

            let st = ui.shared.lock().unwrap().clone();

            draw_txt(
                dc,
                "Install Driftframe",
                RECT { left: pad, top: pad, right: w - pad, bottom: pad + ui.s(34) },
                ui.font_title,
                C_WHITE,
                DT_LEFT.0 | DT_VCENTER.0,
            );
            draw_txt(
                dc,
                "Native Windows 10/11 x64 live video wallpaper · Per-user install (no admin required)",
                RECT { left: pad, top: pad + ui.s(34), right: w - pad, bottom: pad + ui.s(54) },
                ui.font_small,
                C_MUTED,
                DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
            );

            // Install location card
            let card_r = RECT { left: pad, top: pad + ui.s(68), right: w - pad, bottom: pad + ui.s(124) };
            draw_round(dc, card_r, ui.s(8), C_CARD, Some(C_BORDER));
            draw_txt(
                dc,
                "Install folder",
                RECT { left: card_r.left + ui.s(14), top: card_r.top + ui.s(8), right: card_r.right - ui.s(14), bottom: card_r.top + ui.s(26) },
                ui.font_small,
                C_MUTED,
                DT_LEFT.0 | DT_VCENTER.0,
            );
            draw_txt(
                dc,
                &install_dir().to_string_lossy(),
                RECT { left: card_r.left + ui.s(14), top: card_r.top + ui.s(28), right: card_r.right - ui.s(14), bottom: card_r.bottom - ui.s(8) },
                ui.font_body,
                C_WHITE,
                DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
            );

            // Checkboxes
            let cy1 = card_r.bottom + ui.s(18);
            let cb_sz = ui.s(16);
            ui.chk_desktop = RECT { left: pad, top: cy1, right: w - pad, bottom: cy1 + ui.s(22) };
            let box1 = RECT { left: pad, top: cy1 + ui.s(3), right: pad + cb_sz, bottom: cy1 + ui.s(3) + cb_sz };
            draw_checkbox(dc, box1, ui.create_desktop, ui.s(3));
            draw_txt(
                dc,
                "Create Desktop shortcut",
                RECT { left: box1.right + ui.s(10), top: cy1, right: w - pad, bottom: cy1 + ui.s(22) },
                ui.font_body,
                C_WHITE,
                DT_LEFT.0 | DT_VCENTER.0,
            );

            let cy2 = cy1 + ui.s(30);
            ui.chk_launch = RECT { left: pad, top: cy2, right: w - pad, bottom: cy2 + ui.s(22) };
            let box2 = RECT { left: pad, top: cy2 + ui.s(3), right: pad + cb_sz, bottom: cy2 + ui.s(3) + cb_sz };
            draw_checkbox(dc, box2, ui.launch_after, ui.s(3));
            draw_txt(
                dc,
                "Launch Driftframe when finished",
                RECT { left: box2.right + ui.s(10), top: cy2, right: w - pad, bottom: cy2 + ui.s(22) },
                ui.font_body,
                C_WHITE,
                DT_LEFT.0 | DT_VCENTER.0,
            );

            // Progress bar & status message
            let pb_y = cy2 + ui.s(42);
            let pb_h = ui.s(6);
            let track_r = RECT { left: pad, top: pb_y, right: w - pad, bottom: pb_y + pb_h };
            let tbr = CreateSolidBrush(C_TRACK);
            FillRect(dc, &track_r, tbr);
            let _ = DeleteObject(tbr);
            let fill_w = ((track_r.right - track_r.left) as f32 * (st.progress / 100.0).clamp(0.0, 1.0)) as i32;
            if fill_w > 0 {
                let fbr = CreateSolidBrush(C_WHITE);
                FillRect(dc, &RECT { left: pad, top: pb_y, right: pad + fill_w, bottom: pb_y + pb_h }, fbr);
                let _ = DeleteObject(fbr);
            }
            let msg_text = st.error.as_deref().unwrap_or(&st.message);
            draw_txt(
                dc,
                msg_text,
                RECT { left: pad, top: pb_y + ui.s(10), right: w - pad, bottom: pb_y + ui.s(30) },
                ui.font_small,
                if st.phase == Phase::Failed { C_ERR } else { C_MUTED },
                DT_LEFT.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0,
            );

            // Primary action button
            let bw = ui.s(130);
            let bh = ui.s(34);
            ui.btn_primary = RECT {
                left: w - pad - bw,
                top: h - pad - bh,
                right: w - pad,
                bottom: h - pad,
            };
            let lbl = match st.phase {
                Phase::Ready => "Install",
                Phase::Installing => "Installing…",
                Phase::Done => "Finish",
                Phase::Failed => "Close",
            };
            draw_round(dc, ui.btn_primary, ui.s(6), C_WHITE, None);
            draw_txt(dc, lbl, ui.btn_primary, ui.font_body_bold, C_BLACK, DT_CENTER.0 | DT_VCENTER.0);

            let _ = EndPaint(hwnd, &mut ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let phase = ui.shared.lock().unwrap().phase;
            if phase == Phase::Ready {
                if pt_in(&ui.chk_desktop, x, y) {
                    ui.create_desktop = !ui.create_desktop;
                    let _ = InvalidateRect(hwnd, None, false);
                } else if pt_in(&ui.chk_launch, x, y) {
                    ui.launch_after = !ui.launch_after;
                    let _ = InvalidateRect(hwnd, None, false);
                } else if pt_in(&ui.btn_primary, x, y) {
                    let shared = Arc::clone(&ui.shared);
                    let create_desk = ui.create_desktop;
                    let hval = hwnd.0 as isize;
                    {
                        let mut s = shared.lock().unwrap();
                        s.phase = Phase::Installing;
                        s.progress = 2.0;
                        s.message = "Starting installation…".to_string();
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                    thread::spawn(move || {
                        let sh_cb = Arc::clone(&shared);
                        let res = perform_install(create_desk, |pct, msg| {
                            let mut s = sh_cb.lock().unwrap();
                            s.progress = pct;
                            s.message = msg.to_string();
                            drop(s);
                            let _ = PostMessageW(HWND(hval as *mut _), WM_PROGRESS, WPARAM(0), LPARAM(0));
                        });
                        let mut s = shared.lock().unwrap();
                        match res {
                            Ok(exe) => {
                                s.phase = Phase::Done;
                                s.progress = 100.0;
                                s.installed_exe = Some(exe);
                                s.message = "Installed cleanly. Ready to launch.".to_string();
                            }
                            Err(ref e) => {
                                s.phase = Phase::Failed;
                                s.error = Some(e.to_string());
                            }
                        }
                        drop(s);
                        let _ = PostMessageW(HWND(hval as *mut _), WM_PROGRESS, WPARAM(0), LPARAM(0));
                    });
                }
            } else if phase == Phase::Done && pt_in(&ui.btn_primary, x, y) {
                if ui.launch_after {
                    if let Some(exe) = ui.shared.lock().unwrap().installed_exe.clone() {
                        if let Some(dir) = exe.parent() {
                            let _ = Command::new(&exe).current_dir(dir).spawn();
                        }
                    }
                }
                let _ = DestroyWindow(hwnd);
            } else if phase == Phase::Failed && pt_in(&ui.btn_primary, x, y) {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if ui.shared.lock().unwrap().phase != Phase::Installing {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let silent = args.iter().any(|a| a == "--silent" || a.eq_ignore_ascii_case("/S"));
    let uninstall = args.iter().any(|a| a == "--uninstall" || a.eq_ignore_ascii_case("/uninstall"));
    let no_desktop = args.iter().any(|a| a == "--no-desktop-shortcut");

    if uninstall {
        let res = perform_uninstall();
        if !silent {
            unsafe {
                match res {
                    Ok(()) => {
                        let _ = MessageBoxW(
                            HWND::default(),
                            w!("Driftframe has been uninstalled."),
                            w!("Driftframe"),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                    Err(ref e) => {
                        let wmsg = wide_null(&e);
                        let _ = MessageBoxW(HWND::default(), PCWSTR(wmsg.as_ptr()), w!("Driftframe Uninstall Error"), MB_OK | MB_ICONERROR);
                    }
                }
            }
        }
        std::process::exit(if res.is_ok() { 0 } else { 1 });
    }

    if silent {
        let res = perform_install(!no_desktop, |_p, _m| {});
        if let Err(e) = res {
            eprintln!("Install failed: {e}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cls = w!("DriftframeInstallerWnd");
        let app_icon = windows::Win32::UI::WindowsAndMessaging::LoadIconW(
            hinst,
            PCWSTR(1 as *const u16),
        )
        .ok()
        .filter(|ic| !ic.0.is_null())
        .unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hIcon: app_icon,
            hIconSm: app_icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let ui = Box::new(InstallerUi {
            dpi: 96,
            create_desktop: true,
            launch_after: true,
            shared: Arc::new(Mutex::new(ProgressState {
                phase: Phase::Ready,
                progress: 0.0,
                message: "Ready to install Driftframe.".to_string(),
                installed_exe: None,
                error: None,
            })),
            btn_primary: RECT::default(),
            chk_desktop: RECT::default(),
            chk_launch: RECT::default(),
            font_title: HFONT::default(),
            font_body: HFONT::default(),
            font_body_bold: HFONT::default(),
            font_small: HFONT::default(),
        });
        let ui_ptr = Box::into_raw(ui);

        let hwnd = CreateWindowExW(
            Default::default(),
            cls,
            w!("Driftframe Setup"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN,
            220,
            180,
            520,
            340,
            None,
            None,
            hinst,
            Some(ui_ptr as *const _),
        )
        .unwrap_or_default();
        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = Box::from_raw(ui_ptr);
    }
}
