//! Cross-platform playback, foreground-pause, idle memory-release, and launch-animation policy.

use serde::Serialize;

/// Idle delay before unloading decoders/4K textures when another app stays in front.
pub const IDLE_UNLOAD_DELAY_MS: u32 = 10_000;

/// Short, capped one-shot transition recheck delays (zero continuous polling).
pub const FG_RECHECK_DELAYS_MS: [u32; 4] = [80, 120, 180, 250];

/// Bounded ring-buffer capacity for foreground transition diagnostics.
pub const MAX_FG_TRANSITIONS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForegroundState {
    /// Desktop shell surface is exposed / active.
    Desktop,
    /// Driftframe's own control window is in front (keep wallpaper renderer idle).
    DriftframeUi,
    /// Another regular app or window is in front.
    AppInFront(String),
}

impl ForegroundState {
    pub fn label(&self) -> String {
        match self {
            ForegroundState::Desktop => "desktop".to_string(),
            ForegroundState::DriftframeUi => "driftframe_ui".to_string(),
            ForegroundState::AppInFront(c) => format!("app_in_front:{c}"),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ForegroundTransition {
    pub t_ms: u64,
    pub fg_hwnd: String,
    pub fg_class: String,
    pub cloaked: u32,
    pub visible: bool,
    pub transient: bool,
    pub used_zorder_fallback: bool,
    pub recheck_attempt: u8,
    pub decision: String,
    pub pause_reason: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct PausePolicyInputs<'a> {
    pub pause_when_app_in_front: bool,
    pub pause_on_lock_or_sleep: bool,
    pub manual_paused: bool,
    pub locked_or_sleeping: bool,
    pub fullscreen_in_front: bool,
    pub fg_state: &'a ForegroundState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnloadAction {
    /// Cancel pending idle unload timer (desktop returned or already unloaded).
    Cancel,
    /// Immediately unload decoder, prebuffer, and 4K GPU textures.
    UnloadNow(String),
    /// Arm one-shot `IDLE_UNLOAD_DELAY_MS` timer before unloading.
    ArmDelayed,
}

/// Computes `(paused, reason)` obeying strict precedence:
/// lock/sleep > manual pause > app/Driftframe UI in front > playing.
/// Returning to the desktop NEVER overrides manual pause or lock/sleep.
pub fn compute_effective_pause(inputs: PausePolicyInputs<'_>) -> (bool, Option<String>) {
    if inputs.pause_on_lock_or_sleep && inputs.locked_or_sleeping {
        return (true, Some("session_locked_or_asleep".to_string()));
    }
    if inputs.manual_paused {
        return (true, Some("manual".to_string()));
    }
    if inputs.pause_when_app_in_front {
        match inputs.fg_state {
            ForegroundState::Desktop => {}
            ForegroundState::DriftframeUi => {
                return (true, Some("driftframe_in_front".to_string()));
            }
            ForegroundState::AppInFront(cls) => {
                return (true, Some(format!("app_in_front:{cls}")));
            }
        }
    }
    (false, None)
}

/// Decides whether heavy decoder/frame/texture resources should be retained,
/// scheduled for idle release, or unloaded immediately.
pub fn evaluate_unload_action(
    paused: bool,
    reason: Option<&str>,
    fullscreen_in_front: bool,
) -> UnloadAction {
    if !paused {
        return UnloadAction::Cancel;
    }
    if matches!(reason, Some("session_locked_or_asleep")) {
        return UnloadAction::UnloadNow("session_locked_or_asleep".to_string());
    }
    if fullscreen_in_front {
        return UnloadAction::UnloadNow("fullscreen_app".to_string());
    }
    UnloadAction::ArmDelayed
}

/// Pure policy check determining whether the subtle launch animation should run.
pub fn decide_launch_animation(
    quiet_startup: bool,
    already_consumed: bool,
    os_animations_enabled: bool,
) -> (bool, Option<&'static str>) {
    if quiet_startup {
        (false, Some("quiet_startup"))
    } else if already_consumed {
        (false, Some("already_played"))
    } else if !os_animations_enabled {
        (false, Some("animations_disabled"))
    } else {
        (true, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_pause_and_lock_never_overridden_by_desktop() {
        let (p, r) = compute_effective_pause(PausePolicyInputs {
            pause_when_app_in_front: true,
            pause_on_lock_or_sleep: true,
            manual_paused: true,
            locked_or_sleeping: false,
            fullscreen_in_front: false,
            fg_state: &ForegroundState::Desktop,
        });
        assert_eq!((p, r.as_deref()), (true, Some("manual")));

        let (p2, r2) = compute_effective_pause(PausePolicyInputs {
            pause_when_app_in_front: false,
            pause_on_lock_or_sleep: true,
            manual_paused: false,
            locked_or_sleeping: true,
            fullscreen_in_front: false,
            fg_state: &ForegroundState::Desktop,
        });
        assert_eq!((p2, r2.as_deref()), (true, Some("session_locked_or_asleep")));
    }

    #[test]
    fn unload_action_immediate_on_lock_or_fullscreen_delayed_otherwise() {
        assert_eq!(evaluate_unload_action(false, None, false), UnloadAction::Cancel);
        assert_eq!(
            evaluate_unload_action(true, Some("session_locked_or_asleep"), false),
            UnloadAction::UnloadNow("session_locked_or_asleep".to_string())
        );
        assert_eq!(
            evaluate_unload_action(true, Some("app_in_front:Notepad"), true),
            UnloadAction::UnloadNow("fullscreen_app".to_string())
        );
        assert_eq!(
            evaluate_unload_action(true, Some("app_in_front:Notepad"), false),
            UnloadAction::ArmDelayed
        );
    }

    #[test]
    fn launch_anim_policy() {
        assert_eq!(decide_launch_animation(true, false, true), (false, Some("quiet_startup")));
        assert_eq!(decide_launch_animation(false, true, true), (false, Some("already_played")));
        assert_eq!(decide_launch_animation(false, false, false), (false, Some("animations_disabled")));
        assert_eq!(decide_launch_animation(false, false, true), (true, None));
    }
}
