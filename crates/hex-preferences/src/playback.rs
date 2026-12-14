//! Independent application playback policy, outside project documents and history.
//! Filesystem work belongs to a control/background worker; rejected files remain untouched.
use crate::storage::{
    DOCUMENT_VERSION, PreferencesError, VersionedDocument, app_support_dir_from, load_versioned,
    save_versioned,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Post-pass safety behavior applied to tracks, returns, and Main in
/// `AutomationMode::Write` after playback stops or finishes a loop pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteEndBehavior {
    /// Downgrade `Write` owners to `Latch` after a pass (default classic console safety).
    #[default]
    SwitchToLatch,
    /// Downgrade `Write` owners to `Touch` after a pass.
    SwitchToTouch,
    /// Keep owners in `Write` mode across passes.
    StayInWrite,
}

impl WriteEndBehavior {
    pub const ALL: [Self; 3] = [Self::SwitchToLatch, Self::SwitchToTouch, Self::StayInWrite];

    pub const fn label(self) -> &'static str {
        match self {
            Self::SwitchToLatch => "switch to latch",
            Self::SwitchToTouch => "switch to touch",
            Self::StayInWrite => "stay in write",
        }
    }
}

/// Application playback and recording policy choices, including held-MIDI note chase,
/// Live Mode, automatic automation record with normal record, whether enabling
/// normal record starts playback automatically, Write-mode auto-drop behavior,
/// and whether console automation modes require transport Record to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlaybackPreferences {
    pub note_chase: bool,
    /// When enabled, playback-interrupting edits prompt for confirmation;
    /// when disabled (non-live mode), interrupting edits proceed immediately.
    pub live_mode: bool,
    /// When enabled, turning on normal record also turns on automation record
    /// automatically; when disabled, automation record is only turned on manually.
    pub automation_record_with_record: bool,
    /// When enabled, turning on normal record starts playback automatically if
    /// stopped; when disabled, record mode arms without starting playback.
    pub start_playback_on_record: bool,
    /// Safety behavior applied to `Write`-mode owners after a pass ends (stop or loop wrap).
    pub write_end_behavior: WriteEndBehavior,
    /// When disabled (default), console `Touch`/`Latch`/`Write` modes write during
    /// ordinary playback; when enabled, writing also requires transport Record armed.
    pub automation_follows_transport_record: bool,
}

impl Default for PlaybackPreferences {
    fn default() -> Self {
        Self {
            note_chase: true,
            live_mode: true,
            automation_record_with_record: true,
            start_playback_on_record: true,
            write_end_behavior: WriteEndBehavior::SwitchToLatch,
            automation_follows_transport_record: false,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    preferences: PlaybackPreferences,
}

impl VersionedDocument for Document {
    fn version(&self) -> u32 {
        self.version
    }
}

/// Stable app-support location shared by development and review bundles.
pub fn playback_preferences_path(home: &Path) -> PathBuf {
    app_support_dir_from(home).join("playback.json")
}

/// Missing files and omitted flags enable note chase without writing defaults.
/// Malformed, unknown-field and unsupported-version documents return errors unchanged.
pub fn load_playback_preferences(path: &Path) -> Result<PlaybackPreferences, PreferencesError> {
    load_versioned::<Document, _>(path, PlaybackPreferences::default, |document| {
        Ok(document.preferences)
    })
}

/// Atomically publish an explicit choice using the shared bounded storage machinery.
/// Refuse to overwrite malformed, oversized or unsupported existing documents.
pub fn save_playback_preferences(
    path: &Path,
    preferences: PlaybackPreferences,
) -> Result<(), PreferencesError> {
    save_versioned(
        path,
        |existing| load_playback_preferences(existing).map(|_| ()),
        &Document {
            version: DOCUMENT_VERSION,
            preferences,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{MAX_DOCUMENT_BYTES, TestDirectory};
    use std::fs;

    #[test]
    fn missing_file_and_omitted_fields_default_on_without_writing() {
        let dir = TestDirectory::new("hex-playback-prefs");
        let path = playback_preferences_path(&dir.0);
        assert_eq!(path, app_support_dir_from(&dir.0).join("playback.json"));
        assert!(PlaybackPreferences::default().note_chase);
        assert!(PlaybackPreferences::default().live_mode);
        assert!(PlaybackPreferences::default().automation_record_with_record);
        assert!(PlaybackPreferences::default().start_playback_on_record);
        assert_eq!(
            PlaybackPreferences::default().write_end_behavior,
            WriteEndBehavior::SwitchToLatch
        );
        assert!(!PlaybackPreferences::default().automation_follows_transport_record);
        assert_eq!(
            load_playback_preferences(&path).unwrap(),
            PlaybackPreferences::default()
        );
        assert!(!app_support_dir_from(&dir.0).exists());

        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for (bytes, expected) in [
            (
                br#"{"version":1,"preferences":{}}"#.as_slice(),
                PlaybackPreferences::default(),
            ),
            (
                br#"{"version":1,"preferences":{"note_chase":false}}"#.as_slice(),
                PlaybackPreferences {
                    note_chase: false,
                    ..PlaybackPreferences::default()
                },
            ),
            (
                br#"{"version":1,"preferences":{"live_mode":false}}"#.as_slice(),
                PlaybackPreferences {
                    live_mode: false,
                    ..PlaybackPreferences::default()
                },
            ),
            (
                br#"{"version":1,"preferences":{"automation_record_with_record":false}}"#
                    .as_slice(),
                PlaybackPreferences {
                    automation_record_with_record: false,
                    ..PlaybackPreferences::default()
                },
            ),
            (
                br#"{"version":1,"preferences":{"start_playback_on_record":false}}"#.as_slice(),
                PlaybackPreferences {
                    start_playback_on_record: false,
                    ..PlaybackPreferences::default()
                },
            ),
            (
                br#"{"version":1,"preferences":{"write_end_behavior":"switch_to_touch","automation_follows_transport_record":true}}"#.as_slice(),
                PlaybackPreferences {
                    write_end_behavior: WriteEndBehavior::SwitchToTouch,
                    automation_follows_transport_record: true,
                    ..PlaybackPreferences::default()
                },
            ),
            (
                br#"{"version":1,"preferences":{"write_end_behavior":"stay_in_write"}}"#.as_slice(),
                PlaybackPreferences {
                    write_end_behavior: WriteEndBehavior::StayInWrite,
                    ..PlaybackPreferences::default()
                },
            ),
        ] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(load_playback_preferences(&path).unwrap(), expected);
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn on_and_off_roundtrip_without_changing_other_preferences() {
        let dir = TestDirectory::new("hex-playback-prefs");
        let path = playback_preferences_path(&dir.0);
        let unrelated = app_support_dir_from(&dir.0).join("theme.json");
        fs::create_dir_all(unrelated.parent().unwrap()).unwrap();
        fs::write(&unrelated, b"preserved").unwrap();
        for note_chase in [false, true] {
            for live_mode in [false, true] {
                for automation_record_with_record in [false, true] {
                    for start_playback_on_record in [false, true] {
                        let preferences = PlaybackPreferences {
                            note_chase,
                            live_mode,
                            automation_record_with_record,
                            start_playback_on_record,
                            write_end_behavior: if note_chase {
                                WriteEndBehavior::SwitchToLatch
                            } else if live_mode {
                                WriteEndBehavior::SwitchToTouch
                            } else {
                                WriteEndBehavior::StayInWrite
                            },
                            automation_follows_transport_record: !start_playback_on_record,
                        };
                        save_playback_preferences(&path, preferences).unwrap();
                        assert_eq!(load_playback_preferences(&path).unwrap(), preferences);
                        assert_eq!(fs::read(&unrelated).unwrap(), b"preserved");
                    }
                }
            }
        }
    }

    #[test]
    fn malformed_future_unknown_and_wrong_type_documents_are_preserved() {
        let dir = TestDirectory::new("hex-playback-prefs");
        let path = dir.0.join("playback.json");
        for bytes in [
            b"bad json".as_slice(),
            br#"{"version":99,"preferences":{"note_chase":false}}"#,
            br#"{"version":1,"preferences":{"note_chase":true},"unknown":true}"#,
            br#"{"version":1,"preferences":{"note_chase":true,"unknown":true}}"#,
            br#"{"version":1,"preferences":{"note_chase":"off"}}"#,
            br#"{"version":1,"preferences":{"note_chase":null}}"#,
            br#"{"version":1,"preferences":{"live_mode":"off"}}"#,
            br#"{"version":1,"preferences":{"live_mode":null}}"#,
            br#"{"version":1,"preferences":{"automation_record_with_record":"off"}}"#,
            br#"{"version":1,"preferences":{"automation_record_with_record":null}}"#,
            br#"{"version":1,"preferences":{"start_playback_on_record":"off"}}"#,
            br#"{"version":1,"preferences":{"start_playback_on_record":null}}"#,
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(matches!(
                load_playback_preferences(&path),
                Err(PreferencesError::InvalidDocument(_))
            ));
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(matches!(
                save_playback_preferences(&path, PlaybackPreferences::default()),
                Err(PreferencesError::InvalidDocument(_))
            ));
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn oversized_documents_are_preserved() {
        let dir = TestDirectory::new("hex-playback-prefs");
        let path = dir.0.join("playback.json");
        let bytes = vec![b' '; MAX_DOCUMENT_BYTES as usize + 1];
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            load_playback_preferences(&path),
            Err(PreferencesError::DocumentTooLarge { .. })
        ));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(matches!(
            save_playback_preferences(&path, PlaybackPreferences::default()),
            Err(PreferencesError::DocumentTooLarge { .. })
        ));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[cfg(unix)]
    #[test]
    fn playback_preferences_refuse_symlinks_and_special_files() {
        let dir = TestDirectory::new("hex-playback-file-kind");
        let regular = dir.0.join("stored.json");
        let selection = dir.0.join("playback.json");
        save_playback_preferences(&regular, PlaybackPreferences::default()).unwrap();
        std::os::unix::fs::symlink(&regular, &selection).unwrap();
        assert!(
            matches!(load_playback_preferences(&selection), Err(PreferencesError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput),
            "symlink preferences path must be refused via O_NOFOLLOW"
        );
        assert!(save_playback_preferences(&selection, PlaybackPreferences::default()).is_err());
        assert_eq!(fs::read_link(&selection).unwrap(), regular);
        fs::remove_file(&selection).unwrap();
        std::os::unix::fs::symlink("/dev/null", &selection).unwrap();
        assert!(
            matches!(load_playback_preferences(&selection), Err(PreferencesError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput),
            "special preferences symlink reached the JSON decoder"
        );
        assert!(save_playback_preferences(&selection, PlaybackPreferences::default()).is_err());
        assert_eq!(
            fs::read_link(&selection).unwrap(),
            std::path::Path::new("/dev/null")
        );
        assert!(
            matches!(load_playback_preferences(std::path::Path::new("/dev/null")), Err(PreferencesError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput),
            "direct special file reached the JSON decoder"
        );
    }

    #[test]
    fn filesystem_failures_are_controlled_and_preserve_existing_files() {
        let dir = TestDirectory::new("hex-playback-prefs");
        let parent_file = dir.0.join("not-a-directory");
        fs::write(&parent_file, b"preserved").unwrap();
        let path = parent_file.join("playback.json");
        assert!(matches!(
            load_playback_preferences(&path),
            Err(PreferencesError::Io(_))
        ));
        let nested = parent_file.join("nested").join("playback.json");
        assert!(matches!(
            load_playback_preferences(&nested),
            Err(PreferencesError::Io(_))
        ));
        assert!(matches!(
            save_playback_preferences(&path, PlaybackPreferences::default()),
            Err(PreferencesError::Io(_))
        ));
        assert_eq!(fs::read(&parent_file).unwrap(), b"preserved");
    }
}
