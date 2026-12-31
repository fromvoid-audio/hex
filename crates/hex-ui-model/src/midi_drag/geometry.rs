//! Piano-roll hit-zone classification and pointer-to-beat/pitch coordinate mapping.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitKind {
    Move,
    ResizeLeading,
    ResizeTrailing,
}

pub fn hit_kind(
    local_x: f32,
    left: f32,
    width: f32,
    leading_edge_visible: bool,
    trailing_edge_visible: bool,
) -> HitKind {
    if !local_x.is_finite() || !left.is_finite() || !width.is_finite() || width < 6.0 {
        return HitKind::Move;
    }
    let handle = 6.0_f32.min(width / 3.0);
    if leading_edge_visible && local_x <= left + handle {
        HitKind::ResizeLeading
    } else if trailing_edge_visible && local_x >= left + width - handle {
        HitKind::ResizeTrailing
    } else {
        HitKind::Move
    }
}

/// Tiny unselected halos stay easy to select/move. Once explicitly selected,
/// their left/right thirds expose the two real, visible note edges while the
/// middle third still moves. Hidden clipped edges never become resize handles.
pub fn selected_hit_kind(
    local_x: f32,
    left: f32,
    width: f32,
    leading: bool,
    trailing: bool,
    selected: bool,
) -> HitKind {
    if selected
        && (3.0..6.0).contains(&width)
        && local_x.is_finite()
        && left.is_finite()
        && (left..=left + width).contains(&local_x)
    {
        let handle = width / 3.0;
        if leading && local_x <= left + handle {
            return HitKind::ResizeLeading;
        }
        if trailing && local_x >= left + width - handle {
            return HitKind::ResizeTrailing;
        }
    }
    hit_kind(local_x, left, width, leading, trailing)
}

pub fn point_is_inside(bounds: [f32; 4], x: f32, y: f32) -> bool {
    let [left, top, width, height] = bounds;
    x.is_finite()
        && y.is_finite()
        && width.is_finite()
        && height.is_finite()
        && width > 0.0
        && height > 0.0
        && x >= left
        && x < left + width
        && y >= top
        && y < top + height
}

pub fn beat_at_point(x: f32, bounds: [f32; 4], beat_start: i128, beat_span: u64) -> Option<u64> {
    u64::try_from(signed_beat_at_point(x, bounds, beat_start, beat_span)?).ok()
}

/// View coordinates may precede the unsigned authored source. Only explicit
/// source-prefix authoring may convert a negative view coordinate to storage.
pub fn signed_beat_at_point(
    x: f32,
    bounds: [f32; 4],
    beat_start: i128,
    beat_span: u64,
) -> Option<i128> {
    let [left, top, width, height] = bounds;
    if ![x, left, top, width, height]
        .iter()
        .all(|value| value.is_finite())
        || width <= 0.0
        || height <= 0.0
        || beat_span == 0
    {
        return None;
    }
    let local = (x - left).clamp(0.0, width);
    let raw = (f64::from(local / width) * beat_span as f64).floor();
    if !raw.is_finite() || raw < 0.0 {
        return None;
    }
    beat_start.checked_add(i128::from(raw.min(u64::MAX as f64) as u64))
}

pub fn pitch_at_point(
    y: f32,
    bounds: [f32; 4],
    pitch: crate::midi_pitch_viewport::PitchViewport,
) -> Option<u8> {
    let [left, top, width, height] = bounds;
    if !y.is_finite()
        || !left.is_finite()
        || !top.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
    {
        return None;
    }
    if pitch.pitches() == 0 {
        return None;
    }
    Some(pitch.drag_pitch_at((f64::from(y) - f64::from(top)) / f64::from(height)))
}
