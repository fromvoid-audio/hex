//! Validated UI scale preference (`90%`–`150%`, default `100%`), independent of project data.
//! Persisted off UI/audio callbacks using the versioned atomic storage helpers.
use crate::storage::{
    DOCUMENT_VERSION, PreferencesError, VersionedDocument, app_support_dir_from, load_versioned,
    save_versioned,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default UI scale percentage (`100%`, 16 px base rem size).
pub const DEFAULT_UI_SCALE_PERCENT: u16 = 100;

/// Supported discrete UI scale percentages exposed in Settings → Appearance.
pub const SUPPORTED_UI_SCALES: [u16; 5] = [90, 100, 110, 125, 150];

/// Base GPUI rem size in logical pixels at `100%` scale.
pub const BASE_REM_SIZE_PX: f32 = 16.0;

/// Global application UI scale preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiScalePreferences {
    scale_percent: u16,
}

const fn default_scale_percent() -> u16 {
    DEFAULT_UI_SCALE_PERCENT
}

impl Default for UiScalePreferences {
    fn default() -> Self {
        Self {
            scale_percent: default_scale_percent(),
        }
    }
}

impl UiScalePreferences {
    /// Construct a validated UI scale preference from [`SUPPORTED_UI_SCALES`].
    pub fn new(scale_percent: u16) -> Result<Self, PreferencesError> {
        if !SUPPORTED_UI_SCALES.contains(&scale_percent) {
            return Err(PreferencesError::InvalidDocument(format!(
                "ui scale {scale_percent}% must be one of {:?}",
                SUPPORTED_UI_SCALES
            )));
        }
        Ok(Self { scale_percent })
    }

    pub fn scale_percent(self) -> u16 {
        self.scale_percent
    }

    pub fn rem_size_px(self) -> f32 {
        BASE_REM_SIZE_PX * (f32::from(self.scale_percent) / 100.0)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPreferences {
    #[serde(default = "default_scale_percent")]
    scale_percent: u16,
}

impl Default for StoredPreferences {
    fn default() -> Self {
        Self {
            scale_percent: default_scale_percent(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    #[serde(default)]
    preferences: StoredPreferences,
}

impl VersionedDocument for Document {
    fn version(&self) -> u32 {
        self.version
    }
}

pub fn ui_scale_preferences_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("ui-scale.json")
}

/// Missing documents and omitted fields default to `100%` without writing to disk.
pub fn load_ui_scale_preferences(path: &Path) -> Result<UiScalePreferences, PreferencesError> {
    load_versioned::<Document, _>(path, UiScalePreferences::default, |document| {
        UiScalePreferences::new(document.preferences.scale_percent)
    })
}

/// Refuse to overwrite an unsupported or malformed document; publish atomically.
pub fn save_ui_scale_preferences(
    path: &Path,
    preferences: UiScalePreferences,
) -> Result<(), PreferencesError> {
    let preferences = UiScalePreferences::new(preferences.scale_percent)?;
    save_versioned(
        path,
        |existing| load_ui_scale_preferences(existing).map(|_| ()),
        &Document {
            version: DOCUMENT_VERSION,
            preferences: StoredPreferences {
                scale_percent: preferences.scale_percent,
            },
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TestDirectory;

    #[test]
    fn missing_and_absent_ui_scale_default_to_100_and_roundtrip() {
        let dir = TestDirectory::new("hex-ui-scale");
        let path = dir.0.join("ui-scale.json");
        let default = load_ui_scale_preferences(&path).unwrap();
        assert_eq!(default.scale_percent(), 100);
        assert_eq!(default.rem_size_px(), 16.0);
        assert!(!path.exists());
        for data in [
            br#"{"version":1}"#.as_slice(),
            br#"{"version":1,"preferences":{}}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert_eq!(load_ui_scale_preferences(&path).unwrap(), default);
        }
        for pct in SUPPORTED_UI_SCALES {
            let value = UiScalePreferences::new(pct).unwrap();
            save_ui_scale_preferences(&path, value).unwrap();
            assert_eq!(load_ui_scale_preferences(&path).unwrap(), value);
        }
    }

    #[test]
    fn unsupported_scales_and_malformed_documents_are_refused_without_overwrite() {
        let dir = TestDirectory::new("hex-ui-scale");
        let path = dir.0.join("ui-scale.json");
        for pct in [0, 50, 99, 101, 200] {
            assert!(UiScalePreferences::new(pct).is_err());
        }
        for data in [
            b"bad json".as_slice(),
            br#"{"version":99,"preferences":{"scale_percent":100}}"#,
            br#"{"version":1,"preferences":{"scale_percent":75}}"#,
            br#"{"version":1,"preferences":{"scale_percent":100,"unknown":true}}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(load_ui_scale_preferences(&path).is_err());
            assert!(save_ui_scale_preferences(&path, UiScalePreferences::default()).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), data);
        }
    }
}
