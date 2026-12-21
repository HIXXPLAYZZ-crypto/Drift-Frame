//! Subtle one-shot launch animation for the Driftframe main content area.
//!
//! Specification:
//! - First visible open per app process only (never on tab switches, restore
//!   from minimize, reopen from tray, or `--quiet` silent sign-in startup).
//! - Animates ONLY the main content area (below the fixed tab bar) from
//!   0.88 opacity and +6 px downward offset (DPI-scaled) to final position
//!   over 180 ms using cubic ease-out (`1 - (1 - t)^3`).
//! - Title bar, window bounds, and top tab bar stay completely fixed.
//! - Skips immediately when Windows "Animation effects" / Reduce Motion is off
//!   (`SPI_GETCLIENTAREAANIMATION` == FALSE).
//! - Zero new dependencies; software premultiplied RGB blend onto a 32-bit DIB
//!   takes < 0.3 ms per frame.

use serde::Serialize;
use std::time::Instant;
use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, SetTimer, SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
};

pub const LAUNCH_ANIM_DURATION_MS: f64 = 180.0;
pub const LAUNCH_ANIM_START_OPACITY: f64 = 0.88;
pub const LAUNCH_ANIM_START_OFFSET_PX: f64 = 6.0;
pub const TIMER_LAUNCH_ANIM_ID: usize = 3;
pub const LAUNCH_ANIM_INTERVAL_MS: u32 = 16;

#[derive(Debug, Clone, Serialize)]
pub struct LaunchAnimationStatus {
    pub consumed: bool,
    pub played: bool,
    pub active: bool,
    pub timer_running: bool,
    pub skipped_reason: Option<String>,
    pub windows_animations_enabled: bool,
    pub duration_ms: u32,
    pub start_opacity: f64,
    pub start_offset_px: f64,
    pub current_opacity: f64,
    pub current_offset_px: f64,
    pub progress: f64,
    pub ticks: u64,
}

impl Default for LaunchAnimationStatus {
    fn default() -> Self {
        Self {
            consumed: false,
            played: false,
            active: false,
            timer_running: false,
            skipped_reason: None,
            windows_animations_enabled: true,
            duration_ms: LAUNCH_ANIM_DURATION_MS as u32,
            start_opacity: LAUNCH_ANIM_START_OPACITY,
            start_offset_px: LAUNCH_ANIM_START_OFFSET_PX,
            current_opacity: 1.0,
            current_offset_px: 0.0,
            progress: 1.0,
            ticks: 0,
        }
    }
}

/// Cubic ease-out with clamping: zero overshoot, zero bounce.
pub fn ease_out_cubic(t: f64) -> f64 {
    let x = t.clamp(0.0, 1.0);
    let inv = 1.0 - x;
    1.0 - inv * inv * inv
}

/// Returns `(opacity, offset_px_at_96dpi, done)`.
pub fn evaluate_frame(elapsed_ms: f64) -> (f64, f64, bool) {
    let t = (elapsed_ms / LAUNCH_ANIM_DURATION_MS).clamp(0.0, 1.0);
    let e = ease_out_cubic(t);
    let opacity = LAUNCH_ANIM_START_OPACITY + (1.0 - LAUNCH_ANIM_START_OPACITY) * e;
    let offset_px = LAUNCH_ANIM_START_OFFSET_PX * (1.0 - e);
    let done = elapsed_ms >= LAUNCH_ANIM_DURATION_MS;
    (opacity, offset_px, done)
}

/// Pure policy check determining whether the launch animation should run.
pub fn decide_launch_animation(
    quiet_startup: bool,
    already_consumed: bool,
    windows_animations_enabled: bool,
) -> (bool, Option<&'static str>) {
    if quiet_startup {
        (false, Some("quiet_startup"))
    } else if already_consumed {
        (false, Some("already_played"))
    } else if !windows_animations_enabled {
        (false, Some("animations_disabled"))
    } else {
        (true, None)
    }
}

/// Queries Windows' "Animation effects" / Reduce Motion setting (`SPI_GETCLIENTAREAANIMATION`).
pub fn windows_client_animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    unsafe {
        let ok = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut _ as *mut _),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        if ok.is_ok() {
            enabled != 0
        } else {
            // If query fails, fail safe by respecting reduced motion (skip animation).
            false
        }
    }
}

pub struct LaunchAnimator {
    start_instant: Option<Instant>,
    pub status: LaunchAnimationStatus,
}

impl LaunchAnimator {
    pub fn new() -> Self {
        Self {
            start_instant: None,
            status: LaunchAnimationStatus::default(),
        }
    }

    pub fn mark_quiet_startup(&mut self) {
        let win_anim = windows_client_animations_enabled();
        self.status.windows_animations_enabled = win_anim;
        self.status.consumed = true;
        self.status.played = false;
        self.status.active = false;
        self.status.timer_running = false;
        self.status.skipped_reason = Some("quiet_startup".to_string());
        self.status.current_opacity = 1.0;
        self.status.current_offset_px = 0.0;
        self.status.progress = 1.0;
    }

    /// Starts the one-shot launch animation lazily on the first visible open per process.
    /// `start_instant` and the 16 ms timer are latched on the FIRST `WM_PAINT` so window
    /// creation and DWM mapping latency never eat into the 180 ms ease-out animation.
    pub fn begin_if_eligible(&mut self, _hwnd: windows::Win32::Foundation::HWND) -> bool {
        let win_anim = windows_client_animations_enabled();
        self.status.windows_animations_enabled = win_anim;
        let (should_run, reason) = decide_launch_animation(false, self.status.consumed, win_anim);
        self.status.consumed = true;

        if !should_run {
            self.status.active = false;
            self.status.timer_running = false;
            if self.status.skipped_reason.is_none() {
                self.status.skipped_reason = reason.map(str::to_string);
            }
            self.status.current_opacity = 1.0;
            self.status.current_offset_px = 0.0;
            self.status.progress = 1.0;
            return false;
        }

        let (op, off, _) = evaluate_frame(0.0);
        self.start_instant = None; // Latched on first WM_PAINT!
        self.status.played = true;
        self.status.active = true;
        self.status.timer_running = false;
        self.status.skipped_reason = None;
        self.status.current_opacity = op;
        self.status.current_offset_px = off;
        self.status.progress = 0.0;
        true
    }

    /// Called at the start of `paint_ui`. If armed and not yet started, latches
    /// `start_instant = Instant::now()` and starts the 16 ms timer so frame 0 renders
    /// at the exact spec starting state (0.88 opacity, +6 px downward offset).
    pub fn on_paint_start(&mut self, hwnd: windows::Win32::Foundation::HWND) {
        if self.status.active && self.start_instant.is_none() {
            self.start_instant = Some(Instant::now());
            self.status.timer_running = true;
            unsafe {
                SetTimer(hwnd, TIMER_LAUNCH_ANIM_ID, LAUNCH_ANIM_INTERVAL_MS, None);
            }
        }
    }

    /// Advances the animation on a `TIMER_LAUNCH_ANIM_ID` tick.
    /// Automatically kills the timer and settles cleanly when elapsed >= 180 ms.
    pub fn on_tick(&mut self, hwnd: windows::Win32::Foundation::HWND) -> bool {
        if !self.status.active {
            self.stop(hwnd);
            return false;
        }
        self.status.ticks += 1;
        let elapsed_ms = self
            .start_instant
            .map(|s| s.elapsed().as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let (op, off, done) = evaluate_frame(elapsed_ms);
        self.status.current_opacity = op;
        self.status.current_offset_px = off;
        self.status.progress = (elapsed_ms / LAUNCH_ANIM_DURATION_MS).clamp(0.0, 1.0);
        if done {
            self.stop(hwnd);
            return true; // paint final settled frame
        }
        true
    }

    /// Stops animation ticks immediately (on completion, window hide, minimize, or destroy).
    pub fn stop(&mut self, hwnd: windows::Win32::Foundation::HWND) {
        if self.status.timer_running {
            unsafe {
                let _ = KillTimer(hwnd, TIMER_LAUNCH_ANIM_ID);
            }
        }
        self.status.active = false;
        self.status.timer_running = false;
        self.status.current_opacity = 1.0;
        self.status.current_offset_px = 0.0;
        self.status.progress = 1.0;
        self.start_instant = None;
    }

    /// Returns `(opacity, offset_px_scaled)` if currently animating.
    pub fn active_transform(&self, dpi: u32) -> Option<(f64, i32)> {
        if !self.status.active {
            return None;
        }
        let elapsed_ms = self
            .start_instant
            .map(|s| s.elapsed().as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let (op, off, done) = evaluate_frame(elapsed_ms);
        if done {
            return None;
        }
        let scaled = (off * dpi as f64 / 96.0).round() as i32;
        Some((op, scaled))
    }
}

/// Composites ONLY the content region `[content_y .. h)` from `src_dc` onto `dst_dc`,
/// shifted downward by `offset_y` pixels and blended over solid `bg` at `opacity`.
/// Leaves `[0 .. content_y)` (top tab bar / chrome) completely untouched and fixed.
pub unsafe fn blend_content_region(
    dst_dc: HDC,
    src_dc: HDC,
    w: i32,
    h: i32,
    content_y: i32,
    bg: COLORREF,
    opacity: f64,
    offset_y: i32,
) {
    let region_h = h - content_y;
    if w <= 0 || region_h <= 0 {
        return;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -region_h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(dib): Result<HBITMAP, _> =
        CreateDIBSection(dst_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    else {
        let _ = BitBlt(
            dst_dc,
            0,
            content_y + offset_y,
            w,
            region_h - offset_y,
            src_dc,
            0,
            content_y,
            SRCCOPY,
        );
        return;
    };
    if bits_ptr.is_null() {
        let _ = DeleteObject(dib);
        return;
    }

    let tmp_dc = CreateCompatibleDC(dst_dc);
    let old = SelectObject(tmp_dc, dib);
    let _ = BitBlt(tmp_dc, 0, 0, w, region_h, src_dc, 0, content_y, SRCCOPY);

    // COLORREF is 0x00BBGGRR; DIB BI_RGB 32-bit pixel bytes are [B, G, R, A].
    let bg_r = (bg.0 & 0xFF) as u32;
    let bg_g = ((bg.0 >> 8) & 0xFF) as u32;
    let bg_b = ((bg.0 >> 16) & 0xFF) as u32;

    let alpha = (opacity.clamp(0.0, 1.0) * 256.0).round() as u32;
    let inv = 256 - alpha;
    let px_count = (w as usize) * (region_h as usize);
    let bytes = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, px_count * 4);

    for px in bytes.chunks_exact_mut(4) {
        px[0] = ((px[0] as u32 * alpha + bg_b * inv) >> 8) as u8;
        px[1] = ((px[1] as u32 * alpha + bg_g * inv) >> 8) as u8;
        px[2] = ((px[2] as u32 * alpha + bg_r * inv) >> 8) as u8;
        px[3] = 255;
    }

    // Clip to region below fixed tab bar; bottom rows simply clip naturally.
    let copy_h = (region_h - offset_y).max(0);
    if copy_h > 0 {
        let _ = BitBlt(dst_dc, 0, content_y + offset_y, w, copy_h, tmp_dc, 0, 0, SRCCOPY);
    }

    SelectObject(tmp_dc, old);
    let _ = DeleteDC(tmp_dc);
    let _ = DeleteObject(dib);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_out_curve_monotonic_no_bounce() {
        let mut prev = -0.01;
        for i in 0..=180 {
            let t = i as f64 / 180.0;
            let e = ease_out_cubic(t);
            assert!(e >= prev, "ease_out_cubic must be monotonic");
            assert!((0.0..=1.0).contains(&e), "must not overshoot/bounce");
            prev = e;
        }
        assert!((ease_out_cubic(0.0) - 0.0).abs() < 1e-9);
        assert!((ease_out_cubic(1.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn frame_endpoints_match_spec() {
        let (op0, off0, done0) = evaluate_frame(0.0);
        assert!((op0 - 0.88).abs() < 1e-6);
        assert!((off0 - 6.0).abs() < 1e-6);
        assert!(!done0);

        let (op_mid, off_mid, done_mid) = evaluate_frame(90.0);
        assert!(op_mid > 0.96 && op_mid < 1.0, "ease-out should be fast early: {op_mid}");
        assert!(off_mid > 0.0 && off_mid < 1.5, "offset should mostly settle by midpoint: {off_mid}");
        assert!(!done_mid);

        let (op1, off1, done1) = evaluate_frame(180.0);
        assert!((op1 - 1.0).abs() < 1e-6);
        assert!((off1 - 0.0).abs() < 1e-6);
        assert!(done1);
    }

    #[test]
    fn policy_skips_quiet_reopen_and_reduced_motion() {
        assert_eq!(decide_launch_animation(true, false, true), (false, Some("quiet_startup")));
        assert_eq!(decide_launch_animation(false, true, true), (false, Some("already_played")));
        assert_eq!(decide_launch_animation(false, false, false), (false, Some("animations_disabled")));
        assert_eq!(decide_launch_animation(false, false, true), (true, None));
    }
}
