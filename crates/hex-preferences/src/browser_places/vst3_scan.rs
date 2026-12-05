//! VST3 scan source preferences and validated mutation helpers.

use super::BrowserPlaces;
use crate::storage::{PreferencesError, StoredPath, validate_saved_path};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vst3ScanSources {
    pub system: bool,
    pub user: bool,
    pub custom_enabled: bool,
    pub custom_folder: Option<PathBuf>,
}

impl Default for Vst3ScanSources {
    fn default() -> Self {
        Self {
            system: true,
            user: true,
            custom_enabled: false,
            custom_folder: None,
        }
    }
}

impl Vst3ScanSources {
    pub fn validate(&self) -> Result<(), PreferencesError> {
        if let Some(folder) = self.custom_folder.as_deref() {
            validate_saved_path(folder)?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredVst3ScanSources {
    system: bool,
    user: bool,
    custom_enabled: bool,
    custom_folder: Option<StoredPath>,
}

impl BrowserPlaces {
    pub fn vst3_scan_sources(&self) -> &Vst3ScanSources {
        &self.vst3_scan_sources
    }

    pub fn set_vst3_scan_sources(
        &mut self,
        sources: Vst3ScanSources,
    ) -> Result<(), PreferencesError> {
        sources.validate()?;
        self.vst3_scan_sources = sources;
        Ok(())
    }

    pub fn set_vst3_scan_system(&mut self, enabled: bool) {
        self.vst3_scan_sources.system = enabled;
    }

    pub fn set_vst3_scan_user(&mut self, enabled: bool) {
        self.vst3_scan_sources.user = enabled;
    }

    pub fn set_vst3_scan_custom_enabled(&mut self, enabled: bool) {
        self.vst3_scan_sources.custom_enabled = enabled;
    }

    pub fn set_vst3_scan_custom_folder(
        &mut self,
        folder: Option<PathBuf>,
    ) -> Result<(), PreferencesError> {
        if let Some(path) = folder.as_deref() {
            validate_saved_path(path)?;
        }
        self.vst3_scan_sources.custom_folder = folder;
        Ok(())
    }
}

pub(super) fn decode_vst3_scan_sources(
    scan: StoredVst3ScanSources,
) -> Result<Vst3ScanSources, PreferencesError> {
    let custom_folder = scan.custom_folder.map(StoredPath::into_path).transpose()?;
    let sources = Vst3ScanSources {
        system: scan.system,
        user: scan.user,
        custom_enabled: scan.custom_enabled,
        custom_folder,
    };
    sources.validate()?;
    Ok(sources)
}

pub(super) fn encode_vst3_scan_sources(
    scan: &Vst3ScanSources,
) -> Result<Option<StoredVst3ScanSources>, PreferencesError> {
    scan.validate()?;
    if *scan == Vst3ScanSources::default() {
        return Ok(None);
    }
    let custom_folder = scan
        .custom_folder
        .as_deref()
        .map(StoredPath::from_path)
        .transpose()?;
    Ok(Some(StoredVst3ScanSources {
        system: scan.system,
        user: scan.user,
        custom_enabled: scan.custom_enabled,
        custom_folder,
    }))
}
