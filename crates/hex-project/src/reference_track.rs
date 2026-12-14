//! Canonical project-stored reference track state: referenced audio asset,
//! display name, level-matching gain trim, active cue/loop slot, and 4
//! storable cue/loop slots.
use crate::{Asset, AssetFingerprint, AssetId, Created, Invalid, OriginalSourceFacts, Project};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Number of storable reference track cue/loop slots.
pub const REFERENCE_SLOT_COUNT: usize = 4;
/// Minimum reference monitor trim gain in millidecibels (-24 dB).
pub const REFERENCE_GAIN_MIN_MILLIDB: i32 = -24_000;
/// Maximum reference monitor trim gain in millidecibels (+12 dB).
pub const REFERENCE_GAIN_MAX_MILLIDB: i32 = 12_000;
/// Maximum UTF-8 byte length for a reference slot label.
pub const MAX_REFERENCE_SLOT_LABEL_BYTES: usize = 64;

/// One storable reference track starting point and optional loop region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceSlot {
    pub start_frame: u64,
    pub end_frame: Option<u64>,
    pub loop_enabled: bool,
    pub label: String,
}

impl ReferenceSlot {
    pub fn validate(&self, playback_frames: u64) -> Result<(), Invalid> {
        if playback_frames == 0 {
            return Err(Invalid("reference track asset has no audio frames"));
        }
        if self.start_frame >= playback_frames {
            return Err(Invalid("reference slot start is outside audio bounds"));
        }
        if let Some(end) = self.end_frame
            && (end <= self.start_frame || end > playback_frames)
        {
            return Err(Invalid(
                "reference slot end must exceed start within audio bounds",
            ));
        }
        validate_slot_label(&self.label)?;
        Ok(())
    }
}

fn validate_slot_label(label: &str) -> Result<(), Invalid> {
    if label.len() > MAX_REFERENCE_SLOT_LABEL_BYTES {
        return Err(Invalid("reference slot label is too long"));
    }
    if label.chars().any(char::is_control) {
        return Err(Invalid("reference slot label contains control characters"));
    }
    Ok(())
}

/// Canonical project-persisted reference track configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceTrack {
    pub asset: AssetId,
    pub name: String,
    pub gain_millidb: i32,
    pub slots: [Option<ReferenceSlot>; REFERENCE_SLOT_COUNT],
    pub active_slot: Option<u8>,
}

impl ReferenceTrack {
    pub fn new(asset: AssetId, name: String) -> Result<Self, Invalid> {
        crate::edit::name_valid(&name)?;
        Ok(Self {
            asset,
            name,
            gain_millidb: 0,
            slots: std::array::from_fn(|_| None),
            active_slot: None,
        })
    }

    pub fn gain_db(&self) -> f32 {
        self.gain_millidb as f32 / 1000.0
    }

    pub fn gain_linear(&self) -> f32 {
        if self.gain_millidb == 0 {
            1.0
        } else {
            10.0_f32.powf(self.gain_db() / 20.0)
        }
    }

    pub fn slot(&self, index: usize) -> Option<&ReferenceSlot> {
        self.slots.get(index).and_then(Option::as_ref)
    }

    pub fn validate(&self, assets: &BTreeMap<AssetId, Asset>) -> Result<(), Invalid> {
        crate::edit::name_valid(&self.name)?;
        let asset = assets
            .get(&self.asset)
            .ok_or(Invalid("reference track asset is missing from project"))?;
        let playback_frames = asset.playback_frames();
        if playback_frames == 0 {
            return Err(Invalid("reference track asset has no audio frames"));
        }
        if !(REFERENCE_GAIN_MIN_MILLIDB..=REFERENCE_GAIN_MAX_MILLIDB).contains(&self.gain_millidb) {
            return Err(Invalid("reference track gain must be within -24..12 db"));
        }
        for slot in self.slots.iter().flatten() {
            slot.validate(playback_frames)?;
        }
        if let Some(active) = self.active_slot {
            let idx = usize::from(active);
            if idx >= REFERENCE_SLOT_COUNT || self.slots[idx].is_none() {
                return Err(Invalid(
                    "reference track active slot is empty or out of range",
                ));
            }
        }
        Ok(())
    }
}

/// Snapshot metadata for [`ReferenceTrack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceTrackSnapshot {
    pub asset: u64,
    pub name: String,
    pub gain_millidb: i32,
    pub slots: [Option<ReferenceSlot>; REFERENCE_SLOT_COUNT],
    pub active_slot: Option<u8>,
}

impl From<&ReferenceTrack> for ReferenceTrackSnapshot {
    fn from(track: &ReferenceTrack) -> Self {
        Self {
            asset: track.asset.value(),
            name: track.name.clone(),
            gain_millidb: track.gain_millidb,
            slots: track.slots.clone(),
            active_slot: track.active_slot,
        }
    }
}

impl ReferenceTrackSnapshot {
    pub(crate) fn into_track(
        self,
        assets: &BTreeMap<AssetId, Asset>,
    ) -> Result<ReferenceTrack, Invalid> {
        let track = ReferenceTrack {
            asset: AssetId(self.asset),
            name: self.name,
            gain_millidb: self.gain_millidb,
            slots: self.slots,
            active_slot: self.active_slot,
        };
        track.validate(assets)?;
        Ok(track)
    }
}

/// Payload for registering a newly imported audio file as the project's
/// reference track in one undoable command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceTrackAssetImport {
    pub path: PathBuf,
    pub name: String,
    pub source_sample_rate: u32,
    pub source_frames: u64,
    pub playback_frames: u64,
    pub conversion_version: u32,
    pub source_fingerprint: Option<AssetFingerprint>,
    pub original_source: Option<OriginalSourceFacts>,
}

impl Project {
    /// Current project-stored reference track, if loaded.
    pub fn reference_track(&self) -> Option<&ReferenceTrack> {
        self.reference_track.as_deref()
    }

    pub(crate) fn validate_reference_track(&self) -> Result<(), Invalid> {
        if let Some(reference) = self.reference_track.as_deref() {
            reference.validate(&self.assets)?;
        }
        Ok(())
    }

    pub(crate) fn set_reference_track_with_asset(
        &mut self,
        import: ReferenceTrackAssetImport,
    ) -> Result<Created, Invalid> {
        crate::edit::name_valid(&import.name)?;
        if import.path.as_os_str().is_empty()
            || import.source_sample_rate == 0
            || import.source_frames == 0
            || import.playback_frames == 0
        {
            return Err(Invalid(
                "reference track media needs a valid path and frames",
            ));
        }
        crate::validate_conversion_metadata(
            import.source_frames,
            import.source_sample_rate,
            import.playback_frames,
            self.sample_rate,
            import.conversion_version,
        )?;
        if self.assets.len() >= crate::MAX_ASSETS {
            return Err(Invalid("asset limit reached"));
        }
        let asset_id = AssetId(self.allocate_id()?);
        self.assets.insert(
            asset_id,
            Asset {
                source_fingerprint: import.source_fingerprint,
                original_source: import.original_source,
                id: asset_id,
                path: import.path,
                source_sample_rate: import.source_sample_rate,
                source_frames: import.source_frames,
                playback_frames: import.playback_frames,
                conversion_version: import.conversion_version,
            },
        );
        let track = ReferenceTrack::new(asset_id, import.name)?;
        self.reference_track = Some(Box::new(track));
        Ok(Created::Asset(asset_id))
    }

    pub(crate) fn set_reference_track(
        &mut self,
        asset: AssetId,
        name: String,
    ) -> Result<Created, Invalid> {
        let track = ReferenceTrack::new(asset, name)?;
        track.validate(&self.assets)?;
        self.reference_track = Some(Box::new(track));
        Ok(Created::None)
    }

    pub(crate) fn clear_reference_track(&mut self) -> Result<Created, Invalid> {
        self.reference_track = None;
        Ok(Created::None)
    }

    pub(crate) fn set_reference_gain(&mut self, gain_millidb: i32) -> Result<Created, Invalid> {
        if !(REFERENCE_GAIN_MIN_MILLIDB..=REFERENCE_GAIN_MAX_MILLIDB).contains(&gain_millidb) {
            return Err(Invalid("reference track gain must be within -24..12 db"));
        }
        let reference = self
            .reference_track
            .as_deref_mut()
            .ok_or(Invalid("no reference track is loaded"))?;
        reference.gain_millidb = gain_millidb;
        Ok(Created::None)
    }

    pub(crate) fn set_reference_slot(
        &mut self,
        index: u8,
        slot: Option<ReferenceSlot>,
    ) -> Result<Created, Invalid> {
        let idx = usize::from(index);
        if idx >= REFERENCE_SLOT_COUNT {
            return Err(Invalid("reference slot index must be 0..4"));
        }
        let asset_id = self
            .reference_track
            .as_deref()
            .ok_or(Invalid("no reference track is loaded"))?
            .asset;
        let playback_frames = self
            .asset(asset_id)
            .ok_or(Invalid("reference track asset is missing from project"))?
            .playback_frames();
        if let Some(ref candidate) = slot {
            candidate.validate(playback_frames)?;
        }
        let reference = self
            .reference_track
            .as_deref_mut()
            .ok_or(Invalid("no reference track is loaded"))?;
        reference.slots[idx] = slot;
        if reference.slots[idx].is_none() && reference.active_slot == Some(index) {
            reference.active_slot = None;
        }
        Ok(Created::None)
    }

    pub(crate) fn set_reference_active_slot(
        &mut self,
        slot: Option<u8>,
    ) -> Result<Created, Invalid> {
        let reference = self
            .reference_track
            .as_deref_mut()
            .ok_or(Invalid("no reference track is loaded"))?;
        if let Some(index) = slot {
            let idx = usize::from(index);
            if idx >= REFERENCE_SLOT_COUNT || reference.slots[idx].is_none() {
                return Err(Invalid(
                    "reference track active slot is empty or out of range",
                ));
            }
        }
        reference.active_slot = slot;
        Ok(Created::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Editor, TrackCommand};

    fn sample_import(name: &str, frames: u64) -> ReferenceTrackAssetImport {
        ReferenceTrackAssetImport {
            path: PathBuf::from("/tmp/ref-master.wav"),
            name: name.into(),
            source_sample_rate: 48_000,
            source_frames: frames,
            playback_frames: frames,
            conversion_version: crate::IDENTITY_CONVERSION,
            source_fingerprint: None,
            original_source: None,
        }
    }

    #[test]
    fn reference_track_slots_gain_active_and_undo_redo_round_trip() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        assert!(editor.project().reference_track().is_none());

        let Created::Asset(asset_id) = editor
            .execute(Command::from(TrackCommand::SetReferenceTrackWithAsset(
                Box::new(sample_import("reference master", 480_000)),
            )))
            .unwrap()
        else {
            panic!("expected asset receipt");
        };

        let reference = editor.project().reference_track().unwrap();
        assert_eq!(reference.asset, asset_id);
        assert_eq!(reference.name, "reference master");
        assert_eq!(reference.gain_millidb, 0);
        assert_eq!(reference.active_slot, None);

        // Store 4 cue/loop slots with independent loop options.
        for idx in 0..4_u8 {
            let start = u64::from(idx) * 48_000;
            let slot = ReferenceSlot {
                start_frame: start,
                end_frame: Some(start + 24_000),
                loop_enabled: idx % 2 == 0,
                label: format!("section {}", idx + 1),
            };
            editor
                .execute(Command::from(TrackCommand::CaptureReferenceSlot {
                    index: idx,
                    slot,
                }))
                .unwrap();
        }
        assert_eq!(
            editor.project().reference_track().unwrap().active_slot,
            Some(3)
        );
        assert!(editor.undo());
        let reference = editor.project().reference_track().unwrap();
        assert_eq!(reference.active_slot, Some(2));
        assert!(reference.slot(3).is_none());
        assert!(editor.redo());
        editor
            .execute(Command::from(TrackCommand::SetReferenceActiveSlot {
                slot: Some(2),
            }))
            .unwrap();
        editor
            .execute(Command::from(TrackCommand::SetReferenceGain {
                gain_millidb: -6_000,
            }))
            .unwrap();

        let reference = editor.project().reference_track().unwrap();
        assert_eq!(reference.gain_millidb, -6_000);
        assert!((reference.gain_db() - (-6.0)).abs() < 1e-6);
        assert_eq!(reference.active_slot, Some(2));
        assert_eq!(reference.slot(2).unwrap().start_frame, 96_000);
        assert!(reference.slot(2).unwrap().loop_enabled);

        // Snapshot round-trip preserves full reference track state.
        let snapshot = editor.project().snapshot();
        let restored = Project::from_snapshot(snapshot).unwrap();
        assert_eq!(
            restored.reference_track(),
            editor.project().reference_track()
        );

        // Clearing active slot clears active_slot pointer cleanly.
        editor
            .execute(Command::from(TrackCommand::SetReferenceSlot {
                index: 2,
                slot: None,
            }))
            .unwrap();
        assert_eq!(
            editor.project().reference_track().unwrap().active_slot,
            None
        );
        assert!(
            editor
                .project()
                .reference_track()
                .unwrap()
                .slot(2)
                .is_none()
        );

        // Undo restores active_slot + slot 2; redo re-clears; clear + undo restores track.
        assert!(editor.undo());
        assert_eq!(
            editor.project().reference_track().unwrap().active_slot,
            Some(2)
        );
        assert!(
            editor
                .project()
                .reference_track()
                .unwrap()
                .slot(2)
                .is_some()
        );

        editor
            .execute(Command::from(TrackCommand::ClearReferenceTrack))
            .unwrap();
        assert!(editor.project().reference_track().is_none());
        assert!(editor.undo());
        assert_eq!(editor.project().reference_track().unwrap().asset, asset_id);
    }

    #[test]
    fn reference_track_rejects_out_of_bounds_slots_gain_and_missing_assets() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();

        // Operations without a loaded reference track fail cleanly.
        assert!(
            editor
                .execute(Command::from(TrackCommand::SetReferenceGain {
                    gain_millidb: 0
                }))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(TrackCommand::SetReferenceTrack {
                    asset: AssetId(999),
                    name: "missing".into(),
                }))
                .is_err()
        );

        editor
            .execute(Command::from(TrackCommand::SetReferenceTrackWithAsset(
                Box::new(sample_import("ref", 10_000)),
            )))
            .unwrap();

        // Out-of-range gain rejected.
        assert!(
            editor
                .execute(Command::from(TrackCommand::SetReferenceGain {
                    gain_millidb: REFERENCE_GAIN_MIN_MILLIDB - 1
                }))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(TrackCommand::SetReferenceGain {
                    gain_millidb: REFERENCE_GAIN_MAX_MILLIDB + 1
                }))
                .is_err()
        );
        // Out-of-range slot index rejected.
        assert!(
            editor
                .execute(Command::from(TrackCommand::SetReferenceSlot {
                    index: 4,
                    slot: None
                }))
                .is_err()
        );
        // Slot start >= playback_frames or end <= start or end > playback_frames rejected.
        for bad in [
            ReferenceSlot {
                start_frame: 10_000,
                end_frame: None,
                loop_enabled: false,
                label: String::new(),
            },
            ReferenceSlot {
                start_frame: 5_000,
                end_frame: Some(5_000),
                loop_enabled: true,
                label: String::new(),
            },
            ReferenceSlot {
                start_frame: 5_000,
                end_frame: Some(10_001),
                loop_enabled: true,
                label: String::new(),
            },
        ] {
            assert!(
                editor
                    .execute(Command::from(TrackCommand::SetReferenceSlot {
                        index: 0,
                        slot: Some(bad)
                    }))
                    .is_err()
            );
        }
        // Activating an empty slot is rejected.
        assert!(
            editor
                .execute(Command::from(TrackCommand::SetReferenceActiveSlot {
                    slot: Some(0)
                }))
                .is_err()
        );
    }
}
