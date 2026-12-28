//! Embedded app-owned vector assets for GPUI's existing asset source.
//!
//! Paths are stable resource identifiers, not user filesystem paths. SVGs are
//! compiled into the application and painted with the caller's theme color.
use std::borrow::Cow;

/// The fixed, bounded vector library used by Hex windows.
pub struct HexAssets;

// Keep preference identifiers, picker order and embedded files in one catalog.
macro_rules! browser_icons {
    ($($id:literal => $label:literal),+ $(,)?) => {
        /// Stable preference id, embedded path and tooltip for each browser choice.
        pub const BROWSER_ICONS: &[(&str, &str, &str)] = &[
            $(($id, concat!("icons/browser-place/", $id, ".svg"), $label)),+
        ];
        const BROWSER_FILES: &[(&str, &[u8])] = &[
            $((concat!("icons/browser-place/", $id, ".svg"),
               include_bytes!(concat!("../../../assets/icons/browser-place/", $id, ".svg")))),+
        ];
    };
}

browser_icons! {
    "folder" => "folder",
    "samples" => "samples",
    "devices" => "devices",
    "projects" => "projects",
    "collection" => "collection",
    "waveform" => "waveform",
    "search" => "search",
    "audio" => "audio",
    "aiff" => "aiff",
    "flac" => "flac",
    "preset" => "preset",
    "chain" => "device chain",
    "package" => "device package",
    "track" => "track",
    "keys" => "keys",
    "midi" => "midi",
    "effect" => "effect",
    "plugin" => "plug-in",
    "kick" => "kick",
    "snare" => "snare",
    "hats" => "hi-hats",
    "pads" => "drum pads",
    "mic" => "microphone",
    "headphones" => "headphones",
    "speaker" => "monitor",
    "vinyl" => "vinyl",
    "cassette" => "cassette",
    "reel" => "tape reel",
    "mixer" => "mixer",
    "synth" => "synth",
    "steps" => "step sequencer",
    "repeat" => "loop",
    "cable" => "patch cable",
    "tuning" => "tuning fork",
    "metronome" => "metronome",
    "guitar" => "guitar",
    "bolt" => "lightning",
    "orbit" => "orbit",
    "moon" => "moon",
    "comet" => "comet",
    "spark" => "sparkle",
    "ghost" => "ghost",
    "alien" => "alien",
    "robot" => "robot",
    "heart" => "heart",
    "flame" => "flame",
    "gem" => "gem",
    "mushroom" => "mushroom",
    "conga" => "conga",
    "tambourine" => "tambourine",
    "maracas" => "maracas",
    "triangle" => "triangle",
    "chimes" => "chimes",
    "trumpet" => "trumpet",
    "sax" => "sax",
    "harp" => "harp",
    "turntable" => "turntable",
    "radio" => "radio",
    "fader" => "fader",
    "pedal" => "pedal",
    "modular" => "modular",
    "vu" => "vu meter",
    "jack" => "audio jack",
    "radio-tower" => "antenna",
    "square-wave" => "square wave",
    "envelope" => "envelope",
    "filter" => "filter",
    "delay" => "delay",
    "reverb" => "reverb",
    "compressor" => "compressor",
    "stereo" => "stereo",
    "shuffle" => "shuffle",
    "sun" => "sun",
    "cloud" => "cloud",
    "rain" => "rain",
    "snow" => "snowflake",
    "mountain" => "mountain",
    "ocean" => "ocean",
    "leaf" => "leaf",
    "cactus" => "cactus",
    "rocket" => "rocket",
    "ufo" => "ufo",
    "star" => "star",
    "atom" => "atom",
    "portal" => "portal",
    "cube" => "cube",
    "prism" => "prism",
    "infinity" => "infinity",
    "cat" => "cat",
    "skull" => "skull",
    "controller" => "gamepad",
    "crown" => "crown",
    "potion" => "potion",
    "dice" => "dice",
    "flag" => "flag",
    "butterfly" => "butterfly",
}

const ICONS: &[(&str, &[u8])] = &[
    (
        "icons/midi/audition.svg",
        include_bytes!("../../../assets/icons/midi/audition.svg"),
    ),
    (
        "icons/device/keyboard.svg",
        include_bytes!("../../../assets/icons/device/keyboard.svg"),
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
        "icons/browser-result/clip.svg",
        include_bytes!("../../../assets/icons/browser-result/clip.svg"),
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

fn icons() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    ICONS.iter().chain(BROWSER_FILES).copied()
}

impl gpui::AssetSource for HexAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(icons()
            .find(|(name, _)| *name == path)
            .map(|(_, data)| Cow::Borrowed(data)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(icons()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| name.into())
            .collect())
    }
}

/// Refuse to open an editor whose host did not install the embedded catalog.
pub fn validate(cx: &gpui::App) -> Result<(), String> {
    for (path, expected) in icons() {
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
