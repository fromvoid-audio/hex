//! GPUI bounds adapter over [`hex_ui_model::midi_thumbnail`]; pure geometry and unit tests live in `hex-ui-model`.
pub(super) use hex_ui_model::midi_thumbnail::{
    MIN_SEPARATED_PIXELS, PitchFit, note_rows, note_shape, separated_right,
};

use super::midi_loop_notes::NoteRow;

/// Snap display samples to physical pixels just as the former layout leaves
/// did. The enclosing body still clips notes below the clip name and at edges.
pub(super) fn paint_bounds(
    bounds: gpui::Bounds<gpui::Pixels>,
    x: f32,
    width: f32,
    pitch: u8,
    fit: PitchFit,
    scale: f32,
) -> Option<gpui::Bounds<gpui::Pixels>> {
    let rect = hex_ui_model::midi_thumbnail::snapped_note_rect(
        [
            f32::from(bounds.left()),
            f32::from(bounds.top()),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        ],
        x,
        width,
        pitch,
        fit,
        scale,
    )?;
    Some(gpui::Bounds::new(
        gpui::point(gpui::px(rect[0]), gpui::px(rect[1])),
        gpui::size(gpui::px(rect[2]), gpui::px(rect[3])),
    ))
}

/// Keep one clear device pixel between touching notes of a row. `rects` are
/// sorted by row and onset without overlaps; `following` gives the device-pixel
/// left edge of whatever is drawn after a row's last rectangle.
pub(super) fn separate_notes(
    rects: &mut [(gpui::Bounds<gpui::Pixels>, NoteRow)],
    scale: f32,
    following: impl Fn(NoteRow) -> Option<f64>,
) {
    let device = |value: gpui::Pixels| f64::from((f32::from(value) * scale).round());
    for index in 0..rects.len() {
        let (bounds, row) = rects[index];
        let next = rects
            .get(index + 1)
            .filter(|(_, next)| *next == row)
            .map(|(next, _)| device(next.left()))
            .or_else(|| following(row));
        let Some(next) = next else { continue };
        let (left, right) = (device(bounds.left()), device(bounds.right()));
        let separated = separated_right(left, right, next);
        if separated < right {
            rects[index].0.size.width = gpui::px((separated - left) as f32 / scale);
        }
    }
}

/// Inspect completed canvas rectangles, including replay and ancestor clipping.
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn rendered_notes(
    visual: &mut gpui::VisualTestContext,
    clip: hex_project::ClipId,
    dragging: bool,
) -> Vec<(gpui::Bounds<gpui::Pixels>, gpui::Background)> {
    rendered_note_layer(
        visual,
        &format!(
            "clip-{}notes-{}",
            if dragging { "drag-" } else { "" },
            clip.value()
        ),
    )
}

/// Completed note rectangles of the note layer named `selector`, in logical
/// pixels. Timeline grid lines can be black too, but fill the layer's height.
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn rendered_note_layer(
    visual: &mut gpui::VisualTestContext,
    selector: &str,
) -> Vec<(gpui::Bounds<gpui::Pixels>, gpui::Background)> {
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let scale = visual.update(|window, _| window.scale_factor());
    let layer_height = visual
        .debug_bounds(selector)
        .map_or(f32::INFINITY, |layer| f32::from(layer.size.height) * scale);
    visual
        .rendered_filled_quads(selector)
        .into_iter()
        .filter(|(bounds, color)| {
            *color == gpui::Background::from(gpui::rgb(0x000000))
                && (f64::from(bounds.size.height) as f32) < layer_height - 1.0
        })
        .map(|(bounds, color)| {
            (
                gpui::Bounds::new(
                    gpui::point(
                        gpui::px(f64::from(bounds.origin.x) as f32 / scale),
                        gpui::px(f64::from(bounds.origin.y) as f32 / scale),
                    ),
                    gpui::size(
                        gpui::px(f64::from(bounds.size.width) as f32 / scale),
                        gpui::px(f64::from(bounds.size.height) as f32 / scale),
                    ),
                ),
                color,
            )
        })
        .collect()
}
