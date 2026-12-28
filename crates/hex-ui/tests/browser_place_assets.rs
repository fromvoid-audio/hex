//! The same embedded catalog feeds both browser place rows and the icon grid.
use gpui::AssetSource;
use hex_ui::assets::{BROWSER_ICONS, HexAssets};
use std::collections::BTreeSet;

#[test]
fn browser_place_vectors_are_embedded_distinct_and_render_at_one_and_two_times() {
    let assets = HexAssets;
    let mut expected: Vec<_> = BROWSER_ICONS
        .iter()
        .map(|&(_, path, _)| gpui::SharedString::from(path))
        .collect();
    expected.sort_unstable();
    let mut listed = assets.list("icons/browser-place/").unwrap();
    listed.sort_unstable();
    assert_eq!(listed, expected);
    // The browser itself names these; the rest are picker choices.
    for id in [
        "folder",
        "samples",
        "preset",
        "track",
        "chain",
        "audio",
        "package",
        "devices",
        "projects",
        "collection",
        "waveform",
        "search",
    ] {
        assert!(BROWSER_ICONS.iter().any(|&(known, ..)| known == id), "{id}");
    }

    // The clip glyph belongs to result rows only, outside the place picker.
    expected.push("icons/browser-result/clip.svg".into());
    let mut unique = BTreeSet::new();
    let mut rendered = BTreeSet::new();
    for path in expected {
        let bytes = assets.load(&path).unwrap().expect("known icon");
        assert!(
            unique.insert(bytes.to_vec()),
            "duplicate artwork for {path}"
        );
        let tree = usvg::Tree::from_data(&bytes, &usvg::Options::default()).unwrap();
        assert_eq!((tree.size().width(), tree.size().height()), (16.0, 16.0));
        for scale in [1, 2] {
            let mut pixmap = resvg::tiny_skia::Pixmap::new(16 * scale, 16 * scale).unwrap();
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::from_scale(scale as f32, scale as f32),
                &mut pixmap.as_mut(),
            );
            assert!(
                pixmap.data().chunks_exact(4).any(|pixel| pixel[3] > 128),
                "empty {path} at {scale}x"
            );
            assert!(
                pixmap.data().chunks_exact(4).any(|pixel| pixel[3] == 0),
                "opaque background for {path}"
            );
            assert!(
                rendered.insert(pixmap.take()),
                "duplicate rendering of {path} at {scale}x"
            );
        }
    }
    assert!(
        assets
            .load("icons/browser-place/not-present.svg")
            .unwrap()
            .is_none()
    );
}
