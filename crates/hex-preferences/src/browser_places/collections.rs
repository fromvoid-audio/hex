//! Browser quick collections validation and versioned JSON codec.

use super::BrowserPlaces;
use crate::storage::{PreferencesError, StoredPath, validate_saved_path};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::PathBuf};

pub const MAX_BROWSER_COLLECTIONS: usize = 32;
pub const MAX_COLLECTION_DEVICES: usize = 512;
pub const MAX_COLLECTION_NAME_BYTES: usize = 64;
const MAX_COLLECTION_DEVICE_KEY_BYTES: usize = 128;
const VALID_COLLECTION_COLORS: [&str; 10] = [
    "gray", "red", "orange", "amber", "olive", "green", "cyan", "blue", "violet", "rose",
];

/// Persisted VST3 plugin membership inside a browser quick collection.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BrowserCollectionPlugin {
    pub module: PathBuf,
    pub cid: [u8; 16],
}

/// Persisted quick-collection identity, color swatch name, visibility flag, and non-sample members.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserCollectionPreference {
    pub name: String,
    pub color: String,
    pub enabled: bool,
    pub devices: Vec<String>,
    pub plugins: Vec<BrowserCollectionPlugin>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredCollectionPlugin {
    module: StoredPath,
    cid: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredCollectionPreference {
    name: String,
    color: String,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    devices: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plugins: Vec<StoredCollectionPlugin>,
}

impl BrowserPlaces {
    pub fn collections(&self) -> Option<&[BrowserCollectionPreference]> {
        self.collections.as_deref()
    }

    pub fn set_collections(
        &mut self,
        collections: Option<Vec<BrowserCollectionPreference>>,
    ) -> Result<(), PreferencesError> {
        if let Some(items) = collections {
            let validated = validate_collections(items)?;
            self.collections = Some(validated);
        } else {
            self.collections = None;
        }
        Ok(())
    }
}

pub(super) fn validate_collections(
    collections: Vec<BrowserCollectionPreference>,
) -> Result<Vec<BrowserCollectionPreference>, PreferencesError> {
    if collections.len() > MAX_BROWSER_COLLECTIONS {
        return Err(PreferencesError::InvalidDocument(
            "too many browser collections".into(),
        ));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(collections.len());
    for item in collections {
        let name = item.name.trim().to_lowercase();
        if name.is_empty()
            || name.len() > MAX_COLLECTION_NAME_BYTES
            || name.chars().any(char::is_control)
        {
            return Err(PreferencesError::InvalidDocument(
                "invalid browser collection name".into(),
            ));
        }
        let color = item.color.trim().to_lowercase();
        if !VALID_COLLECTION_COLORS.contains(&color.as_str()) {
            return Err(PreferencesError::InvalidDocument(
                "invalid browser collection color".into(),
            ));
        }
        if !seen.insert(name.clone()) {
            return Err(PreferencesError::InvalidDocument(
                "duplicate browser collection name".into(),
            ));
        }
        if item.devices.len() > MAX_COLLECTION_DEVICES {
            return Err(PreferencesError::InvalidDocument(
                "too many devices in browser collection".into(),
            ));
        }
        let mut seen_devices = HashSet::new();
        let mut devices = Vec::with_capacity(item.devices.len());
        for raw in item.devices {
            let key = raw.trim().to_owned();
            if key.is_empty()
                || key.len() > MAX_COLLECTION_DEVICE_KEY_BYTES
                || key.chars().any(char::is_control)
            {
                return Err(PreferencesError::InvalidDocument(
                    "invalid browser collection device id".into(),
                ));
            }
            if seen_devices.insert(key.clone()) {
                devices.push(key);
            }
        }
        if item.plugins.len() > MAX_COLLECTION_DEVICES {
            return Err(PreferencesError::InvalidDocument(
                "too many plugins in browser collection".into(),
            ));
        }
        let mut seen_plugins = HashSet::new();
        let mut plugins = Vec::with_capacity(item.plugins.len());
        for plugin in item.plugins {
            validate_saved_path(&plugin.module)?;
            if seen_plugins.insert(plugin.clone()) {
                plugins.push(plugin);
            }
        }
        out.push(BrowserCollectionPreference {
            name,
            color,
            enabled: item.enabled,
            devices,
            plugins,
        });
    }
    Ok(out)
}

pub(super) fn decode_collections(
    collections: Option<Vec<StoredCollectionPreference>>,
) -> Result<Option<Vec<BrowserCollectionPreference>>, PreferencesError> {
    collections
        .map(|items| {
            items
                .into_iter()
                .map(|item| {
                    let plugins = item
                        .plugins
                        .into_iter()
                        .map(|plugin| {
                            Ok(BrowserCollectionPlugin {
                                module: plugin.module.into_path()?,
                                cid: decode_cid_hex(&plugin.cid)?,
                            })
                        })
                        .collect::<Result<Vec<_>, PreferencesError>>()?;
                    Ok(BrowserCollectionPreference {
                        name: item.name,
                        color: item.color,
                        enabled: item.enabled,
                        devices: item.devices,
                        plugins,
                    })
                })
                .collect::<Result<Vec<_>, PreferencesError>>()
        })
        .transpose()
}

pub(super) fn encode_collections(
    collections: Option<Vec<BrowserCollectionPreference>>,
) -> Result<Option<Vec<StoredCollectionPreference>>, PreferencesError> {
    collections
        .map(validate_collections)
        .transpose()?
        .map(|items| {
            items
                .into_iter()
                .map(|item| {
                    let plugins = item
                        .plugins
                        .into_iter()
                        .map(|plugin| {
                            Ok(StoredCollectionPlugin {
                                module: StoredPath::from_path(&plugin.module)?,
                                cid: encode_cid_hex(plugin.cid),
                            })
                        })
                        .collect::<Result<Vec<_>, PreferencesError>>()?;
                    Ok(StoredCollectionPreference {
                        name: item.name,
                        color: item.color,
                        enabled: item.enabled,
                        devices: item.devices,
                        plugins,
                    })
                })
                .collect::<Result<Vec<_>, PreferencesError>>()
        })
        .transpose()
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

fn encode_cid_hex(cid: [u8; 16]) -> String {
    let mut out = String::with_capacity(32);
    for byte in cid {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn decode_cid_hex(raw: &str) -> Result<[u8; 16], PreferencesError> {
    let bytes = raw.as_bytes();
    if bytes.len() != 32 {
        return Err(PreferencesError::InvalidDocument(
            "invalid browser collection plugin cid".into(),
        ));
    }
    let mut cid = [0u8; 16];
    for (slot, pair) in cid.iter_mut().zip(bytes.chunks_exact(2)) {
        let text = std::str::from_utf8(pair).map_err(|_| {
            PreferencesError::InvalidDocument("invalid browser collection plugin cid".into())
        })?;
        *slot = u8::from_str_radix(text, 16).map_err(|_| {
            PreferencesError::InvalidDocument("invalid browser collection plugin cid".into())
        })?;
    }
    Ok(cid)
}
