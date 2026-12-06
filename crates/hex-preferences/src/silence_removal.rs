//! Validated silence-removal preferences, independent of project data.
//! Persisted off UI/audio callbacks as a versioned JSON document.
use crate::storage::{
    DOCUMENT_VERSION, PreferencesError, VersionedDocument, app_support_dir_from, load_versioned,
    save_versioned,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default audible silence threshold in dBFS.
pub const DEFAULT_SILENCE_THRESHOLD_DBFS: f32 = -60.0;
/// Minimum valid audible silence threshold in dBFS.
pub const MIN_SILENCE_THRESHOLD_DBFS: f32 = -96.0;
/// Maximum valid audible silence threshold in dBFS.
pub const MAX_SILENCE_THRESHOLD_DBFS: f32 = 0.0;

/// Default minimum continuous silent duration required to trim or split a clip (ms).
pub const DEFAULT_MIN_SILENCE_MS: u64 = 150;
/// Minimum valid continuous silent duration (ms).
pub const MIN_SILENCE_MS: u64 = 10;
/// Maximum valid continuous silent duration (ms).
pub const MAX_SILENCE_MS: u64 = 5_000;

/// Default pre-roll kept ahead of each audible onset (ms).
pub const DEFAULT_SILENCE_LEAD_PAD_MS: u64 = 10;
/// Maximum valid pre-roll padding (ms).
pub const MAX_SILENCE_LEAD_PAD_MS: u64 = 500;

/// Default post-roll kept after each audible offset (ms).
pub const DEFAULT_SILENCE_TRAIL_PAD_MS: u64 = 40;
/// Maximum valid post-roll padding (ms).
pub const MAX_SILENCE_TRAIL_PAD_MS: u64 = 1_000;

/// Global silence-removal tuning parameters applied when removing silence from
/// Arrangement audio clips or time selections.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SilenceRemovalPreferences {
    threshold_dbfs: f32,
    min_silence_ms: u64,
    lead_pad_ms: u64,
    trail_pad_ms: u64,
}

const fn default_threshold_dbfs() -> f32 {
    DEFAULT_SILENCE_THRESHOLD_DBFS
}

const fn default_min_silence_ms() -> u64 {
    DEFAULT_MIN_SILENCE_MS
}

const fn default_lead_pad_ms() -> u64 {
    DEFAULT_SILENCE_LEAD_PAD_MS
}

const fn default_trail_pad_ms() -> u64 {
    DEFAULT_SILENCE_TRAIL_PAD_MS
}

impl Default for SilenceRemovalPreferences {
    fn default() -> Self {
        Self {
            threshold_dbfs: default_threshold_dbfs(),
            min_silence_ms: default_min_silence_ms(),
            lead_pad_ms: default_lead_pad_ms(),
            trail_pad_ms: default_trail_pad_ms(),
        }
    }
}

impl SilenceRemovalPreferences {
    /// Construct validated silence-removal settings within documented bounds.
    pub fn new(
        threshold_dbfs: f32,
        min_silence_ms: u64,
        lead_pad_ms: u64,
        trail_pad_ms: u64,
    ) -> Result<Self, PreferencesError> {
        if !threshold_dbfs.is_finite()
            || !(MIN_SILENCE_THRESHOLD_DBFS..=MAX_SILENCE_THRESHOLD_DBFS).contains(&threshold_dbfs)
        {
            return Err(PreferencesError::InvalidDocument(
                "silence threshold must be finite and within -96..=0 dbfs".into(),
            ));
        }
        if !(MIN_SILENCE_MS..=MAX_SILENCE_MS).contains(&min_silence_ms) {
            return Err(PreferencesError::InvalidDocument(
                "minimum silence duration must be within 10..=5000 ms".into(),
            ));
        }
        if lead_pad_ms > MAX_SILENCE_LEAD_PAD_MS {
            return Err(PreferencesError::InvalidDocument(
                "silence lead pad must be within 0..=500 ms".into(),
            ));
        }
        if trail_pad_ms > MAX_SILENCE_TRAIL_PAD_MS {
            return Err(PreferencesError::InvalidDocument(
                "silence trail pad must be within 0..=1000 ms".into(),
            ));
        }
        let threshold_dbfs = if threshold_dbfs == 0.0 {
            0.0
        } else {
            threshold_dbfs
        };
        Ok(Self {
            threshold_dbfs,
            min_silence_ms,
            lead_pad_ms,
            trail_pad_ms,
        })
    }

    pub fn threshold_dbfs(self) -> f32 {
        self.threshold_dbfs
    }

    pub fn min_silence_ms(self) -> u64 {
        self.min_silence_ms
    }

    pub fn lead_pad_ms(self) -> u64 {
        self.lead_pad_ms
    }

    pub fn trail_pad_ms(self) -> u64 {
        self.trail_pad_ms
    }

    pub fn with_threshold_dbfs(self, threshold_dbfs: f32) -> Result<Self, PreferencesError> {
        Self::new(
            threshold_dbfs,
            self.min_silence_ms,
            self.lead_pad_ms,
            self.trail_pad_ms,
        )
    }

    pub fn with_min_silence_ms(self, min_silence_ms: u64) -> Result<Self, PreferencesError> {
        Self::new(
            self.threshold_dbfs,
            min_silence_ms,
            self.lead_pad_ms,
            self.trail_pad_ms,
        )
    }

    pub fn with_lead_pad_ms(self, lead_pad_ms: u64) -> Result<Self, PreferencesError> {
        Self::new(
            self.threshold_dbfs,
            self.min_silence_ms,
            lead_pad_ms,
            self.trail_pad_ms,
        )
    }

    pub fn with_trail_pad_ms(self, trail_pad_ms: u64) -> Result<Self, PreferencesError> {
        Self::new(
            self.threshold_dbfs,
            self.min_silence_ms,
            self.lead_pad_ms,
            trail_pad_ms,
        )
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPreferences {
    #[serde(default = "default_threshold_dbfs")]
    threshold_dbfs: f32,
    #[serde(default = "default_min_silence_ms")]
    min_silence_ms: u64,
    #[serde(default = "default_lead_pad_ms")]
    lead_pad_ms: u64,
    #[serde(default = "default_trail_pad_ms")]
    trail_pad_ms: u64,
}

impl Default for StoredPreferences {
    fn default() -> Self {
        Self {
            threshold_dbfs: default_threshold_dbfs(),
            min_silence_ms: default_min_silence_ms(),
            lead_pad_ms: default_lead_pad_ms(),
            trail_pad_ms: default_trail_pad_ms(),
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

pub fn silence_removal_preferences_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("silence-removal.json")
}

/// Missing documents and omitted fields use defaults without writing to disk.
pub fn load_silence_removal_preferences(
    path: &Path,
) -> Result<SilenceRemovalPreferences, PreferencesError> {
    load_versioned::<Document, _>(path, SilenceRemovalPreferences::default, |document| {
        SilenceRemovalPreferences::new(
            document.preferences.threshold_dbfs,
            document.preferences.min_silence_ms,
            document.preferences.lead_pad_ms,
            document.preferences.trail_pad_ms,
        )
    })
}

/// Refuse to overwrite an unsupported or malformed document; publish atomically.
pub fn save_silence_removal_preferences(
    path: &Path,
    preferences: SilenceRemovalPreferences,
) -> Result<(), PreferencesError> {
    let preferences = SilenceRemovalPreferences::new(
        preferences.threshold_dbfs,
        preferences.min_silence_ms,
        preferences.lead_pad_ms,
        preferences.trail_pad_ms,
    )?;
    save_versioned(
        path,
        |existing| load_silence_removal_preferences(existing).map(|_| ()),
        &Document {
            version: DOCUMENT_VERSION,
            preferences: StoredPreferences {
                threshold_dbfs: preferences.threshold_dbfs,
                min_silence_ms: preferences.min_silence_ms,
                lead_pad_ms: preferences.lead_pad_ms,
                trail_pad_ms: preferences.trail_pad_ms,
            },
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TestDirectory;

    #[test]
    fn missing_and_partial_documents_default_and_roundtrip() {
        let dir = TestDirectory::new("hex-silence-removal");
        let path = dir.0.join("silence-removal.json");
        let default = load_silence_removal_preferences(&path).unwrap();
        assert_eq!(default.threshold_dbfs(), -60.0);
        assert_eq!(default.min_silence_ms(), 150);
        assert_eq!(default.lead_pad_ms(), 10);
        assert_eq!(default.trail_pad_ms(), 40);
        assert!(!path.exists());

        for data in [
            br#"{"version":1}"#.as_slice(),
            br#"{"version":1,"preferences":{}}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert_eq!(load_silence_removal_preferences(&path).unwrap(), default);
        }

        std::fs::write(
            &path,
            br#"{"version":1,"preferences":{"threshold_dbfs":-42.5}}"#,
        )
        .unwrap();
        let partial = load_silence_removal_preferences(&path).unwrap();
        assert_eq!(partial.threshold_dbfs(), -42.5);
        assert_eq!(partial.min_silence_ms(), 150);
        assert_eq!(partial.lead_pad_ms(), 10);
        assert_eq!(partial.trail_pad_ms(), 40);

        for value in [
            SilenceRemovalPreferences::new(-96.0, 10, 0, 0).unwrap(),
            SilenceRemovalPreferences::new(-36.5, 250, 25, 120).unwrap(),
            SilenceRemovalPreferences::new(-0.0, 5_000, 500, 1_000).unwrap(),
        ] {
            save_silence_removal_preferences(&path, value).unwrap();
            assert_eq!(load_silence_removal_preferences(&path).unwrap(), value);
        }
    }

    #[test]
    fn invalid_values_and_malformed_documents_are_refused_without_overwrite() {
        let dir = TestDirectory::new("hex-silence-removal-invalid");
        let path = dir.0.join("silence-removal.json");

        for bad in [
            SilenceRemovalPreferences::new(f32::NAN, 150, 10, 40),
            SilenceRemovalPreferences::new(f32::INFINITY, 150, 10, 40),
            SilenceRemovalPreferences::new(f32::NEG_INFINITY, 150, 10, 40),
            SilenceRemovalPreferences::new(-96.1, 150, 10, 40),
            SilenceRemovalPreferences::new(0.1, 150, 10, 40),
            SilenceRemovalPreferences::new(-60.0, 9, 10, 40),
            SilenceRemovalPreferences::new(-60.0, 5_001, 10, 40),
            SilenceRemovalPreferences::new(-60.0, 150, 501, 40),
            SilenceRemovalPreferences::new(-60.0, 150, 10, 1_001),
        ] {
            assert!(bad.is_err());
        }

        for data in [
            b"bad json".as_slice(),
            br#"{"version":99,"preferences":{"threshold_dbfs":-60.0}}"#,
            br#"{"version":1,"preferences":{"threshold_dbfs":1.0}}"#,
            br#"{"version":1,"preferences":{"min_silence_ms":5}}"#,
            br#"{"version":1,"preferences":{"lead_pad_ms":600}}"#,
            br#"{"version":1,"preferences":{"trail_pad_ms":1500}}"#,
            br#"{"version":1,"preferences":{"threshold_dbfs":-60.0,"unknown":true}}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(load_silence_removal_preferences(&path).is_err());
            assert!(
                save_silence_removal_preferences(&path, SilenceRemovalPreferences::default())
                    .is_err()
            );
            assert_eq!(std::fs::read(&path).unwrap(), data);
        }

        let parent = dir.0.join("file");
        std::fs::write(&parent, b"keep").unwrap();
        assert!(
            save_silence_removal_preferences(
                &parent.join("prefs.json"),
                SilenceRemovalPreferences::default()
            )
            .is_err()
        );
        assert_eq!(std::fs::read(parent).unwrap(), b"keep");
    }
}
