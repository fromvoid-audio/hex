//! Isolated rendered check of the recorder's bundled-font controls.
mod common;
use gpui::TestAppContext;

#[gpui::test]
fn recorder_header_fits_the_button_labels_and_hit_targets(cx: &mut TestAppContext) {
    let root = common::TestTempDir::new("hex-recorder-layout");
    hex_ui::exercise_sample_recorder_layout(cx, root.path().to_path_buf());
}
