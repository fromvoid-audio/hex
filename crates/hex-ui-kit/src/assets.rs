//! Embedded app-owned vector assets for GPUI's existing asset source.
//!
//! Paths are stable resource identifiers, not user filesystem paths. SVGs are
//! compiled into the application and painted with the caller's theme color.
use std::borrow::Cow;

/// The fixed, bounded vector library used by Hex windows.
pub struct HexAssets;

const ICONS: [(&str, &[u8]); 31] = [
    (
        "icons/midi/audition.svg",
        include_bytes!("../../../assets/icons/midi/audition.svg"),
    ),
    (
        "icons/device/keyboard.svg",
        include_bytes!("../../../assets/icons/device/keyboard.svg"),
    ),
    (
        "icons/browser-place/folder.svg",
        include_bytes!("../../../assets/icons/browser-place/folder.svg"),
    ),
    (
        "icons/browser-place/samples.svg",
        include_bytes!("../../../assets/icons/browser-place/samples.svg"),
    ),
    (
        "icons/browser-place/preset.svg",
        include_bytes!("../../../assets/icons/browser-place/preset.svg"),
    ),
    (
        "icons/browser-place/package.svg",
        include_bytes!("../../../assets/icons/browser-place/package.svg"),
    ),
    (
        "icons/browser-place/devices.svg",
        include_bytes!("../../../assets/icons/browser-place/devices.svg"),
    ),
    (
        "icons/browser-place/projects.svg",
        include_bytes!("../../../assets/icons/browser-place/projects.svg"),
    ),
    (
        "icons/browser-place/collection.svg",
        include_bytes!("../../../assets/icons/browser-place/collection.svg"),
    ),
    (
        "icons/browser-place/waveform.svg",
        include_bytes!("../../../assets/icons/browser-place/waveform.svg"),
    ),
    (
        "icons/browser-place/search.svg",
        include_bytes!("../../../assets/icons/browser-place/search.svg"),
    ),
    (
        "icons/transport/play.svg",
        include_bytes!("../../../assets/icons/transport/play.svg"),
    ),
    (
        "icons/transport/pause.svg",
        include_bytes!("../../../assets/icons/transport/pause.svg"),
    ),
    (
        "icons/transport/stop.svg",
        include_bytes!("../../../assets/icons/transport/stop.svg"),
    ),
    (
        "icons/transport/record.svg",
        include_bytes!("../../../assets/icons/transport/record.svg"),
    ),
    (
        "icons/transport/loop.svg",
        include_bytes!("../../../assets/icons/transport/loop.svg"),
    ),
    (
        "icons/transport/section-autoplay.svg",
        include_bytes!("../../../assets/icons/transport/section-autoplay.svg"),
    ),
    (
        "icons/browser-disclosure/collapsed.svg",
        include_bytes!("../../../assets/icons/browser-disclosure/collapsed.svg"),
    ),
    (
        "icons/browser-disclosure/expanded.svg",
        include_bytes!("../../../assets/icons/browser-disclosure/expanded.svg"),
    ),
    (
        "icons/transport/split.svg",
        include_bytes!("../../../assets/icons/transport/split.svg"),
    ),
    (
        "icons/transport/undo.svg",
        include_bytes!("../../../assets/icons/transport/undo.svg"),
    ),
    (
        "icons/transport/redo.svg",
        include_bytes!("../../../assets/icons/transport/redo.svg"),
    ),
    (
        "icons/transport/add-track.svg",
        include_bytes!("../../../assets/icons/transport/add-track.svg"),
    ),
    (
        "icons/transport/remove-track.svg",
        include_bytes!("../../../assets/icons/transport/remove-track.svg"),
    ),
    (
        "icons/transport/add-midi-clip.svg",
        include_bytes!("../../../assets/icons/transport/add-midi-clip.svg"),
    ),
    (
        "icons/transport/record-midi.svg",
        include_bytes!("../../../assets/icons/transport/record-midi.svg"),
    ),
    (
        "icons/transport/record-automation.svg",
        include_bytes!("../../../assets/icons/transport/record-automation.svg"),
    ),
    (
        "icons/transport/midi-overdub.svg",
        include_bytes!("../../../assets/icons/transport/midi-overdub.svg"),
    ),
    (
        "icons/transport/capture-midi.svg",
        include_bytes!("../../../assets/icons/transport/capture-midi.svg"),
    ),
    (
        "icons/transport/capture-automation.svg",
        include_bytes!("../../../assets/icons/transport/capture-automation.svg"),
    ),
    (
        "icons/toolbar/changelog.svg",
        include_bytes!("../../../assets/icons/toolbar/changelog.svg"),
    ),
];

impl gpui::AssetSource for HexAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, data)| Cow::Borrowed(*data)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}

/// Refuse to open an editor whose host did not install the embedded catalog.
pub fn validate(cx: &gpui::App) -> Result<(), String> {
    for (path, expected) in ICONS {
        let actual = cx
            .asset_source()
            .load(path)
            .map_err(|_| format!("could not load embedded icon: {path}"))?;
        if actual.as_deref() != Some(expected) {
            return Err(format!("embedded icon unavailable or changed: {path}"));
        }
    }
    Ok(())
}
