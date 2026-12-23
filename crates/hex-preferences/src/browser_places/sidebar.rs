//! Sidebar section visibility/icons, section ordering, width, and tag-bar visibility.

use super::{BrowserBuiltin, BrowserPlaces, validate_icon_id};
use crate::storage::PreferencesError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub const MIN_SIDEBAR_WIDTH: u32 = 23;
pub const MAX_SIDEBAR_WIDTH: u32 = 640;

/// Configurable library sections in the browser sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSidebarSection {
    Samples,
    Devices,
    Projects,
    All,
    Plugins,
}

impl BrowserSidebarSection {
    pub const ALL: [Self; 5] = [
        Self::Samples,
        Self::Devices,
        Self::Projects,
        Self::All,
        Self::Plugins,
    ];
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SidebarSectionPreference {
    pub(super) hidden: bool,
    pub(super) icon: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredSidebarSectionPreference {
    section: BrowserSidebarSection,
    hidden: bool,
    icon: Option<String>,
}

impl BrowserPlaces {
    pub fn sidebar_section_hidden(&self, section: BrowserSidebarSection) -> bool {
        if let Some(pref) = self.sidebar_sections.get(&section) {
            pref.hidden
        } else if section == BrowserSidebarSection::Samples {
            self.builtin_hidden(BrowserBuiltin::Samples)
        } else {
            false
        }
    }

    pub fn set_sidebar_section_hidden(
        &mut self,
        section: BrowserSidebarSection,
        hidden: bool,
    ) -> Result<(), PreferencesError> {
        if hidden {
            let visible_others = BrowserSidebarSection::ALL
                .into_iter()
                .filter(|other| *other != section && !self.sidebar_section_hidden(*other))
                .count();
            if visible_others == 0 {
                return Err(PreferencesError::InvalidDocument(
                    "at least one browser section must stay visible".into(),
                ));
            }
        }
        self.sidebar_sections.entry(section).or_default().hidden = hidden;
        if section == BrowserSidebarSection::Samples {
            self.set_builtin_hidden(BrowserBuiltin::Samples, hidden);
        }
        Ok(())
    }

    pub fn sidebar_section_icon(&self, section: BrowserSidebarSection) -> Option<&str> {
        self.sidebar_sections
            .get(&section)
            .and_then(|pref| pref.icon.as_deref())
    }

    pub fn set_sidebar_section_icon(
        &mut self,
        section: BrowserSidebarSection,
        icon: Option<&str>,
    ) -> Result<(), PreferencesError> {
        if let Some(id) = icon {
            validate_icon_id(id)?;
        }
        // Older files store Samples visibility only on the built-in source.
        let hidden = self.sidebar_section_hidden(section);
        self.sidebar_sections.insert(
            section,
            SidebarSectionPreference {
                hidden,
                icon: icon.map(str::to_owned),
            },
        );
        Ok(())
    }

    pub fn sidebar_order(&self) -> &[BrowserSidebarSection] {
        &self.sidebar_order
    }

    pub fn set_sidebar_order(
        &mut self,
        order: Vec<BrowserSidebarSection>,
    ) -> Result<(), PreferencesError> {
        validate_sidebar_order(&order)?;
        self.sidebar_order = order;
        Ok(())
    }

    pub fn sidebar_width(&self) -> Option<u32> {
        self.sidebar_width
    }

    pub fn set_sidebar_width(&mut self, width: Option<u32>) -> Result<(), PreferencesError> {
        if let Some(value) = width
            && !(MIN_SIDEBAR_WIDTH..=MAX_SIDEBAR_WIDTH).contains(&value)
        {
            return Err(PreferencesError::InvalidDocument(
                "invalid browser sidebar width".into(),
            ));
        }
        self.sidebar_width = width;
        Ok(())
    }

    pub fn tags_visible(&self) -> Option<bool> {
        self.tags_visible
    }

    pub fn set_tags_visible(&mut self, visible: Option<bool>) {
        self.tags_visible = visible;
    }
}

pub(super) fn validate_sidebar_order(
    order: &[BrowserSidebarSection],
) -> Result<(), PreferencesError> {
    if order.is_empty() {
        return Ok(());
    }
    if order.len() != BrowserSidebarSection::ALL.len() {
        return Err(PreferencesError::InvalidDocument(
            "invalid browser sidebar section order".into(),
        ));
    }
    let mut seen = HashSet::new();
    for section in order {
        if !seen.insert(*section) {
            return Err(PreferencesError::InvalidDocument(
                "duplicate browser sidebar section in order".into(),
            ));
        }
    }
    Ok(())
}

pub(super) fn decode_sidebar_sections(
    entries: Vec<StoredSidebarSectionPreference>,
) -> Result<BTreeMap<BrowserSidebarSection, SidebarSectionPreference>, PreferencesError> {
    if entries.len() > BrowserSidebarSection::ALL.len() {
        return Err(PreferencesError::InvalidDocument(
            "too many browser sidebar sections".into(),
        ));
    }
    let mut seen = HashSet::new();
    let mut map = BTreeMap::new();
    for entry in entries {
        if !seen.insert(entry.section) {
            return Err(PreferencesError::InvalidDocument(
                "duplicate browser sidebar section".into(),
            ));
        }
        if let Some(id) = &entry.icon {
            validate_icon_id(id)?;
        }
        map.insert(
            entry.section,
            SidebarSectionPreference {
                hidden: entry.hidden,
                icon: entry.icon,
            },
        );
    }
    Ok(map)
}

pub(super) fn encode_sidebar_sections(
    sections: &BTreeMap<BrowserSidebarSection, SidebarSectionPreference>,
) -> Result<Vec<StoredSidebarSectionPreference>, PreferencesError> {
    sections
        .iter()
        .filter(|(_, pref)| pref.hidden || pref.icon.is_some())
        .map(|(section, pref)| {
            if let Some(id) = &pref.icon {
                validate_icon_id(id)?;
            }
            Ok(StoredSidebarSectionPreference {
                section: *section,
                hidden: pref.hidden,
                icon: pref.icon.clone(),
            })
        })
        .collect()
}
