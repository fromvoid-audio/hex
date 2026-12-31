//! Migration adapter for pre-v2 legacy `Snapshot` layouts.

use super::*;
use crate::{Invalid, Project};
use std::collections::BTreeSet;

impl Project {
    /// Validate untrusted snapshot metadata before constructing a live model.
    /// Explicit in-memory adapter for historical inline-instrument snapshots.
    /// Frozen codec layers may edit their resolved instrument projection before
    /// the next layer validates it. Only this adapter treats that legacy field as
    /// authoritative. Current-format callers use strict `from_snapshot` instead.
    /// Original DeviceIds and source membership/order survive; fresh SourceIds
    /// are reserved after the old identity cursor, without writing any file.
    /// Generic device envelopes did not exist in these historical formats;
    /// snapshots containing them must use strict `from_snapshot` so an inline
    /// projection cannot replace their canonical source owner.
    pub fn from_legacy_snapshot(mut snapshot: Snapshot) -> Result<Self, Invalid> {
        if snapshot
            .tracks
            .iter()
            .flat_map(|track| track.devices.iter().chain(track.instrument.iter()))
            .chain(
                snapshot
                    .return_tracks
                    .iter()
                    .flat_map(|track| track.devices.iter()),
            )
            .chain(snapshot.main_devices.iter())
            .chain(
                snapshot
                    .native_sources
                    .iter()
                    .flat_map(|source| source.devices.iter()),
            )
            .any(|device| !device.automation.is_empty() || !device.modulation.is_empty())
        {
            return Err(Invalid(
                "legacy snapshots cannot carry device automation or modulation; use strict current snapshots",
            ));
        }
        let mut max_id = 0;
        let mut note_id = |id: u64| {
            max_id = max_id.max(id);
        };
        for locator in &snapshot.arrangement_locators {
            note_id(locator.id);
        }
        for mark_type in &snapshot.mark_types {
            note_id(mark_type.id);
        }
        for section in &snapshot.arrangement_sections {
            note_id(section.id);
        }
        for asset in &snapshot.assets {
            note_id(asset.id);
        }
        for source in &snapshot.native_sources {
            note_id(source.id);
            for d in &source.devices {
                note_id(d.id);
            }
        }
        for d in &snapshot.main_devices {
            note_id(d.id);
        }
        for t in &snapshot.return_tracks {
            note_id(t.id);
            for d in &t.devices {
                note_id(d.id);
            }
        }
        for t in &snapshot.tracks {
            note_id(t.id);
            for d in t.devices.iter().chain(t.instrument.iter()) {
                note_id(d.id);
            }
            let (audio, midi): (&[_], &[_]) = match &t.content {
                TrackContentSnapshot::Audio(a) => (a, &[]),
                TrackContentSnapshot::Instrument(m) => (&[], m),
                TrackContentSnapshot::Hybrid {
                    audio_clips,
                    midi_clips,
                } => (audio_clips, midi_clips),
            };
            for c in audio {
                note_id(c.id);
            }
            for c in midi {
                note_id(c.id);
                for n in &c.notes {
                    note_id(n.id);
                }
            }
        }
        for scene in &snapshot.session.scenes {
            note_id(scene.id);
        }
        for cell in &snapshot.session.cells {
            match &cell.content {
                SessionCellContentSnapshot::Audio(c) => note_id(c.id),
                SessionCellContentSnapshot::AudioPlacement(c)
                | SessionCellContentSnapshot::CyclingAudioPlacement(c) => note_id(c.id),
                SessionCellContentSnapshot::Midi(c) => {
                    note_id(c.id);
                    for n in &c.source.notes {
                        note_id(n.id);
                    }
                }
                SessionCellContentSnapshot::Stop => {}
            }
        }
        for feed in &snapshot.return_feeds {
            note_id(feed.id);
        }
        for feed in &snapshot.audio_feeds {
            note_id(feed.id);
        }
        for route in &snapshot.midi_routes {
            note_id(route.id);
        }
        if snapshot.next_id <= max_id {
            return Err(Invalid("next project id must exceed all existing ids"));
        }
        // Historical inline formats did not carry a receiver. Reconstruct it
        // from their authoritative singleton binding, including removed/moved
        // inline instruments between frozen migration layers.
        for source in &mut snapshot.native_sources {
            source.receiver = None;
        }
        let mut legacy_bindings = BTreeSet::new();
        for track in &snapshot.tracks {
            let Some(instrument) = &track.instrument else {
                continue;
            };
            if let Some(source) = snapshot
                .native_sources
                .iter_mut()
                .find(|s| s.devices.iter().any(|d| d.id == instrument.id))
            {
                if !legacy_bindings.insert(source.id) {
                    return Err(Invalid("legacy snapshots cannot share source bindings"));
                }
                if source.devices.len() != 1 || source.instrument_index != 0 {
                    return Err(Invalid(
                        "legacy instrument does not identify a singleton source",
                    ));
                }
                source.devices[0] = instrument.clone();
                if source.receiver.is_none() {
                    source.receiver = Some(track.id);
                }
            } else {
                if snapshot.native_sources.len() >= crate::MAX_NATIVE_SOURCES {
                    return Err(Invalid("native source limit reached"));
                }
                let id = snapshot.next_id;
                snapshot.next_id = id
                    .checked_add(1)
                    .ok_or(Invalid("project id space exhausted"))?;
                snapshot.native_sources.push(crate::NativeSourceSnapshot {
                    id,
                    name: track.name.clone(),
                    devices: vec![instrument.clone()],
                    instrument_index: 0,
                    receiver: Some(track.id),
                });
                legacy_bindings.insert(id);
            }
        }
        Self::from_snapshot(snapshot)
    }
}
