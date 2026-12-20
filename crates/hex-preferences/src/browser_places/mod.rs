//! Versioned browser Places, builtin source visibility/icons, sidebar layout,
//! quick collections, and VST3 scan source preferences.

mod collections;
mod sidebar;
#[cfg(test)]
mod tests;
mod vst3_scan;

pub use collections::{
    BrowserCollectionPlugin, BrowserCollectionPreference, MAX_BROWSER_COLLECTIONS,
    MAX_COLLECTION_DEVICES, MAX_COLLECTION_NAME_BYTES,
};
pub use sidebar::{BrowserSidebarSection, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH};
pub use vst3_scan::Vst3ScanSources;

use crate::storage::{
    DOCUMENT_VERSION, MAX_DOCUMENT_BYTES, MAX_TOTAL_PATH_BYTES, PreferencesError, StoredPath,
    VersionedDocument, app_support_dir_from, load_versioned, native_path_len, save_versioned,
    validate_saved_path,
};
use collections::{StoredCollectionPreference, decode_collections, encode_collections};
use serde::{Deserialize, Serialize};
use sidebar::{
    SidebarSectionPreference, StoredSidebarSectionPreference, decode_sidebar_sections,
    encode_sidebar_sections, validate_sidebar_order,
};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};
use vst3_scan::{StoredVst3ScanSources, decode_vst3_scan_sources, encode_vst3_scan_sources};

const MAX_PLACE_ICON_ID_BYTES: usize = 64;

/// Stable app-support location shared by development and review bundles.
pub fn browser_places_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("browser.json")
}

/// Stable identities independent of the user's current Home path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserBuiltin {
    Home,
    Music,
    Samples,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BuiltinPreference {
    hidden: bool,
    icon: Option<String>,
}

/// Additional browser folders, sidebar configuration, quick collections, and pane preferences.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserPlaces {
    projects_folder: Option<PathBuf>,
    omit_project_bpm: bool,
    additional: Vec<PathBuf>,
    project_stages: BTreeMap<PathBuf, ProjectStage>,
    icons: BTreeMap<PathBuf, String>,
    builtins: BTreeMap<BrowserBuiltin, BuiltinPreference>,
    hidden_places: HashSet<PathBuf>,
    sidebar_sections: BTreeMap<BrowserSidebarSection, SidebarSectionPreference>,
    sidebar_order: Vec<BrowserSidebarSection>,
    collections: Option<Vec<BrowserCollectionPreference>>,
    sidebar_width: Option<u32>,
    tags_visible: Option<bool>,
    vst3_scan_sources: Vst3ScanSources,
}

/// One optional local workflow marker per project folder. Archived is descriptive only.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStage {
    Idea,
    Production,
    Mixing,
    Mastering,
    Complete,
    Archived,
}

impl BrowserPlaces {
    pub fn project_stage(&self, path: &Path) -> Option<ProjectStage> {
        self.project_stages.get(path).copied()
    }

    pub fn set_project_stage(
        &mut self,
        path: &Path,
        stage: Option<ProjectStage>,
    ) -> Result<(), PreferencesError> {
        if let Some(stage) = stage {
            validate_saved_path(path)?;
            if !path.is_absolute() {
                return Err(PreferencesError::InvalidDocument(
                    "project stage requires an absolute path".into(),
                ));
            }
            self.project_stages.insert(path.to_owned(), stage);
        } else {
            self.project_stages.remove(path);
        }
        Ok(())
    }

    /// Keep stages independent of which sidebar folders are currently pinned.
    pub fn copy_project_stages_from(&mut self, source: &Self) {
        self.project_stages.clone_from(&source.project_stages);
    }
}

impl BrowserPlaces {
    /// Build an ordered place list, dropping duplicate exact paths and rejecting
    /// empty, NUL-bearing, or excessive input rather than silently truncating saved data.
    pub fn new(paths: impl IntoIterator<Item = PathBuf>) -> Result<Self, PreferencesError> {
        let mut additional = Vec::new();
        let mut seen = HashSet::new();
        let mut total_path_bytes = 0_usize;
        for path in paths {
            validate_saved_path(&path)?;
            if seen.insert(path.clone()) {
                total_path_bytes = total_path_bytes.checked_add(native_path_len(&path)).ok_or(
                    PreferencesError::DocumentTooLarge {
                        maximum: MAX_DOCUMENT_BYTES,
                    },
                )?;
                if total_path_bytes > MAX_TOTAL_PATH_BYTES {
                    return Err(PreferencesError::DocumentTooLarge {
                        maximum: MAX_DOCUMENT_BYTES,
                    });
                }
                additional.push(path);
            }
        }
        Ok(Self {
            projects_folder: None,
            omit_project_bpm: false,
            additional,
            project_stages: BTreeMap::new(),
            icons: BTreeMap::new(),
            builtins: BTreeMap::new(),
            hidden_places: HashSet::new(),
            sidebar_sections: BTreeMap::new(),
            sidebar_order: Vec::new(),
            collections: None,
            sidebar_width: None,
            tags_visible: None,
            vst3_scan_sources: Vst3ScanSources::default(),
        })
    }

    /// Older preferences and new installations include the project tempo.
    pub fn include_project_bpm(&self) -> bool {
        !self.omit_project_bpm
    }

    pub fn set_include_project_bpm(&mut self, enabled: bool) {
        self.omit_project_bpm = !enabled;
    }

    /// Independent of bookmarked sample folders and the last save dialog.
    pub fn projects_folder(&self) -> Option<&Path> {
        self.projects_folder.as_deref()
    }

    pub fn set_projects_folder(&mut self, folder: Option<PathBuf>) -> Result<(), PreferencesError> {
        if let Some(path) = &folder {
            validate_saved_path(path)?;
            if !path.is_absolute() {
                return Err(PreferencesError::InvalidDocument(
                    "projects folder must be absolute".into(),
                ));
            }
        }
        self.projects_folder = folder;
        Ok(())
    }

    pub fn builtin_icon(&self, source: BrowserBuiltin) -> Option<&str> {
        self.builtins
            .get(&source)
            .and_then(|value| value.icon.as_deref())
    }

    pub fn builtin_hidden(&self, source: BrowserBuiltin) -> bool {
        self.builtins.get(&source).is_some_and(|value| value.hidden)
    }

    pub fn set_builtin_icon(
        &mut self,
        source: BrowserBuiltin,
        icon: Option<&str>,
    ) -> Result<(), PreferencesError> {
        if let Some(id) = icon {
            validate_icon_id(id)?;
        }
        self.builtins.entry(source).or_default().icon = icon.map(str::to_owned);
        Ok(())
    }

    pub fn set_builtin_hidden(&mut self, source: BrowserBuiltin, hidden: bool) {
        self.builtins.entry(source).or_default().hidden = hidden;
    }

    pub fn place_hidden(&self, path: &Path) -> bool {
        self.hidden_places.contains(path)
    }

    pub fn set_place_hidden(&mut self, path: &Path, hidden: bool) -> Result<(), PreferencesError> {
        if !self.additional.iter().any(|place| place == path) {
            return Err(PreferencesError::InvalidDocument(
                "hidden source has no matching place".into(),
            ));
        }
        if hidden {
            self.hidden_places.insert(path.to_owned());
        } else {
            self.hidden_places.remove(path);
        }
        Ok(())
    }

    pub fn additional(&self) -> &[PathBuf] {
        &self.additional
    }

    /// Point an existing place at a moved folder, keeping its position, icon and
    /// hidden state. Refuses an unknown source or a destination that is already a
    /// place so two entries never alias one folder.
    pub fn relocate(&mut self, old: &Path, new: PathBuf) -> Result<(), PreferencesError> {
        validate_saved_path(&new)?;
        if self.additional.contains(&new) {
            return Err(PreferencesError::InvalidDocument(
                "relocated folder is already a place".into(),
            ));
        }
        let index = self
            .additional
            .iter()
            .position(|place| place == old)
            .ok_or_else(|| {
                PreferencesError::InvalidDocument("relocated source has no matching place".into())
            })?;
        let total = self
            .additional
            .iter()
            .enumerate()
            .filter(|(position, _)| *position != index)
            .try_fold(native_path_len(&new), |total, (_, path)| {
                total.checked_add(native_path_len(path))
            });
        if total.is_none_or(|total| total > MAX_TOTAL_PATH_BYTES) {
            return Err(PreferencesError::DocumentTooLarge {
                maximum: MAX_DOCUMENT_BYTES,
            });
        }
        if let Some(icon) = self.icons.remove(old) {
            self.icons.insert(new.clone(), icon);
        }
        if self.hidden_places.remove(old) {
            self.hidden_places.insert(new.clone());
        }
        self.additional[index] = new;
        Ok(())
    }

    /// A bounded opaque bundled-icon identifier, keyed by the original native path.
    /// Unknown identifiers survive a save; the UI owns their visible fallback.
    pub fn icon(&self, path: &Path) -> Option<&str> {
        self.icons.get(path).map(String::as_str)
    }

    pub fn icon_assignments(&self) -> impl Iterator<Item = (&Path, &str)> {
        self.icons
            .iter()
            .map(|(path, id)| (path.as_path(), id.as_str()))
    }

    pub fn set_icon(&mut self, path: &Path, id: Option<&str>) -> Result<(), PreferencesError> {
        if !self.additional.iter().any(|place| place == path) {
            return Err(PreferencesError::InvalidDocument(
                "icon has no matching place".into(),
            ));
        }
        if let Some(id) = id {
            validate_icon_id(id)?;
            self.icons.insert(path.to_owned(), id.to_owned());
        } else {
            self.icons.remove(path);
        }
        Ok(())
    }
}

pub(super) fn validate_icon_id(id: &str) -> Result<(), PreferencesError> {
    if id.is_empty() || id.len() > MAX_PLACE_ICON_ID_BYTES || id.chars().any(char::is_control) {
        return Err(PreferencesError::InvalidDocument(
            "invalid place icon identifier".into(),
        ));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    additional_places: Vec<StoredPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    projects_folder: Option<StoredPath>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    omit_project_bpm: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    place_icons: Vec<StoredPlaceIcon>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    project_stages: Vec<(StoredPath, ProjectStage)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    builtin_sources: Vec<StoredBuiltinPreference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hidden_places: Vec<StoredPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vst3_scan_sources: Option<StoredVst3ScanSources>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sidebar_sections: Vec<StoredSidebarSectionPreference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sidebar_order: Vec<BrowserSidebarSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    collections: Option<Vec<StoredCollectionPreference>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sidebar_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tags_visible: Option<bool>,
}

impl VersionedDocument for Document {
    fn version(&self) -> u32 {
        self.version
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredBuiltinPreference {
    source: BrowserBuiltin,
    hidden: bool,
    icon: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPlaceIcon {
    path: StoredPath,
    id: String,
}

/// Load saved folders. A missing file is the default; malformed or oversized
/// files return an error and are left untouched.
pub fn load(path: &Path) -> Result<BrowserPlaces, PreferencesError> {
    load_versioned::<Document, _>(path, BrowserPlaces::default, |document| {
        let paths = document
            .additional_places
            .into_iter()
            .map(StoredPath::into_path)
            .collect::<Result<Vec<_>, _>>()?;
        let mut places = BrowserPlaces::new(paths)?;
        places.omit_project_bpm = document.omit_project_bpm;
        places.set_projects_folder(
            document
                .projects_folder
                .map(StoredPath::into_path)
                .transpose()?,
        )?;
        if let Some(scan) = document.vst3_scan_sources {
            places.set_vst3_scan_sources(decode_vst3_scan_sources(scan)?)?;
        }
        for (path, stage) in document.project_stages {
            let path = path.into_path()?;
            if places.project_stage(&path).is_some() {
                return Err(PreferencesError::InvalidDocument(
                    "duplicate project stage".into(),
                ));
            }
            places.set_project_stage(&path, Some(stage))?;
        }
        if document.place_icons.len() > places.additional.len() {
            return Err(PreferencesError::InvalidDocument(
                "too many place icons".into(),
            ));
        }
        let mut seen = HashSet::new();
        for icon in document.place_icons {
            let path = icon.path.into_path()?;
            if !seen.insert(path.clone()) {
                return Err(PreferencesError::InvalidDocument(
                    "duplicate place icon".into(),
                ));
            }
            places.set_icon(&path, Some(&icon.id))?;
        }
        if document.builtin_sources.len() > 3
            || document.hidden_places.len() > places.additional.len()
        {
            return Err(PreferencesError::InvalidDocument(
                "too many source preferences".into(),
            ));
        }
        for value in document.builtin_sources {
            let source = value.source;
            if let Some(id) = &value.icon {
                validate_icon_id(id)?;
            }
            if places
                .builtins
                .insert(
                    source,
                    BuiltinPreference {
                        hidden: value.hidden,
                        icon: value.icon,
                    },
                )
                .is_some()
            {
                return Err(PreferencesError::InvalidDocument(
                    "duplicate builtin identity".into(),
                ));
            }
        }
        for stored in document.hidden_places {
            let path = stored.into_path()?;
            if places.place_hidden(&path) {
                return Err(PreferencesError::InvalidDocument(
                    "duplicate hidden place".into(),
                ));
            }
            places.set_place_hidden(&path, true)?;
        }
        places.sidebar_sections = decode_sidebar_sections(document.sidebar_sections)?;
        let visible_sections = BrowserSidebarSection::ALL
            .into_iter()
            .filter(|section| !places.sidebar_section_hidden(*section))
            .count();
        if visible_sections == 0 {
            return Err(PreferencesError::InvalidDocument(
                "at least one browser section must stay visible".into(),
            ));
        }
        places.set_sidebar_order(document.sidebar_order)?;
        places.set_collections(decode_collections(document.collections)?)?;
        places.set_sidebar_width(document.sidebar_width)?;
        places.set_tags_visible(document.tags_visible);
        Ok(places)
    })
}

/// Atomically publish the latest complete preferences document.
pub fn save(path: &Path, places: &BrowserPlaces) -> Result<(), PreferencesError> {
    let mut total_path_bytes = 0_usize;
    for path in &places.additional {
        validate_saved_path(path)?;
        total_path_bytes = total_path_bytes.checked_add(native_path_len(path)).ok_or(
            PreferencesError::DocumentTooLarge {
                maximum: MAX_DOCUMENT_BYTES,
            },
        )?;
        if total_path_bytes > MAX_TOTAL_PATH_BYTES {
            return Err(PreferencesError::DocumentTooLarge {
                maximum: MAX_DOCUMENT_BYTES,
            });
        }
    }
    validate_sidebar_order(&places.sidebar_order)?;
    if let Some(width) = places.sidebar_width
        && !(MIN_SIDEBAR_WIDTH..=MAX_SIDEBAR_WIDTH).contains(&width)
    {
        return Err(PreferencesError::InvalidDocument(
            "invalid browser sidebar width".into(),
        ));
    }
    let visible_sections = BrowserSidebarSection::ALL
        .into_iter()
        .filter(|section| !places.sidebar_section_hidden(*section))
        .count();
    if visible_sections == 0 {
        return Err(PreferencesError::InvalidDocument(
            "at least one browser section must stay visible".into(),
        ));
    }
    let collections = encode_collections(places.collections.clone())?;
    let sidebar_sections = encode_sidebar_sections(&places.sidebar_sections)?;
    let vst3_scan_sources = encode_vst3_scan_sources(&places.vst3_scan_sources)?;
    let document = Document {
        version: DOCUMENT_VERSION,
        omit_project_bpm: places.omit_project_bpm,
        projects_folder: places
            .projects_folder()
            .map(StoredPath::from_path)
            .transpose()?,
        vst3_scan_sources,
        builtin_sources: places
            .builtins
            .iter()
            .map(|(source, value)| StoredBuiltinPreference {
                source: *source,
                hidden: value.hidden,
                icon: value.icon.clone(),
            })
            .collect(),
        hidden_places: places
            .additional
            .iter()
            .filter(|path| places.place_hidden(path))
            .map(|path| StoredPath::from_path(path))
            .collect::<Result<Vec<_>, _>>()?,
        project_stages: places
            .project_stages
            .iter()
            .map(|(path, stage)| Ok((StoredPath::from_path(path)?, *stage)))
            .collect::<Result<Vec<_>, PreferencesError>>()?,
        place_icons: places
            .icons
            .iter()
            .map(|(path, id)| {
                Ok(StoredPlaceIcon {
                    path: StoredPath::from_path(path)?,
                    id: id.clone(),
                })
            })
            .collect::<Result<Vec<_>, PreferencesError>>()?,
        additional_places: places
            .additional
            .iter()
            .map(|path| StoredPath::from_path(path))
            .collect::<Result<Vec<_>, _>>()?,
        sidebar_sections,
        sidebar_order: places.sidebar_order.clone(),
        collections,
        sidebar_width: places.sidebar_width,
        tags_visible: places.tags_visible,
    };
    save_versioned(path, |existing| load(existing).map(|_| ()), &document)
}
