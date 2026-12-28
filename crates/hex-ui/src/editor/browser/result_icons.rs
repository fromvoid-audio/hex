//! Compact result icons follow the library kind. The extension only distinguishes
//! formats within that kind, without probing files or changing activation.
use super::*;
use std::path::Path;

pub(super) fn file_icon(kind: EntryKind, path: &Path) -> &'static str {
    let extension = path.extension().unwrap_or_default();
    match kind {
        EntryKind::Directory => "icons/browser-place/folder.svg",
        EntryKind::LibraryItem if extension.eq_ignore_ascii_case("hextrack") => {
            "icons/browser-place/track.svg"
        }
        EntryKind::LibraryItem => "icons/browser-result/clip.svg",
        EntryKind::Project => "icons/browser-place/projects.svg",
        EntryKind::DevicePackage => "icons/browser-place/package.svg",
        EntryKind::DevicePreset if extension.eq_ignore_ascii_case("hexchain") => {
            "icons/browser-place/chain.svg"
        }
        EntryKind::DevicePreset => "icons/browser-place/preset.svg",
        EntryKind::WaveAudio if extension.eq_ignore_ascii_case("flac") => {
            "icons/browser-place/flac.svg"
        }
        EntryKind::WaveAudio
            if ["aif", "aiff", "aifc"]
                .iter()
                .any(|ext| extension.eq_ignore_ascii_case(ext)) =>
        {
            "icons/browser-place/aiff.svg"
        }
        EntryKind::WaveAudio => "icons/browser-place/audio.svg",
    }
}

pub(super) fn result_icon(theme: theme::ActiveTheme, selected: bool, path: &'static str) -> Div {
    div()
        .w(px(16.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .child(
            gpui::svg()
                .path(path)
                .size(px(14.0))
                .text_color(rgb(selection_ink(
                    theme,
                    selected,
                    theme::PaletteRole::Muted,
                ))),
        )
}

pub(super) fn device_icon(class: hex_engine::NativeDeviceClass) -> &'static str {
    use hex_engine::NativeDeviceClass;
    match class {
        NativeDeviceClass::Instrument => "icons/browser-place/keys.svg",
        NativeDeviceClass::MidiProcessor => "icons/browser-place/midi.svg",
        NativeDeviceClass::Effect => "icons/browser-place/effect.svg",
    }
}

pub(super) fn plugin_icon(role: Option<hex_plugin_catalog::PluginRole>) -> &'static str {
    use hex_engine::NativeDeviceClass;
    use hex_plugin_catalog::PluginRole;
    match role {
        Some(PluginRole::Instrument) => device_icon(NativeDeviceClass::Instrument),
        Some(PluginRole::Effect) => device_icon(NativeDeviceClass::Effect),
        None => "icons/browser-place/plugin.svg",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plugin_icons_follow_device_roles_with_a_neutral_fallback() {
        use hex_plugin_catalog::PluginRole;
        for (role, expected) in [
            (Some(PluginRole::Instrument), "keys"),
            (Some(PluginRole::Effect), "effect"),
            (None, "plugin"),
        ] {
            assert_eq!(Some(plugin_icon(role)), place_icons::path_for_id(expected));
        }
    }

    #[test]
    fn saved_clip_uses_its_own_result_icon() {
        for name in ["loop.hexclip", "Loop.HEXCLIP"] {
            assert_eq!(
                file_icon(EntryKind::LibraryItem, Path::new(name)),
                "icons/browser-result/clip.svg"
            );
        }
    }

    #[test]
    fn related_formats_share_an_icon_but_chains_and_audio_families_are_distinct() {
        for (kind, names, expected) in [
            (
                EntryKind::WaveAudio,
                &["x.WAV", "x.rf64", "x.bw64"][..],
                "audio",
            ),
            (EntryKind::WaveAudio, &["x.AIF", "x.aiff", "x.aifc"], "aiff"),
            (EntryKind::WaveAudio, &["x.FLAC"], "flac"),
            (
                EntryKind::DevicePreset,
                &["x.hexpreset", "x.hex-device-preset.json"],
                "preset",
            ),
            (EntryKind::DevicePreset, &["x.HEXCHAIN"], "chain"),
            (
                EntryKind::LibraryItem,
                &["x.hextrack", "x.HEXTRACK"],
                "track",
            ),
            (EntryKind::DevicePackage, &["x.hexdevice"], "package"),
            (EntryKind::Project, &["x.hex"], "projects"),
            (EntryKind::Directory, &["x.hex", "x.hexclip"], "folder"),
        ] {
            for name in names {
                assert_eq!(
                    Some(file_icon(kind, Path::new(name))),
                    place_icons::path_for_id(expected),
                    "{name}"
                );
            }
        }
    }
}
