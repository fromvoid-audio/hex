//! Validated new-track gain and group auto-color policy, independent of
//! project data and history.
//!
//! The persisted linear amplitude matches the track control's 0..=2 contract;
//! zero represents negative infinity dB. Existing v1 documents load losslessly
//! with `auto_color_group_tracks = false`; enabling group auto-color persists
//! as a v2 document. Filesystem work stays off UI/audio callbacks.
use crate::storage::{
    MAX_DOCUMENT_BYTES, PreferencesError, app_support_dir_from, atomic_save, read_document,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const TRACK_DEFAULTS_DOCUMENT_VERSION_V1: u32 = 1;
const TRACK_DEFAULTS_DOCUMENT_VERSION_V2: u32 = 2;

/// Default gain for newly created ordinary tracks (linear amplitude) and
/// automatic group-color inheritance policy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackDefaults {
    gain: f32,
    auto_color_group_tracks: bool,
}

const fn default_gain() -> f32 {
    // 10^(-12/20), rounded to f32, as used by the normal track gain control.
    0.251_188_64
}

impl Default for TrackDefaults {
    fn default() -> Self {
        Self {
            gain: default_gain(),
            auto_color_group_tracks: false,
        }
    }
}

impl TrackDefaults {
    /// Construct a gain accepted by the canonical track volume control with
    /// group auto-color disabled.
    pub fn new(gain: f32) -> Result<Self, PreferencesError> {
        if !gain.is_finite() || !(0.0..=2.0).contains(&gain) {
            return Err(PreferencesError::InvalidDocument(
                "track default gain must be finite and within 0..2".into(),
            ));
        }
        Ok(Self {
            gain,
            auto_color_group_tracks: false,
        })
    }

    pub fn with_auto_color_group_tracks(mut self, enabled: bool) -> Self {
        self.auto_color_group_tracks = enabled;
        self
    }

    pub fn gain(self) -> f32 {
        self.gain
    }

    pub fn auto_color_group_tracks(self) -> bool {
        self.auto_color_group_tracks
    }

    pub fn is_v1_compatible(self) -> bool {
        !self.auto_color_group_tracks
    }
}

#[derive(Deserialize)]
struct VersionHeader {
    version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPreferencesV1 {
    #[serde(default = "default_gain")]
    gain: f32,
}
impl Default for StoredPreferencesV1 {
    fn default() -> Self {
        Self {
            gain: default_gain(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentV1 {
    version: u32,
    #[serde(default)]
    preferences: StoredPreferencesV1,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPreferencesV2 {
    #[serde(default = "default_gain")]
    gain: f32,
    #[serde(default)]
    auto_color_group_tracks: bool,
}
impl Default for StoredPreferencesV2 {
    fn default() -> Self {
        Self {
            gain: default_gain(),
            auto_color_group_tracks: false,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentV2 {
    version: u32,
    #[serde(default)]
    preferences: StoredPreferencesV2,
}

pub fn track_defaults_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("track-defaults.json")
}

/// Missing documents and missing gain fields use the −12 dB default and keep
/// group auto-color disabled.
pub fn load_track_defaults(path: &Path) -> Result<TrackDefaults, PreferencesError> {
    let Some(bytes) = read_document(path)? else {
        return Ok(TrackDefaults::default());
    };
    let header: VersionHeader = serde_json::from_slice(&bytes)
        .map_err(|error| PreferencesError::InvalidDocument(error.to_string()))?;
    match header.version {
        TRACK_DEFAULTS_DOCUMENT_VERSION_V1 => {
            let document: DocumentV1 = serde_json::from_slice(&bytes)
                .map_err(|error| PreferencesError::InvalidDocument(error.to_string()))?;
            TrackDefaults::new(document.preferences.gain)
        }
        TRACK_DEFAULTS_DOCUMENT_VERSION_V2 => {
            let document: DocumentV2 = serde_json::from_slice(&bytes)
                .map_err(|error| PreferencesError::InvalidDocument(error.to_string()))?;
            Ok(TrackDefaults::new(document.preferences.gain)?
                .with_auto_color_group_tracks(document.preferences.auto_color_group_tracks))
        }
        other => Err(PreferencesError::InvalidDocument(format!(
            "unsupported version {other}"
        ))),
    }
}

/// Refuse to overwrite an unsupported or malformed document; publish atomically.
pub fn save_track_defaults(
    path: &Path,
    preferences: TrackDefaults,
) -> Result<(), PreferencesError> {
    let preferences = TrackDefaults::new(preferences.gain)?
        .with_auto_color_group_tracks(preferences.auto_color_group_tracks);
    let _ = load_track_defaults(path)?;
    let bytes = if preferences.is_v1_compatible() {
        serde_json::to_vec(&DocumentV1 {
            version: TRACK_DEFAULTS_DOCUMENT_VERSION_V1,
            preferences: StoredPreferencesV1 {
                gain: preferences.gain,
            },
        })
    } else {
        serde_json::to_vec(&DocumentV2 {
            version: TRACK_DEFAULTS_DOCUMENT_VERSION_V2,
            preferences: StoredPreferencesV2 {
                gain: preferences.gain,
                auto_color_group_tracks: preferences.auto_color_group_tracks,
            },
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

    #[test]
    fn missing_and_absent_gain_default_to_minus_twelve_db_and_roundtrip() {
        let dir = TestDirectory::new("hex-track-defaults");
        let path = dir.0.join("track-defaults.json");
        let default = load_track_defaults(&path).unwrap();
        assert!((20.0 * default.gain().log10() + 12.0).abs() < 0.000_01);
        assert!(!default.auto_color_group_tracks());
        assert!(!path.exists());
        for data in [
            br#"{"version":1}"#.as_slice(),
            br#"{"version":1,"preferences":{}}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert_eq!(load_track_defaults(&path).unwrap(), default);
        }
        for gain in [0.0, 0.125, 1.0, 2.0] {
            let value = TrackDefaults::new(gain).unwrap();
            save_track_defaults(&path, value).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(raw.contains("\"version\":1"));
            assert_eq!(load_track_defaults(&path).unwrap(), value);

            let auto_colored = value.with_auto_color_group_tracks(true);
            save_track_defaults(&path, auto_colored).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(raw.contains("\"version\":2"));
            assert_eq!(load_track_defaults(&path).unwrap(), auto_colored);
        }
    }

    #[test]
    fn invalid_values_and_malformed_documents_are_refused_without_overwrite() {
        let dir = TestDirectory::new("hex-track-defaults");
        let path = dir.0.join("track-defaults.json");
        for gain in [f32::NAN, f32::INFINITY, -0.1, 2.01] {
            assert!(TrackDefaults::new(gain).is_err());
        }
        for data in [
            b"bad json".as_slice(),
            br#"{"version":99,"preferences":{"gain":1}}"#,
            br#"{"version":1,"preferences":{"gain":2.1}}"#,
            br#"{"version":1,"preferences":{"gain":1,"unknown":true}}"#,
            br#"{"version":1,"preferences":{"gain":1,"auto_color_group_tracks":true}}"#,
            br#"{"version":2,"preferences":{"gain":1,"unknown":true}}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(load_track_defaults(&path).is_err());
            assert!(save_track_defaults(&path, TrackDefaults::default()).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), data);
        }
        let parent = dir.0.join("file");
        std::fs::write(&parent, b"keep").unwrap();
        assert!(save_track_defaults(&parent.join("prefs.json"), TrackDefaults::default()).is_err());
        assert_eq!(std::fs::read(parent).unwrap(), b"keep");
    }
}
