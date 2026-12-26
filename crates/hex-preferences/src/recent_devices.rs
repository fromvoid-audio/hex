//! Independent bounded global recently-used device history preferences.
use crate::storage::{
    DOCUMENT_VERSION, MAX_DOCUMENT_BYTES, MAX_TOTAL_PATH_BYTES, PreferencesError, StoredPath,
    VersionedDocument, app_support_dir_from, load_versioned, native_path_len, save_versioned,
    validate_saved_path,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub const MAX_RECENT_DEVICES: usize = 10;
const MAX_DEVICE_TYPE_ID_BYTES: usize = 128;

/// Stable app-support location for the global recently-used device history.
pub fn recent_devices_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("recent-devices.json")
}

/// Stable global identity for one native device or VST3 plugin.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RecentDevice {
    Native { type_id: String },
    Vst3 { module: PathBuf, cid: [u8; 16] },
}

impl RecentDevice {
    fn validate(&self) -> Result<(), PreferencesError> {
        match self {
            Self::Native { type_id } => validate_type_id(type_id),
            Self::Vst3 { module, .. } => validate_saved_path(module),
        }
    }

    fn path_bytes(&self) -> usize {
        match self {
            Self::Native { .. } => 0,
            Self::Vst3 { module, .. } => native_path_len(module),
        }
    }
}

fn validate_type_id(type_id: &str) -> Result<(), PreferencesError> {
    if type_id.is_empty()
        || type_id.len() > MAX_DEVICE_TYPE_ID_BYTES
        || type_id.trim() != type_id
        || type_id.chars().any(char::is_control)
    {
        return Err(PreferencesError::InvalidDocument(
            "invalid recent device type id".into(),
        ));
    }
    Ok(())
}

fn format_cid(cid: [u8; 16]) -> String {
    let mut out = String::with_capacity(32);
    for byte in cid {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn parse_cid(raw: &str) -> Result<[u8; 16], PreferencesError> {
    if raw.len() != 32 || !raw.is_ascii() {
        return Err(PreferencesError::InvalidDocument(
            "invalid vst3 class id".into(),
        ));
    }
    let bytes = raw.as_bytes();
    let mut cid = [0u8; 16];
    for (index, slot) in cid.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[index * 2])?;
        let lo = hex_nibble(bytes[index * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(cid)
}

fn hex_nibble(byte: u8) -> Result<u8, PreferencesError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(PreferencesError::InvalidDocument(
            "invalid vst3 class id".into(),
        )),
    }
}

/// Global recently used devices, most recent first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecentDevices {
    devices: Vec<RecentDevice>,
}

impl RecentDevices {
    /// Build an ordered list, deduplicating exact identities and rejecting
    /// malformed or excessive saved data rather than silently truncating it.
    pub fn new(devices: impl IntoIterator<Item = RecentDevice>) -> Result<Self, PreferencesError> {
        let mut recent = Vec::new();
        let mut seen = HashSet::new();
        let mut total_path_bytes = 0_usize;
        for device in devices {
            device.validate()?;
            if seen.insert(device.clone()) {
                total_path_bytes = total_path_bytes.checked_add(device.path_bytes()).ok_or(
                    PreferencesError::DocumentTooLarge {
                        maximum: MAX_DOCUMENT_BYTES,
                    },
                )?;
                if total_path_bytes > MAX_TOTAL_PATH_BYTES {
                    return Err(PreferencesError::DocumentTooLarge {
                        maximum: MAX_DOCUMENT_BYTES,
                    });
                }
                if recent.len() == MAX_RECENT_DEVICES {
                    return Err(PreferencesError::TooManyRecentDevices {
                        maximum: MAX_RECENT_DEVICES,
                    });
                }
                recent.push(device);
            }
        }
        Ok(Self { devices: recent })
    }

    pub fn devices(&self) -> &[RecentDevice] {
        &self.devices
    }

    /// Promote a successfully inserted device to the front and evict the oldest
    /// item when the bounded history is full.
    pub fn record_used(&mut self, device: RecentDevice) -> Result<bool, PreferencesError> {
        device.validate()?;
        if self.devices.first() == Some(&device) {
            return Ok(false);
        }
        self.devices.retain(|item| item != &device);
        self.devices.insert(0, device);
        self.devices.truncate(MAX_RECENT_DEVICES);
        while self.total_path_bytes() > MAX_TOTAL_PATH_BYTES {
            self.devices.pop();
        }
        Ok(true)
    }

    fn total_path_bytes(&self) -> usize {
        self.devices
            .iter()
            .fold(0_usize, |acc, item| acc.saturating_add(item.path_bytes()))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum StoredRecentDevice {
    Native { type_id: String },
    Vst3 { module: StoredPath, cid: String },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecentDevicesDocument {
    version: u32,
    devices: Vec<StoredRecentDevice>,
}

impl VersionedDocument for RecentDevicesDocument {
    fn version(&self) -> u32 {
        self.version
    }
}

/// Load global recent devices. Missing settings are empty; malformed files are
/// returned as errors without modification.
pub fn load_recent_devices(path: &Path) -> Result<RecentDevices, PreferencesError> {
    load_versioned::<RecentDevicesDocument, _>(path, RecentDevices::default, |document| {
        let devices = document
            .devices
            .into_iter()
            .map(|entry| match entry {
                StoredRecentDevice::Native { type_id } => Ok(RecentDevice::Native { type_id }),
                StoredRecentDevice::Vst3 { module, cid } => Ok(RecentDevice::Vst3 {
                    module: module.into_path()?,
                    cid: parse_cid(&cid)?,
                }),
            })
            .collect::<Result<Vec<_>, PreferencesError>>()?;
        RecentDevices::new(devices)
    })
}

/// Atomically save the recent-devices document without replacing malformed or
/// future-version settings.
pub fn save_recent_devices(path: &Path, recent: &RecentDevices) -> Result<(), PreferencesError> {
    let devices = recent
        .devices
        .iter()
        .map(|device| {
            device.validate()?;
            match device {
                RecentDevice::Native { type_id } => Ok(StoredRecentDevice::Native {
                    type_id: type_id.clone(),
                }),
                RecentDevice::Vst3 { module, cid } => Ok(StoredRecentDevice::Vst3 {
                    module: StoredPath::from_path(module)?,
                    cid: format_cid(*cid),
                }),
            }
        })
        .collect::<Result<Vec<_>, PreferencesError>>()?;
    let document = RecentDevicesDocument {
        version: DOCUMENT_VERSION,
        devices,
    };
    save_versioned(
        path,
        |existing| load_recent_devices(existing).map(|_| ()),
        &document,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TestDirectory;
    use std::fs;

    #[test]
    fn recent_devices_promote_deduplicate_evict_and_validate() {
        let mut recent = RecentDevices::default();
        for index in 0..=MAX_RECENT_DEVICES {
            assert!(
                recent
                    .record_used(RecentDevice::Native {
                        type_id: format!("hex.device.{index}"),
                    })
                    .expect("record used device")
            );
        }
        assert_eq!(recent.devices().len(), MAX_RECENT_DEVICES);
        assert_eq!(
            recent.devices()[0],
            RecentDevice::Native {
                type_id: "hex.device.10".into(),
            }
        );
        assert_eq!(
            recent.devices()[MAX_RECENT_DEVICES - 1],
            RecentDevice::Native {
                type_id: "hex.device.1".into(),
            }
        );
        assert!(
            recent
                .record_used(RecentDevice::Native {
                    type_id: "hex.device.5".into(),
                })
                .expect("promote existing device")
        );
        assert_eq!(
            recent.devices()[0],
            RecentDevice::Native {
                type_id: "hex.device.5".into(),
            }
        );
        assert_eq!(recent.devices().len(), MAX_RECENT_DEVICES);
        assert!(
            !recent
                .record_used(RecentDevice::Native {
                    type_id: "hex.device.5".into(),
                })
                .expect("already most recent is a no-op")
        );

        assert!(matches!(
            RecentDevices::new([RecentDevice::Native {
                type_id: String::new(),
            }]),
            Err(PreferencesError::InvalidDocument(_))
        ));
        assert!(matches!(
            RecentDevices::new([RecentDevice::Native {
                type_id: "hex.eq\n".into(),
            }]),
            Err(PreferencesError::InvalidDocument(_))
        ));
        assert!(matches!(
            RecentDevices::new([RecentDevice::Vst3 {
                module: PathBuf::from("/bad\0plugin.vst3"),
                cid: [0; 16],
            }]),
            Err(PreferencesError::InvalidDocument(_))
        ));
        assert!(matches!(
            RecentDevices::new((0..=MAX_RECENT_DEVICES).map(|i| RecentDevice::Native {
                type_id: format!("hex.d.{i}"),
            })),
            Err(PreferencesError::TooManyRecentDevices {
                maximum: MAX_RECENT_DEVICES,
            })
        ));
    }

    #[test]
    fn recent_devices_round_trip_and_preserve_malformed_or_future_files() {
        let dir = TestDirectory::new("recent-devices");
        let path = dir.0.join("recent-devices.json");
        assert_eq!(
            load_recent_devices(&path).unwrap(),
            RecentDevices::default()
        );

        let expected = RecentDevices::new([
            RecentDevice::Vst3 {
                module: PathBuf::from("/Library/Audio/Plug-Ins/VST3/FixtureEffect.vst3"),
                cid: [
                    0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76,
                    0x54, 0x32, 0x10,
                ],
            },
            RecentDevice::Native {
                type_id: "hex.eq".into(),
            },
        ])
        .unwrap();
        save_recent_devices(&path, &expected).unwrap();
        assert_eq!(load_recent_devices(&path).unwrap(), expected);

        let future = r#"{"version":99,"devices":[]}"#;
        fs::write(&path, future).unwrap();
        assert!(load_recent_devices(&path).is_err());
        assert!(save_recent_devices(&path, &expected).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), future);
    }

    #[test]
    fn recent_devices_promotion_evicts_oldest_to_bound_combined_vst3_path_bytes() {
        let long_a = PathBuf::from(format!("/{}", "a".repeat(4_090)));
        let long_b = PathBuf::from(format!("/{}", "b".repeat(4_090)));
        let mut recent = RecentDevices::new([
            RecentDevice::Vst3 {
                module: long_a.clone(),
                cid: [1; 16],
            },
            RecentDevice::Vst3 {
                module: PathBuf::from("/short.vst3"),
                cid: [2; 16],
            },
        ])
        .unwrap();
        recent
            .record_used(RecentDevice::Vst3 {
                module: long_b.clone(),
                cid: [3; 16],
            })
            .unwrap();
        assert_eq!(
            recent.devices(),
            [
                RecentDevice::Vst3 {
                    module: long_b,
                    cid: [3; 16],
                },
                RecentDevice::Vst3 {
                    module: long_a,
                    cid: [1; 16],
                },
            ]
        );
    }
}
