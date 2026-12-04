//! Validated waveform threshold reference line preference, independent of project data.
//! Stored in dBFS (`-60.0..=0.0`, default `-6.0`) and persisted off UI/audio callbacks.
use crate::storage::{
    DOCUMENT_VERSION, PreferencesError, VersionedDocument, app_support_dir_from, load_versioned,
    save_versioned,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default waveform threshold reference line in dBFS.
pub const DEFAULT_WAVEFORM_THRESHOLD_DBFS: f32 = -6.0;
/// Minimum valid waveform threshold reference line in dBFS.
pub const MIN_WAVEFORM_THRESHOLD_DBFS: f32 = -60.0;
/// Maximum valid waveform threshold reference line in dBFS.
pub const MAX_WAVEFORM_THRESHOLD_DBFS: f32 = 0.0;

/// Global reference threshold line displayed across the live waveform view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaveformThresholdPreferences {
    threshold_dbfs: f32,
}

const fn default_threshold_dbfs() -> f32 {
    DEFAULT_WAVEFORM_THRESHOLD_DBFS
}

impl Default for WaveformThresholdPreferences {
    fn default() -> Self {
        Self {
            threshold_dbfs: default_threshold_dbfs(),
        }
    }
}

impl WaveformThresholdPreferences {
    /// Construct a validated waveform threshold in `-60.0..=0.0` dBFS.
    pub fn new(threshold_dbfs: f32) -> Result<Self, PreferencesError> {
        if !threshold_dbfs.is_finite()
            || !(MIN_WAVEFORM_THRESHOLD_DBFS..=MAX_WAVEFORM_THRESHOLD_DBFS)
                .contains(&threshold_dbfs)
        {
            return Err(PreferencesError::InvalidDocument(
                "waveform threshold must be finite and within -60..=0 dbfs".into(),
            ));
        }
        let threshold_dbfs = if threshold_dbfs == 0.0 {
            0.0
        } else {
            threshold_dbfs
        };
        Ok(Self { threshold_dbfs })
    }

    pub fn threshold_dbfs(self) -> f32 {
        self.threshold_dbfs
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPreferences {
    #[serde(default = "default_threshold_dbfs")]
    threshold_dbfs: f32,
}

impl Default for StoredPreferences {
    fn default() -> Self {
        Self {
            threshold_dbfs: default_threshold_dbfs(),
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

pub fn waveform_threshold_preferences_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("waveform-threshold.json")
}

/// Missing documents and omitted fields default to `-6.0` dBFS without writing to disk.
pub fn load_waveform_threshold_preferences(
    path: &Path,
) -> Result<WaveformThresholdPreferences, PreferencesError> {
    load_versioned::<Document, _>(path, WaveformThresholdPreferences::default, |document| {
        WaveformThresholdPreferences::new(document.preferences.threshold_dbfs)
    })
}

/// Refuse to overwrite an unsupported or malformed document; publish atomically.
pub fn save_waveform_threshold_preferences(
    path: &Path,
    preferences: WaveformThresholdPreferences,
) -> Result<(), PreferencesError> {
    let preferences = WaveformThresholdPreferences::new(preferences.threshold_dbfs)?;
    save_versioned(
        path,
        |existing| load_waveform_threshold_preferences(existing).map(|_| ()),
        &Document {
            version: DOCUMENT_VERSION,
            preferences: StoredPreferences {
                threshold_dbfs: preferences.threshold_dbfs,
            },
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TestDirectory;

    #[test]
    fn missing_and_absent_threshold_default_to_minus_six_db_and_roundtrip() {
        let dir = TestDirectory::new("hex-waveform-threshold");
        let path = dir.0.join("waveform-threshold.json");
        let default = load_waveform_threshold_preferences(&path).unwrap();
        assert_eq!(default.threshold_dbfs(), -6.0);
        assert!(!path.exists());
        for data in [
            br#"{"version":1}"#.as_slice(),
            br#"{"version":1,"preferences":{}}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert_eq!(load_waveform_threshold_preferences(&path).unwrap(), default);
        }
        for db in [-60.0, -24.5, -12.0, -6.0, -0.0, 0.0] {
            let value = WaveformThresholdPreferences::new(db).unwrap();
            save_waveform_threshold_preferences(&path, value).unwrap();
            assert_eq!(load_waveform_threshold_preferences(&path).unwrap(), value);
        }
    }

    #[test]
    fn invalid_values_and_malformed_documents_are_refused_without_overwrite() {
        let dir = TestDirectory::new("hex-waveform-threshold");
        let path = dir.0.join("waveform-threshold.json");
        for db in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -60.1, 0.1] {
            assert!(WaveformThresholdPreferences::new(db).is_err());
        }
        for data in [
            b"bad json".as_slice(),
            br#"{"version":99,"preferences":{"threshold_dbfs":-6.0}}"#,
            br#"{"version":1,"preferences":{"threshold_dbfs":1.0}}"#,
            br#"{"version":1,"preferences":{"threshold_dbfs":-61.0}}"#,
            br#"{"version":1,"preferences":{"threshold_dbfs":-6.0,"unknown":true}}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(load_waveform_threshold_preferences(&path).is_err());
            assert!(
                save_waveform_threshold_preferences(&path, WaveformThresholdPreferences::default())
                    .is_err()
            );
            assert_eq!(std::fs::read(&path).unwrap(), data);
        }
        let parent = dir.0.join("file");
        std::fs::write(&parent, b"keep").unwrap();
        assert!(
            save_waveform_threshold_preferences(
                &parent.join("prefs.json"),
                WaveformThresholdPreferences::default()
            )
            .is_err()
        );
        assert_eq!(std::fs::read(parent).unwrap(), b"keep");
    }
}
