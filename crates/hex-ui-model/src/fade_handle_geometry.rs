//! Geometry and edits for clip fade handles, independent of pointer capture.
use hex_project::ClipFade;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    InTop,
    InBottom,
    InCurve,
    OutTop,
    OutBottom,
    OutCurve,
}
impl Handle {
    pub fn curve_side(self) -> Option<bool> {
        match self {
            Self::InCurve => Some(false),
            Self::OutCurve => Some(true),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::InTop => "fade-in-top",
            Self::InBottom => "fade-in-bottom",
            Self::InCurve => "fade-in-curve",
            Self::OutTop => "fade-out-top",
            Self::OutBottom => "fade-out-bottom",
            Self::OutCurve => "fade-out-curve",
        }
    }
}
// Curve motion retains subframe precision; endpoint lengths still round to frames.
pub fn edited_fade(fade: ClipFade, handle: Handle, frames: f64, bend: i16) -> Option<ClipFade> {
    if !frames.is_finite() {
        return None;
    }
    let whole_frames = frames.round() as i128;
    let span = fade.span();
    let mut fade_in = fade.fade_in().min(span);
    let mut fade_out = fade.fade_out().min(span);
    let mut in_curve = fade.in_curve();
    let mut out_curve = fade.out_curve();
    let mut in_position = fade.in_position();
    let mut out_position = fade.out_position();
    // Bottom anchors stay fixed at clip corners (`in_start = 0`,
    // `out_end_offset = 0`, `offset = 0`). The top handles push each other:
    // the dragged ramp reaches the opposite corner and the other ramp gives
    // way. Recomputing from the drag's original fade springs the pushed ramp
    // back to, and no further than, its pre-drag length when the same gesture
    // reverses.
    let body = span;
    match handle {
        Handle::InTop => {
            fade_in = i128::from(fade_in)
                .saturating_add(whole_frames)
                .clamp(0, i128::from(body)) as u64;
            fade_out = fade_out.min(body - fade_in);
        }
        Handle::OutTop => {
            fade_out = i128::from(fade_out)
                .saturating_sub(whole_frames)
                .clamp(0, i128::from(body)) as u64;
            fade_in = fade_in.min(body - fade_out);
        }
        Handle::InBottom | Handle::OutBottom => return None,
        Handle::InCurve | Handle::OutCurve => {
            let out = handle == Handle::OutCurve;
            let curve = if out { &mut out_curve } else { &mut in_curve };
            // The diamond stays between channel centers (central half of body).
            // Opening a legacy bend never changes it. An explicit horizontal
            // edit fits hidden extremes to the visible ordinate, so all four
            // corners remain reachable without moving the diamond vertically.
            if bend != 0 {
                let control = (*curve).clamp(-500, 500);
                let next = control.saturating_add(bend).clamp(-500, 500);
                // Legacy bends can lie beyond the visual band. Start movement
                // from the visible edge, with no dead zone or outward-only edit.
                if next != control || *curve == control {
                    *curve = next;
                }
            }
            if frames != 0.0 {
                *curve = (*curve).clamp(-500, 500);
            }
            let length = if out { fade_out } else { fade_in };
            let changed = if out {
                out_curve != fade.out_curve()
            } else {
                in_curve != fade.in_curve()
            };
            if length > 1 && (frames != 0.0 || changed) {
                let original = fade.position_at_gain(out, curve_handle_gain(fade, out))?;
                let target = (original + frames / (length - 1) as f64).clamp(0.001, 0.999);
                // Explicit edits use the bounded ordinate, whose mapped half
                // progress is the canonical horizontal position.
                let position = (target * 1000.0).round().clamp(1.0, 999.0) as u16;
                if out {
                    out_position = position;
                } else {
                    in_position = position;
                }
            }
        }
    }
    ClipFade::new(span, 0, fade_in, fade_out)
        .ok()?
        .with_shape(0, 0, in_curve, out_curve)
        .ok()?
        .with_curve_positions(in_position, out_position)
        .ok()?
        .with_endpoint_floors(fade.in_floor(), fade.out_floor())
        .ok()
        .map(|next| {
            next.with_curve_laws(fade.curve_laws())
                .with_new_ramp_defaults(fade)
        })
}

/// Adjust a bottom fade handle's vertical gain floor (`0..=1000` thousandths of
/// unity) without moving clip/event horizontal edges.
pub fn edited_bottom_floor(fade: ClipFade, handle: Handle, floor_delta: i16) -> Option<ClipFade> {
    let (in_floor, out_floor) = match handle {
        Handle::InBottom => (
            (i32::from(fade.in_floor()) + i32::from(floor_delta)).clamp(0, 1000) as u16,
            fade.out_floor(),
        ),
        Handle::OutBottom => (
            fade.in_floor(),
            (i32::from(fade.out_floor()) + i32::from(floor_delta)).clamp(0, 1000) as u16,
        ),
        _ => return None,
    };
    let span = fade.span();
    ClipFade::new(span, 0, fade.fade_in().min(span), fade.fade_out().min(span))
        .ok()?
        .with_shape(0, 0, fade.in_curve(), fade.out_curve())
        .ok()?
        .with_curve_positions(fade.in_position(), fade.out_position())
        .ok()?
        .with_endpoint_floors(in_floor, out_floor)
        .ok()
        .map(|next| next.with_curve_laws(fade.curve_laws()))
}

/// Sensitivity multiplier when `Shift` fine-adjustment is held during a fade drag.
pub const FINE_FADE_DRAG_SCALE: f64 = 0.2;

/// Continuous pointer-delta accumulator for smooth coarse/fine (`Shift`) fade drags.
///
/// Accumulates incremental pointer movement scaled by `1.0` (coarse) or
/// [`FINE_FADE_DRAG_SCALE`] (when `fine` is held), so toggling `Shift` mid-drag
/// never causes a visual jump while preserving exact reversal to the drag origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FadeDragPrecision {
    last_x: f64,
    last_y: f64,
    accum_dx: f64,
    accum_dy: f64,
}

impl FadeDragPrecision {
    pub fn new(origin_x: f64, origin_y: f64) -> Self {
        Self {
            last_x: origin_x,
            last_y: origin_y,
            accum_dx: 0.0,
            accum_dy: 0.0,
        }
    }

    /// Advance to `(x, y)` using coarse (`fine = false`) or fine (`fine = true`)
    /// sensitivity and return the cumulative effective `(dx, dy)`.
    /// Non-finite inputs are ignored without mutating accumulated state.
    pub fn update(&mut self, x: f64, y: f64, fine: bool) -> Option<(f64, f64)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let step_x = x - self.last_x;
        let step_y = y - self.last_y;
        if !step_x.is_finite() || !step_y.is_finite() {
            return None;
        }
        self.last_x = x;
        self.last_y = y;
        let scale = if fine { FINE_FADE_DRAG_SCALE } else { 1.0 };
        let next_dx = self.accum_dx + step_x * scale;
        let next_dy = self.accum_dy + step_y * scale;
        if next_dx.is_finite() && next_dy.is_finite() {
            self.accum_dx = next_dx;
            self.accum_dy = next_dy;
        }
        Some((self.accum_dx, self.accum_dy))
    }

    pub fn delta(self) -> (f64, f64) {
        (self.accum_dx, self.accum_dy)
    }
}

/// Canonical double-click reset for a corner-anchored clip or event fade handle:
/// - `InCurve` / `OutCurve`: straightens that ramp to linear (`curve = 0`, `position = 500`,
///   `Linear` law) whenever the ramp is curved (either default S-curve or user-bent).
/// - `InTop` / `OutTop`: resets only that ramp's length and vertical floor to `0` while
///   preserving the opposite ramp and its curve shape.
/// - `InBottom` / `OutBottom`: resets that bottom handle's lifted vertical floor back to `0`
///   (re-locking it to the bottom edge), or returns `None` when already at `0`.
pub fn double_click_fade(fade: ClipFade, handle: Handle) -> Option<ClipFade> {
    let span = fade.span();
    match handle {
        Handle::InCurve | Handle::OutCurve => {
            let out = handle == Handle::OutCurve;
            if !fade.ramp_is_curved(out) {
                return None;
            }
            let next = fade.straighten_ramp(out);
            (next != fade).then_some(next)
        }
        Handle::InTop | Handle::OutTop => {
            let out = handle == Handle::OutTop;
            let current_len = if out { fade.fade_out() } else { fade.fade_in() };
            let current_floor = if out {
                fade.out_floor()
            } else {
                fade.in_floor()
            };
            if current_len == 0 && current_floor == 0 && !fade.ramp_is_curved(out) {
                return None;
            }
            let (fade_in, fade_out) = if out {
                (fade.fade_in().min(span), 0)
            } else {
                (0, fade.fade_out().min(span))
            };
            let (in_floor, out_floor) = if out {
                (fade.in_floor(), 0)
            } else {
                (0, fade.out_floor())
            };
            let next = ClipFade::new(span, 0, fade_in, fade_out)
                .ok()?
                .with_shape(0, 0, fade.in_curve(), fade.out_curve())
                .ok()?
                .with_curve_positions(fade.in_position(), fade.out_position())
                .ok()?
                .with_endpoint_floors(in_floor, out_floor)
                .ok()?
                .with_curve_laws(fade.curve_laws())
                .straighten_ramp(out);
            (next != fade).then_some(next)
        }
        Handle::InBottom | Handle::OutBottom => {
            let out = handle == Handle::OutBottom;
            let current_floor = if out {
                fade.out_floor()
            } else {
                fade.in_floor()
            };
            if current_floor == 0 {
                return None;
            }
            let (in_floor, out_floor) = if out {
                (fade.in_floor(), 0)
            } else {
                (0, fade.out_floor())
            };
            let next = fade.with_endpoint_floors(in_floor, out_floor).ok()?;
            (next != fade).then_some(next)
        }
    }
}

// Each handle belongs to its own ramp, including legacy bends. Overlapping
// ramps multiply in playback/the shaded envelope, but must not pull the other
// ramp's control outside its editing box.
pub fn curve_handle_gain(fade: ClipFade, out: bool) -> f64 {
    fade.curve_midpoint_gain(out).clamp(0.25, 0.75)
}

pub fn knots(fade: ClipFade) -> [(Handle, (u64, f64), f32); 6] {
    let span = fade.span().max(1);
    let end = span - 1;
    let in_len = fade.fade_in().min(span);
    let out_len = fade.fade_out().min(span);
    let in_top = in_len.saturating_sub(1);
    let out_top = span.saturating_sub(out_len).min(end);
    let interior = |start: u64, end: u64, out| {
        let length = end.saturating_sub(start);
        let offset = length as f64
            * fade
                .position_at_gain(out, curve_handle_gain(fade, out))
                .unwrap_or(0.5);
        let whole = (offset.floor() as u64).min(length);
        (start + whole, (offset - whole as f64).clamp(0.0, 1.0))
    };
    [
        (Handle::InTop, (in_top, 0.0), 1.0),
        (
            Handle::InBottom,
            (0, 0.0),
            f32::from(fade.in_floor()) / 1000.0,
        ),
        (
            Handle::InCurve,
            interior(0, in_top, false),
            fade.ramp_gain_from_unit(false, curve_handle_gain(fade, false)) as f32,
        ),
        (Handle::OutTop, (out_top, 0.0), 1.0),
        (
            Handle::OutBottom,
            (end, 0.0),
            f32::from(fade.out_floor()) / 1000.0,
        ),
        (
            Handle::OutCurve,
            interior(out_top, end, true),
            fade.ramp_gain_from_unit(true, curve_handle_gain(fade, true)) as f32,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upper_lengths_and_curves_remain_independent() {
        let fade = ClipFade::new(100, 0, 40, 30)
            .unwrap()
            .with_shape(10, 10, 0, 0)
            .unwrap();
        let bent = edited_fade(fade, Handle::InCurve, 0.0, 700).unwrap();
        assert_eq!(
            (
                bent.in_start(),
                bent.out_end_offset(),
                bent.fade_in(),
                bent.fade_out()
            ),
            (0, 0, 40, 30)
        );
        assert!(bent.gain_at(20) < fade.reanchor_to_corners(100).unwrap().gain_at(20));
        let pushed = edited_fade(bent, Handle::InTop, (i128::MAX - 100) as f64, 0).unwrap();
        assert_eq!((pushed.fade_in(), pushed.fade_out()), (100, 0));
        let pushed = edited_fade(bent, Handle::OutTop, i128::MIN as f64, 0).unwrap();
        assert_eq!((pushed.fade_in(), pushed.fade_out()), (0, 100));
    }

    #[test]
    fn top_handles_push_each_other_and_spring_back() {
        let original = ClipFade::new(100, 0, 30, 40)
            .unwrap()
            .with_shape(5, 5, 300, -200)
            .unwrap()
            .with_curve_positions(400, 600)
            .unwrap();
        let lengths = |handle, frames| {
            let fade = edited_fade(original, handle, frames, 0).unwrap();
            assert_eq!(
                (
                    fade.in_start(),
                    fade.out_end_offset(),
                    fade.in_curve(),
                    fade.out_curve(),
                    fade.in_position(),
                    fade.out_position()
                ),
                (0, 0, 300, -200, 400, 600)
            );
            (fade.fade_in(), fade.fade_out())
        };
        assert_eq!(lengths(Handle::InTop, 20.0), (50, 40));
        assert_eq!(lengths(Handle::InTop, 35.0), (65, 35));
        assert_eq!(lengths(Handle::InTop, 10.0), (40, 40));
        assert_eq!(lengths(Handle::InTop, -30.0), (0, 40));
        assert_eq!(lengths(Handle::InTop, 1e9), (100, 0));
        assert_eq!(lengths(Handle::OutTop, -35.0), (25, 75));
        assert_eq!(lengths(Handle::OutTop, -10.0), (30, 50));
        assert_eq!(lengths(Handle::OutTop, 50.0), (30, 0));
        assert_eq!(lengths(Handle::OutTop, -1e9), (0, 100));
        let legacy = ClipFade::new(100, 0, 70, 60).unwrap();
        let fade = edited_fade(legacy, Handle::InTop, 0.0, 0).unwrap();
        assert_eq!((fade.fade_in(), fade.fade_out()), (70, 30));
        let empty = ClipFade::new(10, 0, 0, 0)
            .unwrap()
            .with_shape(5, 5, 0, 0)
            .unwrap();
        for handle in [Handle::InTop, Handle::OutTop] {
            let fade = edited_fade(empty, handle, 7.0, 0).unwrap();
            assert_eq!((fade.in_start(), fade.out_end_offset()), (0, 0));
            assert!(fade.fade_in() + fade.fade_out() <= 10);
        }
    }

    #[test]
    fn knots_and_edited_fade_always_anchor_bottom_handles_to_corners_and_stay_in_bounds() {
        let legacy = ClipFade::new(100, 0, 30, 25)
            .unwrap()
            .with_shape(15, 20, 250, -350)
            .unwrap();
        let projected = knots(legacy);
        for (handle, (frame, frac), _) in projected {
            assert!(
                frame < legacy.span(),
                "handle {handle:?} frame {frame} out of clip bounds {}",
                legacy.span()
            );
            assert!((0.0..=1.0).contains(&frac));
            match handle {
                Handle::InBottom => assert_eq!((frame, frac), (0, 0.0)),
                Handle::OutBottom => assert_eq!((frame, frac), (legacy.span() - 1, 0.0)),
                _ => {}
            }
        }
        for handle in [
            Handle::InTop,
            Handle::OutTop,
            Handle::InCurve,
            Handle::OutCurve,
        ] {
            let edited = edited_fade(legacy, handle, 5.0, -50).unwrap();
            assert_eq!(
                (
                    edited.offset(),
                    edited.span(),
                    edited.in_start(),
                    edited.out_end_offset()
                ),
                (0, 100, 0, 0)
            );
            assert!(edited.fade_in() + edited.fade_out() <= edited.span());
        }
    }

    #[test]
    fn overlapping_fades_keep_each_control_inside_its_own_box() {
        let fade = ClipFade::new(101, 0, 101, 101)
            .unwrap()
            .with_shape(0, 0, 500, -500)
            .unwrap()
            .with_curve_positions(250, 750)
            .unwrap();
        for (handle, _, gain) in knots(fade) {
            if matches!(handle, Handle::InCurve | Handle::OutCurve) {
                assert!((0.25..=0.75).contains(&gain));
            }
        }
    }

    #[test]
    fn rectangular_corners_are_independent_and_legacy_handles_stay_on_curve() {
        let original = ClipFade::new(10001, 0, 5001, 5000).unwrap();
        for original in [original, original.with_shape(0, 0, 1000, -1000).unwrap()] {
            for handle in [Handle::InCurve, Handle::OutCurve] {
                for dx in [-100000, 100000] {
                    for dy in [-2000, 2000] {
                        let edited = edited_fade(original, handle, f64::from(dx), dy).unwrap();
                        let out = handle == Handle::OutCurve;
                        let gain = curve_handle_gain(edited, out);
                        let x = edited.position_at_gain(out, gain).unwrap();
                        assert!((gain - if dy > 0 { 0.25 } else { 0.75 }).abs() < 0.001);
                        assert!((x - if dx > 0 { 0.999 } else { 0.001 }).abs() < 0.001);
                        assert_eq!((edited.fade_in(), edited.fade_out()), (5001, 5000));
                    }
                }
            }
        }
        let legacy = original.with_shape(0, 0, 900, -900).unwrap();
        assert_eq!(edited_fade(legacy, Handle::InCurve, 0.0, 10), Some(legacy));
        let inward = edited_fade(legacy, Handle::InCurve, 0.0, -10).unwrap();
        assert!(curve_handle_gain(inward, false) > curve_handle_gain(legacy, false));
        let moved = edited_fade(legacy, Handle::InCurve, 500.0, 0).unwrap();
        assert!((curve_handle_gain(moved, false) - curve_handle_gain(legacy, false)).abs() < 0.001);
        let before = legacy
            .position_at_gain(false, curve_handle_gain(legacy, false))
            .unwrap();
        let after = moved
            .position_at_gain(false, curve_handle_gain(moved, false))
            .unwrap();
        assert!((after - before - 0.1).abs() < 0.002);
    }

    #[test]
    fn fine_drag_precision_toggles_shift_without_jumping() {
        let mut drag = FadeDragPrecision::new(100.0, 50.0);
        // Coarse move +20 px -> +20.0
        assert_eq!(drag.update(120.0, 50.0, false), Some((20.0, 0.0)));
        // Press Shift at same pointer position -> zero jump!
        assert_eq!(drag.update(120.0, 50.0, true), Some((20.0, 0.0)));
        // Fine move +10 px -> +2.0 effective (22.0 total)
        let (dx, dy) = drag.update(130.0, 60.0, true).unwrap();
        assert!((dx - 22.0).abs() < 1e-9);
        assert!((dy - 2.0).abs() < 1e-9);
        // Release Shift at same position -> zero jump!
        let (dx2, dy2) = drag.update(130.0, 60.0, false).unwrap();
        assert!((dx2 - 22.0).abs() < 1e-9);
        assert!((dy2 - 2.0).abs() < 1e-9);
        // Non-finite input is rejected without corrupting accumulated state.
        assert_eq!(drag.update(f64::NAN, 60.0, false), None);
        assert_eq!(drag.delta(), (dx2, dy2));
    }

    #[test]
    fn double_click_resets_any_curve_and_single_ramp_independently() {
        let base = ClipFade::new(10_000, 0, 2_500, 3_000)
            .unwrap()
            .with_shape(0, 0, 280, -340)
            .unwrap()
            .with_curve_positions(350, 700)
            .unwrap()
            .with_curve_laws([ClipFade::DEFAULT_S_CURVE; 2]);

        // Double-clicking InCurve straightens only fade-in (leaving fade-out untouched).
        let straight_in = double_click_fade(base, Handle::InCurve).unwrap();
        assert_eq!(
            (straight_in.fade_in(), straight_in.fade_out()),
            (2_500, 3_000)
        );
        assert!(!straight_in.ramp_is_curved(false));
        assert_eq!(straight_in.in_curve(), 0);
        assert_eq!(straight_in.in_position(), 500);
        assert!(straight_in.ramp_is_curved(true));
        assert_eq!(straight_in.out_curve(), -340);
        assert_eq!(straight_in.out_position(), 700);
        // Second double-click on already-linear curve is a no-op.
        assert_eq!(double_click_fade(straight_in, Handle::InCurve), None);

        // Double-clicking a user-bent Linear-law curve also straightens it!
        let bent_linear = edited_fade(straight_in, Handle::InCurve, 200.0, 150).unwrap();
        assert!(bent_linear.ramp_is_curved(false));
        let reset_bent = double_click_fade(bent_linear, Handle::InCurve).unwrap();
        assert!(!reset_bent.ramp_is_curved(false));

        // Double-clicking InTop zeroes fade-in while preserving fade-out & its curve.
        let cleared_in = double_click_fade(base, Handle::InTop).unwrap();
        assert_eq!((cleared_in.fade_in(), cleared_in.fade_out()), (0, 3_000));
        assert!(!cleared_in.ramp_is_curved(false));
        assert_eq!(cleared_in.out_curve(), -340);
        assert_eq!(cleared_in.out_position(), 700);
        assert_eq!(double_click_fade(cleared_in, Handle::InTop), None);

        // Double-clicking OutTop then clears the remaining ramp to neutral.
        let both_cleared = double_click_fade(cleared_in, Handle::OutTop).unwrap();
        assert!(both_cleared.is_neutral());
        assert_eq!(double_click_fade(base, Handle::InBottom), None);
        assert_eq!(double_click_fade(base, Handle::OutBottom), None);
    }

    #[test]
    fn bottom_floor_edits_position_knots_and_double_click_relocks_to_bottom() {
        let base = ClipFade::new(10_000, 0, 2_000, 2_000)
            .unwrap()
            .with_shape(0, 0, 200, -150)
            .unwrap()
            .with_curve_positions(400, 650)
            .unwrap()
            .with_curve_laws([ClipFade::DEFAULT_S_CURVE; 2]);

        let lifted_in = edited_bottom_floor(base, Handle::InBottom, 400).unwrap();
        assert_eq!(lifted_in.endpoint_floors(), [400, 0]);
        assert_eq!((lifted_in.fade_in(), lifted_in.fade_out()), (2_000, 2_000));
        assert_eq!((lifted_in.in_curve(), lifted_in.out_curve()), (200, -150));

        // Clamps safely to [0, 1000] and rejects non-bottom handles.
        let maxed = edited_bottom_floor(lifted_in, Handle::OutBottom, 2_000).unwrap();
        assert_eq!(maxed.endpoint_floors(), [400, 1_000]);
        assert_eq!(edited_bottom_floor(base, Handle::InTop, 200), None);
        assert_eq!(edited_bottom_floor(base, Handle::InCurve, 200), None);

        // Knots place InBottom/OutBottom at their floors and scale curve diamonds onto [floor, 1.0].
        let placed = knots(maxed);
        assert_eq!(placed[1].0, Handle::InBottom);
        assert!((placed[1].2 - 0.4).abs() < 1e-6);
        assert_eq!(placed[4].0, Handle::OutBottom);
        assert!((placed[4].2 - 1.0).abs() < 1e-6);
        assert!(placed[2].2 > 0.4 && placed[2].2 < 1.0);
        assert!((placed[5].2 - 1.0).abs() < 1e-6);

        // Ordinary top/curve edits preserve existing endpoint floors.
        let lengthened = edited_fade(maxed, Handle::InTop, 500.0, 0).unwrap();
        assert_eq!(lengthened.endpoint_floors(), [400, 1_000]);

        // Double-clicking a lifted bottom handle resets only that floor back to 0.
        let relocked_in = double_click_fade(maxed, Handle::InBottom).unwrap();
        assert_eq!(relocked_in.endpoint_floors(), [0, 1_000]);
        assert_eq!(double_click_fade(relocked_in, Handle::InBottom), None);

        // Double-clicking OutTop clears length, curve, and lifted floor on the out side.
        let cleared_out = double_click_fade(relocked_in, Handle::OutTop).unwrap();
        assert_eq!(cleared_out.fade_out(), 0);
        assert_eq!(cleared_out.out_floor(), 0);
    }
}
