//! Pure calculations and admission for selected-clip fade controls.
use crate::fade_handle_geometry::Handle;
use hex_project::ClipFade;

const FADE_STEP_MILLISECONDS: u64 = 5;

pub fn fade_step_frames(sample_rate: u32) -> u64 {
    ((u64::from(sample_rate) * FADE_STEP_MILLISECONDS + 500) / 1_000).max(1)
}

pub fn fade_ms(frames: u64, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    ((u128::from(frames) * 1_000 + u128::from(sample_rate) / 2) / u128::from(sample_rate)) as u64
}

pub fn fade_edit_admitted(
    opening_project: bool,
    close_prompt_open: bool,
    worker_requests_pending: usize,
    pending_requests: usize,
) -> bool {
    !opening_project && !close_prompt_open && worker_requests_pending == 0 && pending_requests == 0
}

pub fn fade_is_inherited(fade: ClipFade, duration: u64) -> bool {
    fade.offset() != 0 || fade.span() != duration
}

pub fn compact_fade_time(milliseconds: u64) -> String {
    if milliseconds < 1_000 {
        format!("{milliseconds}ms")
    } else if milliseconds < 10_000 {
        let tenths = milliseconds.saturating_add(50) / 100;
        format!("{}.{:01}s", tenths / 10, tenths % 10)
    } else if milliseconds < 1_000_000 {
        format!("{}s", milliseconds / 1_000)
    } else {
        let tenths = milliseconds.saturating_add(50_000) / 100_000;
        format!("{}.{:01}ks", tenths / 10, tenths % 10)
    }
}

/// Format a crisp lowercase live readout while dragging a clip or event fade handle.
/// Sub-10ms non-zero lengths include tenth-of-a-millisecond precision so subtle
/// de-click fades (`2.5ms`, `4.0ms`) read cleanly during `Shift` fine drags.
pub fn fade_handle_readout(fade: ClipFade, handle: Handle, sample_rate: u32) -> String {
    match handle {
        Handle::InTop | Handle::InBottom | Handle::OutTop | Handle::OutBottom => {
            let out = matches!(handle, Handle::OutTop | Handle::OutBottom);
            let arrow = if out { "↘" } else { "↗" };
            let frames = if out { fade.fade_out() } else { fade.fade_in() };
            let formatted = if sample_rate == 0 || frames == 0 {
                "0ms".to_owned()
            } else {
                let tenths_ms = ((u128::from(frames) * 10_000 + u128::from(sample_rate) / 2)
                    / u128::from(sample_rate)) as u64;
                if tenths_ms < 100 {
                    format!("{}.{:01}ms", tenths_ms / 10, tenths_ms % 10)
                } else {
                    compact_fade_time(fade_ms(frames, sample_rate))
                }
            };
            format!("{arrow} {formatted}")
        }
        Handle::InCurve | Handle::OutCurve => {
            let out = handle == Handle::OutCurve;
            let curve = if out {
                fade.out_curve()
            } else {
                fade.in_curve()
            };
            let position = if out {
                fade.out_position()
            } else {
                fade.in_position()
            };
            if !fade.ramp_is_curved(out) {
                "linear".to_owned()
            } else if curve == 0
                && position == 500
                && fade.curve_laws()[usize::from(out)] == ClipFade::DEFAULT_S_CURVE
            {
                "s-curve".to_owned()
            } else {
                // Positive bend lowers the midpoint (concave); negate so + reads convex/bright
                // and percentage maps [-500..500] cleanly onto [-100%..+100%].
                let pct = (i32::from(-curve).clamp(-500, 500) * 100
                    + if -curve >= 0 { 250 } else { -250 })
                    / 500;
                let sign = if pct > 0 { "+" } else { "" };
                if position == 500 {
                    format!("curve {sign}{pct}%")
                } else {
                    let pos_pct = (u32::from(position) + 5) / 10;
                    format!("curve {sign}{pct}% · {pos_pct}%")
                }
            }
        }
    }
}

pub fn fade_edit_block_reason(
    opening_project: bool,
    close_prompt_open: bool,
    worker_requests_pending: usize,
    pending_requests: usize,
) -> Option<&'static str> {
    if opening_project {
        Some("fade edit waits for project loading")
    } else if close_prompt_open {
        Some("fade edit waits for the close prompt")
    } else if worker_requests_pending != 0 || pending_requests != 0 {
        Some("fade edit waits for pending project work")
    } else {
        None
    }
}

pub fn adjusted_fades(
    current: u64,
    opposite: u64,
    duration: u64,
    step: u64,
    increase: bool,
) -> Option<(u64, u64)> {
    if duration == 0 {
        return None;
    }
    let next = if increase {
        current.saturating_add(step).min(duration)
    } else {
        current.saturating_sub(step).min(duration)
    };
    Some((next, opposite.min(duration)))
}

#[cfg(test)]
mod tests {
    use super::{
        adjusted_fades, compact_fade_time, fade_edit_admitted, fade_edit_block_reason,
        fade_handle_readout, fade_is_inherited, fade_ms, fade_step_frames,
    };
    use crate::fade_handle_geometry::Handle;

    #[test]
    fn fade_step_and_readouts_use_project_sample_rate() {
        assert_eq!(fade_step_frames(48_000), 240);
        assert_eq!(fade_step_frames(44_100), 221);
        assert_eq!(fade_step_frames(1), 1);
        assert_eq!(fade_ms(240, 48_000), 5);
        assert_eq!(fade_ms(u64::MAX, 0), 0);
    }

    #[test]
    fn fade_edit_rejects_open_close_and_queued_or_inflight_work() {
        assert!(fade_edit_admitted(false, false, 0, 0));
        assert!(!fade_edit_admitted(true, false, 0, 0));
        assert!(!fade_edit_admitted(false, true, 0, 0));
        assert!(!fade_edit_admitted(false, false, 1, 0));
        assert!(!fade_edit_admitted(false, false, 0, 1));
        assert_eq!(
            fade_edit_block_reason(false, false, 1, 0),
            Some("fade edit waits for pending project work")
        );
    }

    #[test]
    fn readouts_stay_compact_with_full_precision_available_elsewhere() {
        assert_eq!(compact_fade_time(100), "100ms");
        assert_eq!(compact_fade_time(1_250), "1.3s");
        assert_eq!(compact_fade_time(12_000), "12s");
        assert_eq!(compact_fade_time(1_250_000), "1.3ks");
    }

    #[test]
    fn fade_adjustments_clamp_both_lengths_to_the_local_clip() {
        assert_eq!(
            adjusted_fades(900, 800, 1_000, 240, true),
            Some((1_000, 800))
        );
        assert_eq!(
            adjusted_fades(1_500, 1_200, 1_000, 240, false),
            Some((1_000, 1_000))
        );
        assert_eq!(adjusted_fades(0, 200, 1_000, 240, false), Some((0, 200)));
    }

    #[test]
    fn split_envelope_domain_is_marked_in_the_readout() {
        let inherited = hex_project::ClipFade::new(1_000, 400, 600, 500).unwrap();
        let reanchored = hex_project::ClipFade::new(600, 0, 600, 500).unwrap();
        assert!(fade_is_inherited(inherited, 600));
        assert!(!fade_is_inherited(reanchored, 600));
    }

    #[test]
    fn live_fade_handle_readout_formats_lengths_and_curves() {
        let zero = hex_project::ClipFade::neutral(48_000).unwrap();
        assert_eq!(fade_handle_readout(zero, Handle::InTop, 48_000), "↗ 0ms");
        assert_eq!(fade_handle_readout(zero, Handle::OutTop, 48_000), "↘ 0ms");

        let short = hex_project::ClipFade::new(48_000, 0, 120, 6_000).unwrap();
        assert_eq!(fade_handle_readout(short, Handle::InTop, 48_000), "↗ 2.5ms");
        assert_eq!(
            fade_handle_readout(short, Handle::OutTop, 48_000),
            "↘ 125ms"
        );
        assert_eq!(
            fade_handle_readout(short, Handle::InCurve, 48_000),
            "linear"
        );

        let scurve = short.with_curve_laws([hex_project::ClipFade::DEFAULT_S_CURVE; 2]);
        assert_eq!(
            fade_handle_readout(scurve, Handle::InCurve, 48_000),
            "s-curve"
        );

        let bent = short
            .with_shape(0, 0, -250, 500)
            .unwrap()
            .with_curve_positions(500, 750)
            .unwrap();
        assert_eq!(
            fade_handle_readout(bent, Handle::InCurve, 48_000),
            "curve +50%"
        );
        assert_eq!(
            fade_handle_readout(bent, Handle::OutCurve, 48_000),
            "curve -100% · 75%"
        );
    }
}
