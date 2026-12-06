//! Independent application theme preferences covering core UI roles and the
//! ten semantic element colors used for tracks, clips, sections, and collections.
//!
//! Existing v1 four-color documents load losslessly with the shipped element
//! palette. Customized element palettes persist as v2 documents; default element
//! palettes continue writing v1 so older readers remain compatible. Malformed
//! and future-version documents are rejected without modification.
use crate::storage::{
    MAX_DOCUMENT_BYTES, PreferencesError, app_support_dir_from, atomic_save, read_document,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const THEME_DOCUMENT_VERSION_V1: u32 = 1;
const THEME_DOCUMENT_VERSION_V2: u32 = 2;

/// Stable app-support location for the independent application theme.
pub fn theme_preferences_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("theme.json")
}

/// The ten editable semantic element colors used for tracks, clips, sections,
/// browser collections, tags, focal points, and modulators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElementPalette {
    pub gray: RgbColor,
    pub red: RgbColor,
    pub orange: RgbColor,
    pub amber: RgbColor,
    pub olive: RgbColor,
    pub green: RgbColor,
    pub cyan: RgbColor,
    pub blue: RgbColor,
    pub violet: RgbColor,
    pub rose: RgbColor,
}

impl Default for ElementPalette {
    fn default() -> Self {
        Self {
            gray: RgbColor::new(0xa4, 0xa4, 0xa4),
            red: RgbColor::new(0xce, 0x79, 0x67),
            orange: RgbColor::new(0xd7, 0x96, 0x59),
            amber: RgbColor::new(0xc5, 0xae, 0x5b),
            olive: RgbColor::new(0x95, 0xb5, 0x6b),
            green: RgbColor::new(0x6b, 0xb6, 0x8b),
            cyan: RgbColor::new(0x6b, 0xb3, 0xaa),
            blue: RgbColor::new(0x80, 0x9f, 0xca),
            violet: RgbColor::new(0xb7, 0x80, 0xad),
            rose: RgbColor::new(0xd3, 0x7c, 0x94),
        }
    }
}

/// The editable colors of the application palette: four core UI roles plus the
/// ten semantic element colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemePreferences {
    pub background: RgbColor,
    pub text: RgbColor,
    pub primary: RgbColor,
    pub secondary: RgbColor,
    #[serde(default)]
    pub elements: ElementPalette,
}

impl Default for ThemePreferences {
    fn default() -> Self {
        Self {
            background: RgbColor::new(0x1b, 0x1b, 0x1b),
            text: RgbColor::new(0xd2, 0xd2, 0xd2),
            primary: RgbColor::new(0x3b, 0x95, 0xdf),
            secondary: RgbColor::new(0x75, 0xba, 0xff),
            elements: ElementPalette::default(),
        }
    }
}

impl ThemePreferences {
    /// True when this palette uses the shipped element colors and can persist
    /// losslessly in the v1 four-color schema.
    pub fn is_v1_compatible(&self) -> bool {
        self.elements == ElementPalette::default()
    }
}

/// One opaque eight-bit RGB value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RgbColor {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl RgbColor {
    pub const fn new(red: u8, green: u8, blue: u8) -> Self {
        Self { red, green, blue }
    }

    pub const fn packed(self) -> u32 {
        ((self.red as u32) << 16) | ((self.green as u32) << 8) | self.blue as u32
    }
}

#[derive(Deserialize)]
struct VersionHeader {
    version: u32,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CoreColorsV1 {
    background: RgbColor,
    text: RgbColor,
    primary: RgbColor,
    secondary: RgbColor,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeDocumentV1 {
    version: u32,
    colors: CoreColorsV1,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeDocumentV2 {
    version: u32,
    colors: CoreColorsV1,
    elements: ElementPalette,
}

/// Load theme colors. Missing settings use the shipped palette; v1 documents
/// load with default element colors; malformed or future-version documents are
/// returned as errors without modification.
pub fn load_theme_preferences(path: &Path) -> Result<ThemePreferences, PreferencesError> {
    let Some(bytes) = read_document(path)? else {
        return Ok(ThemePreferences::default());
    };
    let header: VersionHeader = serde_json::from_slice(&bytes)
        .map_err(|error| PreferencesError::InvalidDocument(error.to_string()))?;
    match header.version {
        THEME_DOCUMENT_VERSION_V1 => {
            let document: ThemeDocumentV1 = serde_json::from_slice(&bytes)
                .map_err(|error| PreferencesError::InvalidDocument(error.to_string()))?;
            Ok(ThemePreferences {
                background: document.colors.background,
                text: document.colors.text,
                primary: document.colors.primary,
                secondary: document.colors.secondary,
                elements: ElementPalette::default(),
            })
        }
        THEME_DOCUMENT_VERSION_V2 => {
            let document: ThemeDocumentV2 = serde_json::from_slice(&bytes)
                .map_err(|error| PreferencesError::InvalidDocument(error.to_string()))?;
            Ok(ThemePreferences {
                background: document.colors.background,
                text: document.colors.text,
                primary: document.colors.primary,
                secondary: document.colors.secondary,
                elements: document.elements,
            })
        }
        other => Err(PreferencesError::InvalidDocument(format!(
            "unsupported version {other}"
        ))),
    }
}

/// Atomically save theme colors without replacing malformed or future settings.
pub fn save_theme_preferences(
    path: &Path,
    colors: &ThemePreferences,
) -> Result<(), PreferencesError> {
    let _ = load_theme_preferences(path)?;
    let core = CoreColorsV1 {
        background: colors.background,
        text: colors.text,
        primary: colors.primary,
        secondary: colors.secondary,
    };
    let bytes = if colors.is_v1_compatible() {
        serde_json::to_vec(&ThemeDocumentV1 {
            version: THEME_DOCUMENT_VERSION_V1,
            colors: core,
        })
    } else {
        serde_json::to_vec(&ThemeDocumentV2 {
            version: THEME_DOCUMENT_VERSION_V2,
            colors: core,
            elements: colors.elements,
        })
    }
    .map_err(|error| PreferencesError::InvalidDocument(error.to_string()))?;
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(PreferencesError::DocumentTooLarge {
            maximum: MAX_DOCUMENT_BYTES,
        });
    }
    atomic_save(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TestDirectory;
    use std::fs;

    #[test]
    fn theme_preferences_default_and_round_trip() {
        let directory = TestDirectory::new("hex-theme-prefs");
        let path = directory.0.join("theme.json");
        let defaults = ThemePreferences::default();
        assert_eq!(
            load_theme_preferences(&path).expect("missing theme"),
            defaults
        );
        let custom_core = ThemePreferences {
            background: RgbColor::new(0x18, 0x20, 0x29),
            text: RgbColor::new(0xd9, 0xdf, 0xe6),
            primary: RgbColor::new(0xff, 0x74, 0x55),
            secondary: RgbColor::new(0x61, 0xdf, 0xd5),
            elements: ElementPalette::default(),
        };
        save_theme_preferences(&path, &custom_core).expect("save v1 theme");
        let v1_json = fs::read_to_string(&path).expect("read v1 json");
        assert!(v1_json.contains("\"version\":1"));
        assert!(!v1_json.contains("\"elements\""));
        assert_eq!(
            load_theme_preferences(&path).expect("load v1 theme"),
            custom_core
        );
        assert_eq!(custom_core.primary.packed(), 0xff7455);

        let mut custom_elements = custom_core;
        custom_elements.elements.red = RgbColor::new(0xff, 0x22, 0x44);
        custom_elements.elements.cyan = RgbColor::new(0x10, 0xcc, 0xdd);
        custom_elements.elements.gray = RgbColor::new(0x88, 0x90, 0x98);
        save_theme_preferences(&path, &custom_elements).expect("save v2 theme");
        let v2_json = fs::read_to_string(&path).expect("read v2 json");
        assert!(v2_json.contains("\"version\":2"));
        assert!(v2_json.contains("\"elements\""));
        assert_eq!(
            load_theme_preferences(&path).expect("load v2 theme"),
            custom_elements
        );
    }

    #[test]
    fn legacy_v1_theme_document_loads_with_default_element_palette() {
        let directory = TestDirectory::new("hex-theme-prefs");
        let path = directory.0.join("theme.json");
        fs::write(
            &path,
            br#"{"version":1,"colors":{"background":{"red":24,"green":32,"blue":41},"text":{"red":217,"green":223,"blue":230},"primary":{"red":255,"green":116,"blue":85},"secondary":{"red":97,"green":223,"blue":213}}}"#,
        )
        .expect("write v1 fixture");
        let loaded = load_theme_preferences(&path).expect("load legacy v1");
        assert_eq!(loaded.background, RgbColor::new(24, 32, 41));
        assert_eq!(loaded.elements, ElementPalette::default());
    }

    #[test]
    fn malformed_and_future_theme_documents_are_preserved() {
        let directory = TestDirectory::new("hex-theme-prefs");
        let path = directory.0.join("theme.json");
        for bytes in [
            b"not json".as_slice(),
            br#"{"version":99,"colors":{"background":{"red":1,"green":2,"blue":3},"text":{"red":4,"green":5,"blue":6},"primary":{"red":7,"green":8,"blue":9},"secondary":{"red":10,"green":11,"blue":12}}}"#.as_slice(),
            br#"{"version":2,"colors":{"background":{"red":1,"green":2,"blue":3},"text":{"red":4,"green":5,"blue":6},"primary":{"red":7,"green":8,"blue":9},"secondary":{"red":10,"green":11,"blue":12}}}"#.as_slice(),
            br#"{"version":1,"colors":{"background":{"red":1,"green":2,"blue":3},"text":{"red":4,"green":5,"blue":6},"primary":{"red":7,"green":8,"blue":9},"secondary":{"red":10,"green":11,"blue":12}},"elements":{}}"#.as_slice(),
        ] {
            fs::write(&path, bytes).expect("write invalid theme fixture");
            assert!(matches!(
                load_theme_preferences(&path),
                Err(PreferencesError::InvalidDocument(_))
            ));
            assert!(matches!(
                save_theme_preferences(&path, &ThemePreferences::default()),
                Err(PreferencesError::InvalidDocument(_))
            ));
            assert_eq!(fs::read(&path).expect("read preserved theme"), bytes);
        }
    }

    #[test]
    fn theme_rgb_channels_are_bounded_by_the_serialized_type() {
        let directory = TestDirectory::new("hex-theme-prefs");
        let path = directory.0.join("theme.json");
        fs::write(
            &path,
            br#"{"version":1,"colors":{"background":{"red":256,"green":0,"blue":0},"text":{"red":0,"green":0,"blue":0},"primary":{"red":0,"green":0,"blue":0},"secondary":{"red":0,"green":0,"blue":0}}}"#,
        )
        .expect("write invalid channel fixture");
        assert!(matches!(
            load_theme_preferences(&path),
            Err(PreferencesError::InvalidDocument(_))
        ));
    }
}
