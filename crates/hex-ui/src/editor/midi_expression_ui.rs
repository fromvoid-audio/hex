//! Piano-roll MIDI CC, pitch bend, and per-note MPE expression lane UI.
//!
//! Pure coordinate/value transforms and canonical point editing live here alongside
//! the GPUI lane canvas in [`view`]. All mutations dispatch validated
//! `hex_project::Command` edits through `Request::Edit` for atomic prepare-before-commit Undo/Redo.
mod view;

use hex_project::{
    BeatTime, ClipId, MAX_MIDI_EXPRESSION_POINTS, MAX_NOTE_EXPRESSION_POINTS,
    MAX_NOTE_PITCH_OFFSET_CENTS, MIN_NOTE_PITCH_OFFSET_CENTS, MidiLaneKind, MidiLanePoint,
    NoteExpression, NoteExpressionPoint,
};

const LANE_VERTICAL_PADDING_PX: f32 = 4.0;
const POINT_HIT_RADIUS_PX: f32 = 8.0;

#[derive(Clone, Copy)]
pub(super) struct ExpressionLaneClick {
    pub clip: ClipId,
    pub mode: ExpressionLaneMode,
    pub local_x: f32,
    pub local_y: f32,
    pub width: f32,
    pub height: f32,
    pub beat_start: i128,
    pub beat_span: u64,
    pub source_length: u64,
    pub is_remove: bool,
}

/// Active bottom lane displayed under the piano roll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ExpressionLaneMode {
    #[default]
    Velocity,
    Cc1,
    Cc74,
    PitchBend,
    NotePitch,
    NoteTimbre,
    NotePressure,
}

impl ExpressionLaneMode {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Velocity => "velocity",
            Self::Cc1 => "cc1 mod",
            Self::Cc74 => "cc74 timbre",
            Self::PitchBend => "pitch bend",
            Self::NotePitch => "note pitch",
            Self::NoteTimbre => "note timbre",
            Self::NotePressure => "note pressure",
        }
    }

    pub(super) const fn clip_lane_kind(self) -> Option<MidiLaneKind> {
        match self {
            Self::Cc1 => Some(MidiLaneKind::ControlChange(1)),
            Self::Cc74 => Some(MidiLaneKind::ControlChange(74)),
            Self::PitchBend => Some(MidiLaneKind::PitchBend),
            Self::Velocity | Self::NotePitch | Self::NoteTimbre | Self::NotePressure => None,
        }
    }

    pub(super) const fn is_mpe_note_mode(self) -> bool {
        matches!(
            self,
            Self::NotePitch | Self::NoteTimbre | Self::NotePressure
        )
    }

    pub(super) const fn is_bipolar(self) -> bool {
        matches!(self, Self::PitchBend | Self::NotePitch)
    }
}

pub(super) fn y_for_lane_value(kind: MidiLaneKind, value: i16, height: f32) -> Option<f32> {
    if !height.is_finite() || height <= LANE_VERTICAL_PADDING_PX * 2.0 {
        return None;
    }
    let usable = height - LANE_VERTICAL_PADDING_PX * 2.0;
    let normalized = match kind {
        MidiLaneKind::ControlChange(_) => f32::from(value.clamp(0, 127)) / 127.0,
        MidiLaneKind::PitchBend => (f32::from(value.clamp(-8192, 8191)) + 8192.0) / 16383.0,
    };
    Some(LANE_VERTICAL_PADDING_PX + (1.0 - normalized) * usable)
}

pub(super) fn lane_value_for_y(kind: MidiLaneKind, y: f32, height: f32) -> Option<i16> {
    if !y.is_finite() || !height.is_finite() || height <= LANE_VERTICAL_PADDING_PX * 2.0 {
        return None;
    }
    let usable = height - LANE_VERTICAL_PADDING_PX * 2.0;
    let normalized = (1.0 - ((y - LANE_VERTICAL_PADDING_PX) / usable)).clamp(0.0, 1.0);
    let value = match kind {
        MidiLaneKind::ControlChange(_) => (normalized * 127.0).round() as i16,
        MidiLaneKind::PitchBend => {
            let signed = (normalized * 16383.0 - 8192.0).round() as i32;
            signed.clamp(-8192, 8191) as i16
        }
    };
    Some(value)
}

pub(super) fn y_for_note_expr(
    mode: ExpressionLaneMode,
    expression: NoteExpression,
    height: f32,
) -> Option<f32> {
    if !height.is_finite() || height <= LANE_VERTICAL_PADDING_PX * 2.0 {
        return None;
    }
    let usable = height - LANE_VERTICAL_PADDING_PX * 2.0;
    let normalized = match mode {
        ExpressionLaneMode::NotePitch => {
            let clamped = expression
                .pitch_offset_cents
                .clamp(MIN_NOTE_PITCH_OFFSET_CENTS, MAX_NOTE_PITCH_OFFSET_CENTS);
            (f32::from(clamped) - f32::from(MIN_NOTE_PITCH_OFFSET_CENTS))
                / f32::from(MAX_NOTE_PITCH_OFFSET_CENTS - MIN_NOTE_PITCH_OFFSET_CENTS)
        }
        ExpressionLaneMode::NoteTimbre => f32::from(expression.timbre.min(127)) / 127.0,
        ExpressionLaneMode::NotePressure => f32::from(expression.pressure.min(127)) / 127.0,
        _ => return None,
    };
    Some(LANE_VERTICAL_PADDING_PX + (1.0 - normalized) * usable)
}

pub(super) fn note_expr_for_y(
    mode: ExpressionLaneMode,
    base: NoteExpression,
    y: f32,
    height: f32,
) -> Option<NoteExpression> {
    if !y.is_finite() || !height.is_finite() || height <= LANE_VERTICAL_PADDING_PX * 2.0 {
        return None;
    }
    let usable = height - LANE_VERTICAL_PADDING_PX * 2.0;
    let normalized = (1.0 - ((y - LANE_VERTICAL_PADDING_PX) / usable)).clamp(0.0, 1.0);
    let mut updated = base;
    match mode {
        ExpressionLaneMode::NotePitch => {
            let span = i32::from(MAX_NOTE_PITCH_OFFSET_CENTS - MIN_NOTE_PITCH_OFFSET_CENTS);
            let cents =
                (normalized * span as f32).round() as i32 + i32::from(MIN_NOTE_PITCH_OFFSET_CENTS);
            // Snap small clicks within ±30 cents back to concert pitch 0.
            let snapped = if cents.abs() <= 30 { 0 } else { cents };
            updated.pitch_offset_cents = snapped.clamp(
                i32::from(MIN_NOTE_PITCH_OFFSET_CENTS),
                i32::from(MAX_NOTE_PITCH_OFFSET_CENTS),
            ) as i16;
        }
        ExpressionLaneMode::NoteTimbre => {
            updated.timbre = (normalized * 127.0).round().clamp(0.0, 127.0) as u8;
        }
        ExpressionLaneMode::NotePressure => {
            updated.pressure = (normalized * 127.0).round().clamp(0.0, 127.0) as u8;
        }
        _ => return None,
    }
    Some(updated)
}

pub(super) fn beat_for_x(
    x: f32,
    width: f32,
    beat_start: i128,
    beat_span: u64,
    source_length: u64,
) -> Option<BeatTime> {
    if !x.is_finite() || !width.is_finite() || width <= 0.0 || beat_span == 0 || source_length == 0
    {
        return None;
    }
    let ratio = f64::from((x / width).clamp(0.0, 1.0));
    let raw = beat_start.saturating_add((ratio * beat_span as f64).round() as i128);
    if raw < 0 {
        return None;
    }
    let clamped = u64::try_from(raw)
        .ok()?
        .min(source_length.saturating_sub(1));
    Some(BeatTime::from_raw(clamped))
}

/// Replace the nearest same-channel point or insert if the source has room.
pub(super) fn upsert_lane_point(
    existing: &[MidiLanePoint],
    beat: BeatTime,
    channel: u8,
    value: i16,
    merge_radius_raw: u64,
    source_point_count: usize,
) -> Option<Vec<MidiLanePoint>> {
    let hit = existing
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            p.channel == channel && p.beat.raw().abs_diff(beat.raw()) <= merge_radius_raw
        })
        .min_by_key(|(_, p)| p.beat.raw().abs_diff(beat.raw()))
        .map(|(index, _)| index);
    if hit.is_none() && source_point_count >= MAX_MIDI_EXPRESSION_POINTS {
        return None;
    }
    let mut points = existing.to_vec();
    let point = MidiLanePoint {
        beat,
        channel,
        value,
    };
    if let Some(index) = hit {
        points[index] = point;
    } else {
        points.push(point);
    }
    points.sort_unstable_by_key(|p| (p.beat.raw(), p.channel));
    Some(points)
}

/// Remove the point nearest to `(beat, channel)` within `hit_radius_raw`, if any.
pub(super) fn remove_nearest_lane_point(
    existing: &[MidiLanePoint],
    beat: BeatTime,
    hit_radius_raw: u64,
) -> Option<Vec<MidiLanePoint>> {
    let index = existing
        .iter()
        .enumerate()
        .filter(|(_, p)| p.beat.raw().abs_diff(beat.raw()) <= hit_radius_raw)
        .min_by_key(|(_, p)| p.beat.raw().abs_diff(beat.raw()))
        .map(|(index, _)| index)?;
    let mut points = existing.to_vec();
    points.remove(index);
    Some(points)
}

/// Finite piecewise-linear interpolation law for a note's continuous
/// per-note expression curve over `[0, duration]`.
///
/// - Empty curves hold `initial`.
/// - Offsets at or before the first point hold the first point's values.
/// - Offsets at or after the last point hold the last point's values.
/// - Interior offsets interpolate linearly between the bracketing ascending
///   points with clamped rounding into canonical bounds.
pub(super) fn evaluate_note_expression_curve(
    initial: NoteExpression,
    points: &[NoteExpressionPoint],
    offset: BeatTime,
) -> NoteExpression {
    let Some(first) = points.first() else {
        return initial;
    };
    if offset.raw() <= first.offset.raw() {
        return NoteExpression {
            pitch_offset_cents: first.pitch_offset_cents,
            timbre: first.timbre,
            pressure: first.pressure,
        };
    }
    let Some(last) = points.last() else {
        return initial;
    };
    if offset.raw() >= last.offset.raw() {
        return NoteExpression {
            pitch_offset_cents: last.pitch_offset_cents,
            timbre: last.timbre,
            pressure: last.pressure,
        };
    }
    let idx = points.partition_point(|p| p.offset.raw() < offset.raw());
    let right = points[idx];
    if right.offset.raw() == offset.raw() {
        return NoteExpression {
            pitch_offset_cents: right.pitch_offset_cents,
            timbre: right.timbre,
            pressure: right.pressure,
        };
    }
    let left = points[idx.saturating_sub(1)];
    let span = right.offset.raw().saturating_sub(left.offset.raw()).max(1);
    let t = (offset.raw().saturating_sub(left.offset.raw()) as f64) / (span as f64);
    let lerp_i16 = |a: i16, b: i16| -> i16 {
        let v = (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as i32;
        v.clamp(
            i32::from(MIN_NOTE_PITCH_OFFSET_CENTS),
            i32::from(MAX_NOTE_PITCH_OFFSET_CENTS),
        ) as i16
    };
    let lerp_u8 = |a: u8, b: u8| -> u8 {
        (f64::from(a) + (f64::from(b) - f64::from(a)) * t)
            .round()
            .clamp(0.0, 127.0) as u8
    };
    NoteExpression {
        pitch_offset_cents: lerp_i16(left.pitch_offset_cents, right.pitch_offset_cents),
        timbre: lerp_u8(left.timbre, right.timbre),
        pressure: lerp_u8(left.pressure, right.pressure),
    }
}

/// Insert or update one bounded per-note expression curve point at `offset`
/// (`0..=duration`) on the active MPE dimension (`NotePitch`, `NoteTimbre`, or
/// `NotePressure`), preserving other dimensions via finite linear interpolation.
/// Refuses out-of-range offsets, invalid values, or exceeding
/// `MAX_NOTE_EXPRESSION_POINTS` rather than silently discarding points.
pub(super) fn upsert_note_expression_point(
    initial: NoteExpression,
    existing: &[NoteExpressionPoint],
    offset: BeatTime,
    duration: BeatTime,
    mode: ExpressionLaneMode,
    edited: NoteExpression,
    merge_radius_raw: u64,
) -> Result<(NoteExpression, Vec<NoteExpressionPoint>), &'static str> {
    if !mode.is_mpe_note_mode() {
        return Err("unsupported per-note expression lane");
    }
    if offset > duration {
        return Err("note expression point offset exceeds note duration");
    }
    edited
        .validate()
        .map_err(|_| "note expression value is out of range")?;
    let mut points = existing.to_vec();
    let merge_idx = points
        .iter()
        .enumerate()
        .filter(|(_, p)| p.offset.raw().abs_diff(offset.raw()) <= merge_radius_raw)
        .min_by_key(|(_, p)| p.offset.raw().abs_diff(offset.raw()))
        .map(|(i, _)| i);
    let apply_dim = |base: NoteExpression| -> NoteExpression {
        let mut out = base;
        match mode {
            ExpressionLaneMode::NotePitch => out.pitch_offset_cents = edited.pitch_offset_cents,
            ExpressionLaneMode::NoteTimbre => out.timbre = edited.timbre,
            ExpressionLaneMode::NotePressure => out.pressure = edited.pressure,
            _ => {}
        }
        out
    };
    if let Some(index) = merge_idx {
        let existing_expr = NoteExpression {
            pitch_offset_cents: points[index].pitch_offset_cents,
            timbre: points[index].timbre,
            pressure: points[index].pressure,
        };
        let next = apply_dim(existing_expr);
        points[index] = NoteExpressionPoint {
            offset: points[index].offset.min(duration),
            pitch_offset_cents: next.pitch_offset_cents,
            timbre: next.timbre,
            pressure: next.pressure,
        };
    } else {
        if points.len() >= MAX_NOTE_EXPRESSION_POINTS {
            return Err("note expression curve reached point limit");
        }
        let interp = evaluate_note_expression_curve(initial, &points, offset);
        let next = apply_dim(interp);
        points.push(NoteExpressionPoint {
            offset,
            pitch_offset_cents: next.pitch_offset_cents,
            timbre: next.timbre,
            pressure: next.pressure,
        });
    }
    points.sort_by_key(|p| p.offset.raw());
    points.dedup_by(|later, earlier| {
        if later.offset == earlier.offset {
            *earlier = *later;
            true
        } else {
            false
        }
    });
    let next_initial = if points.len() == 1 || offset.raw() <= points[0].offset.raw() {
        apply_dim(initial)
    } else {
        initial
    };
    Ok((next_initial, points))
}

/// Remove the nearest per-note expression curve point within `hit_radius_raw`,
/// or reset the active MPE dimension to default if no curve points remain.
pub(super) fn remove_note_expression_point(
    initial: NoteExpression,
    existing: &[NoteExpressionPoint],
    offset: BeatTime,
    mode: ExpressionLaneMode,
    hit_radius_raw: u64,
) -> (NoteExpression, Vec<NoteExpressionPoint>) {
    let mut points = existing.to_vec();
    if let Some(index) = points
        .iter()
        .enumerate()
        .filter(|(_, p)| p.offset.raw().abs_diff(offset.raw()) <= hit_radius_raw)
        .min_by_key(|(_, p)| p.offset.raw().abs_diff(offset.raw()))
        .map(|(i, _)| i)
    {
        points.remove(index);
        if let Some(first) = points.first() {
            let next_initial = NoteExpression {
                pitch_offset_cents: first.pitch_offset_cents,
                timbre: first.timbre,
                pressure: first.pressure,
            };
            return (next_initial, points);
        }
    } else if !points.is_empty() {
        return (initial, points);
    }
    let mut reset = initial;
    match mode {
        ExpressionLaneMode::NotePitch => reset.pitch_offset_cents = 0,
        ExpressionLaneMode::NoteTimbre => reset.timbre = 0,
        ExpressionLaneMode::NotePressure => reset.pressure = 0,
        _ => {}
    }
    (reset, points)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_lane_edits_target_the_nearest_point_on_the_same_channel() {
        let point = |beat, channel, value| MidiLanePoint {
            beat: BeatTime::from_raw(beat),
            channel,
            value,
        };
        let existing = [point(10, 0, 1), point(14, 1, 2), point(15, 0, 3)];
        assert!(
            upsert_lane_point(
                &existing,
                BeatTime::ONE,
                0,
                90,
                6,
                MAX_MIDI_EXPRESSION_POINTS
            )
            .is_none()
        );
        for beat in [14, 15] {
            let updated = upsert_lane_point(
                &existing,
                BeatTime::from_raw(beat),
                0,
                90,
                6,
                MAX_MIDI_EXPRESSION_POINTS,
            )
            .unwrap();
            assert_eq!(updated[0], existing[0]);
            assert!(updated.contains(&existing[1]));
            assert!(updated.contains(&point(beat, 0, 90)));
            assert_eq!(updated.len(), 3);
        }
    }

    #[test]
    fn missing_a_curve_point_preserves_all_dimensions() {
        let initial = NoteExpression {
            pitch_offset_cents: 320,
            timbre: 42,
            pressure: 80,
        };
        let point = NoteExpressionPoint {
            offset: BeatTime::ONE,
            pitch_offset_cents: 200,
            timbre: 30,
            pressure: 60,
        };
        for mode in [
            ExpressionLaneMode::NotePitch,
            ExpressionLaneMode::NoteTimbre,
            ExpressionLaneMode::NotePressure,
        ] {
            let (value, points) =
                remove_note_expression_point(initial, &[point], BeatTime::ZERO, mode, 1);
            assert_eq!(value, initial);
            assert_eq!(points, [point]);
            let (reset, points) =
                remove_note_expression_point(initial, &[point], BeatTime::ONE, mode, 1);
            assert!(points.is_empty());
            let mut expected = initial;
            match mode {
                ExpressionLaneMode::NotePitch => expected.pitch_offset_cents = 0,
                ExpressionLaneMode::NoteTimbre => expected.timbre = 0,
                ExpressionLaneMode::NotePressure => expected.pressure = 0,
                _ => unreachable!(),
            }
            assert_eq!(reset, expected);
            assert_eq!(
                remove_note_expression_point(initial, &[], BeatTime::ZERO, mode, 1),
                (expected, Vec::new())
            );
        }
    }

    #[test]
    fn cc_and_pitch_bend_coordinate_round_trip() {
        let h = 64.0;
        let y_top = y_for_lane_value(MidiLaneKind::ControlChange(1), 127, h).unwrap();
        let y_bot = y_for_lane_value(MidiLaneKind::ControlChange(1), 0, h).unwrap();
        assert_eq!(
            lane_value_for_y(MidiLaneKind::ControlChange(1), y_top, h),
            Some(127)
        );
        assert_eq!(
            lane_value_for_y(MidiLaneKind::ControlChange(1), y_bot, h),
            Some(0)
        );

        let y_center = y_for_lane_value(MidiLaneKind::PitchBend, 0, h).unwrap();
        let center_val = lane_value_for_y(MidiLaneKind::PitchBend, y_center, h).unwrap();
        assert!(center_val.abs() <= 1, "expected ~0, got {center_val}");
        assert_eq!(
            lane_value_for_y(MidiLaneKind::PitchBend, LANE_VERTICAL_PADDING_PX, h),
            Some(8191)
        );
        assert_eq!(
            lane_value_for_y(MidiLaneKind::PitchBend, h - LANE_VERTICAL_PADDING_PX, h),
            Some(-8192)
        );
    }

    #[test]
    fn note_expression_coordinate_transforms_and_upsert_work() {
        let h = 64.0;
        let base = NoteExpression::default();
        let pitched = note_expr_for_y(ExpressionLaneMode::NotePitch, base, 4.0, h).unwrap();
        assert_eq!(pitched.pitch_offset_cents, MAX_NOTE_PITCH_OFFSET_CENTS);
        let centered = note_expr_for_y(ExpressionLaneMode::NotePitch, pitched, h * 0.5, h).unwrap();
        assert_eq!(centered.pitch_offset_cents, 0);

        let timbre = note_expr_for_y(ExpressionLaneMode::NoteTimbre, base, 4.0, h).unwrap();
        assert_eq!(timbre.timbre, 127);

        let p1 = upsert_lane_point(&[], BeatTime::ONE, 0, 64, 100, 0).unwrap();
        assert_eq!(p1.len(), 1);
        let p2 = upsert_lane_point(
            &p1,
            BeatTime::from_raw(BeatTime::ONE.raw() + 50),
            0,
            100,
            100,
            p1.len(),
        )
        .unwrap();
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].value, 100);
        let p3 = upsert_lane_point(
            &p2,
            BeatTime::from_raw(BeatTime::ONE.raw() * 2),
            0,
            32,
            100,
            p2.len(),
        )
        .unwrap();
        assert_eq!(p3.len(), 2);
        let removed = remove_nearest_lane_point(&p3, BeatTime::ONE, 100).unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].value, 32);
    }

    #[test]
    fn finite_note_expression_curve_interpolation_and_bounded_edits() {
        let dur = BeatTime::from_quarters(2).unwrap();
        let initial = NoteExpression {
            pitch_offset_cents: 100,
            timbre: 20,
            pressure: 10,
        };
        // Empty curve holds initial expression.
        assert_eq!(
            evaluate_note_expression_curve(initial, &[], BeatTime::ONE),
            initial
        );

        let (init1, pts1) = upsert_note_expression_point(
            initial,
            &[],
            BeatTime::ZERO,
            dur,
            ExpressionLaneMode::NotePitch,
            NoteExpression {
                pitch_offset_cents: 200,
                ..initial
            },
            10,
        )
        .unwrap();
        assert_eq!(init1.pitch_offset_cents, 200);
        assert_eq!(pts1.len(), 1);

        let (init2, pts2) = upsert_note_expression_point(
            init1,
            &pts1,
            dur,
            dur,
            ExpressionLaneMode::NotePitch,
            NoteExpression {
                pitch_offset_cents: 600,
                ..init1
            },
            10,
        )
        .unwrap();
        assert_eq!(init2.pitch_offset_cents, 200);
        assert_eq!(pts2.len(), 2);
        // Linear midpoint at offset = 1.0 beat -> (200 + 600) / 2 = 400 cents!
        assert_eq!(
            evaluate_note_expression_curve(init2, &pts2, BeatTime::ONE).pitch_offset_cents,
            400
        );

        // Out-of-range offset (> duration) and invalid pitch bend (> 4800) must refuse explicitly.
        assert!(
            upsert_note_expression_point(
                init2,
                &pts2,
                BeatTime::from_quarters(3).unwrap(),
                dur,
                ExpressionLaneMode::NotePitch,
                init2,
                10,
            )
            .is_err()
        );
        assert!(
            upsert_note_expression_point(
                init2,
                &pts2,
                BeatTime::ONE,
                dur,
                ExpressionLaneMode::NotePitch,
                NoteExpression {
                    pitch_offset_cents: 5_000,
                    ..init2
                },
                10,
            )
            .is_err()
        );
        // Removing point at offset 0 promotes second point to initial.
        let (init3, pts3) = remove_note_expression_point(
            init2,
            &pts2,
            BeatTime::ZERO,
            ExpressionLaneMode::NotePitch,
            10,
        );
        assert_eq!(pts3.len(), 1);
        assert_eq!(init3.pitch_offset_cents, 600);
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "midi_expression_ui_tests.rs"]
mod ui_tests;
