//! Spectrum view settings. Measured gains, media and frozen histories are transient.
use crate::storage::{
    DOCUMENT_VERSION, PreferencesError, VersionedDocument, load_versioned, save_versioned,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TerrainPreferences {
    pub enabled: bool,
    pub mono: bool,
    pub shaded: bool,
    pub highlights: bool,
    pub history: usize,
    pub detail: f32,
    pub zoom: f32,
    pub yaw: f32,
    pub pitch: f32,
}

impl Default for TerrainPreferences {
    fn default() -> Self {
        Self {
            enabled: false,
            mono: false,
            shaded: false,
            highlights: true,
            history: 340,
            detail: 1.,
            zoom: 1.,
            yaw: -0.52,
            pitch: 0.92,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    #[serde(default)]
    preferences: TerrainPreferences,
}

impl VersionedDocument for Document {
    fn version(&self) -> u32 {
        self.version
    }
}

impl TerrainPreferences {
    pub const MIN_ZOOM: f32 = 0.6;
    pub const MAX_ZOOM: f32 = 3.0;
    pub const HISTORIES: [usize; 3] = [170, 340, 510];

    fn validated(self) -> Result<Self, PreferencesError> {
        if Self::HISTORIES.contains(&self.history)
            && (0.0..=2.0).contains(&self.detail)
            && (Self::MIN_ZOOM..=Self::MAX_ZOOM).contains(&self.zoom)
            && self.yaw.is_finite()
            && (0.16..=1.4).contains(&self.pitch)
        {
            Ok(self)
        } else {
            Err(PreferencesError::InvalidDocument(
                "invalid terrain view settings".into(),
            ))
        }
    }

    pub fn load(path: &Path) -> Result<Self, PreferencesError> {
        load_versioned::<Document, _>(path, Self::default, |document| {
            document.preferences.validated()
        })
    }

    pub fn save(self, path: &Path) -> Result<(), PreferencesError> {
        save_versioned(
            path,
            |path| Self::load(path).map(|_| ()),
            &Document {
                version: DOCUMENT_VERSION,
                preferences: self.validated()?,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_valid_view_settings_round_trip_and_foreign_documents_survive() {
        let dir = crate::storage::TestDirectory::new("terrain-view");
        let path = dir.0.join("terrain.json");
        let mut prefs = TerrainPreferences::load(&path).unwrap();
        assert_eq!(prefs, TerrainPreferences::default());
        prefs.enabled = true;
        prefs.history = 510;
        prefs.pitch = 1.1;
        prefs.zoom = 3.0;
        prefs.save(&path).unwrap();
        assert_eq!(TerrainPreferences::load(&path).unwrap(), prefs);
        prefs.zoom = 3.01;
        assert!(prefs.save(&path).is_err());
        prefs.zoom = 1.;
        prefs.history = usize::MAX;
        assert!(prefs.save(&path).is_err());
        let newer = br#"{"version":2}"#;
        std::fs::write(&path, newer).unwrap();
        assert!(TerrainPreferences::default().save(&path).is_err());
        assert_eq!(std::fs::read(path).unwrap(), newer);
    }

    #[test]
    fn track_highlights_default_on_and_can_be_saved_off() {
        let dir = crate::storage::TestDirectory::new("terrain-highlights");
        let path = dir.0.join("terrain.json");
        std::fs::write(&path, br#"{"version":1,"preferences":{}}"#).unwrap();
        let mut prefs = TerrainPreferences::load(&path).unwrap();
        assert!(prefs.highlights);
        prefs.highlights = false;
        prefs.save(&path).unwrap();
        assert_eq!(TerrainPreferences::load(&path).unwrap(), prefs);
    }

    #[test]
    fn legacy_style_defaults_to_crest_and_shaded_survives_reopen() {
        let dir = crate::storage::TestDirectory::new("terrain-style");
        let path = dir.0.join("terrain.json");
        std::fs::write(
            &path,
            br#"{"version":1,"preferences":{"yaw":-0.22,"mono":true}}"#,
        )
        .unwrap();
        let mut prefs = TerrainPreferences::load(&path).unwrap();
        assert_eq!(prefs.yaw, -0.22);
        assert!(prefs.mono);
        assert!(!prefs.shaded);
        prefs.shaded = true;
        prefs.save(&path).unwrap();
        assert_eq!(TerrainPreferences::load(&path).unwrap(), prefs);
    }
}
