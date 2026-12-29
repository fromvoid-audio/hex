//! Deterministic showcase project and synthesized WAV media generator for
//! automated release screenshots.
//!
//! Creates a self-contained, schema-valid project in a caller-owned directory
//! with realistic waveforms, MIDI patterns, arrangement sections, track groups,
//! native devices, gain automation, focal marks, and session scenes. All names
//! follow hex's lowercase UI convention.

mod gallery;
mod media;
mod tracks;

pub use gallery::{
    GalleryArtifacts, GallerySample, build_gallery_project, gallery_native_reservation,
    write_gallery_project,
};
use hex_devices::{
    limiter::TYPE_ID as LIMITER_TYPE_ID, multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID,
    reverb::REVERB_TYPE_ID,
};
use hex_lattice_contract::NativeDeviceState;
use hex_project::{
    ArrangementLocatorSnapshot, ArrangementSectionSnapshot, AssetSnapshot, BeatTime,
    DEFAULT_MARK_TYPES, DeviceModulation, DeviceSnapshot, ElementColor, FocalRangeSnapshot,
    IDENTITY_CONVERSION, LoopRegion, MarkTypeSnapshot, Meter, MeterPoint, Project,
    ReturnTrackSnapshot, Snapshot, Tempo, TempoPoint, TrackFocalRangesSnapshot,
};
use media::{
    FRAMES_PER_BAR, IdAlloc, SAMPLE_RATE, beat, synth_drums_wav, synth_perc_wav, synth_texture_wav,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tracks::{
    ShowcaseAssets, ShowcaseScenes, ShowcaseTrackIds, build_session, build_tracks, default_effect,
};

const PROJECT_FILENAME: &str = "showcase.hex";

/// Name of the primary showcase track selected when opening the screenshot view.
pub const SHOWCASE_SELECTED_TRACK: &str = "lead synth";

/// Metadata about a generated showcase project directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowcaseArtifacts {
    pub project_path: PathBuf,
    pub selected_track_name: &'static str,
    pub total_frames: u64,
}

fn bar_beat(bar_index: u64) -> Result<BeatTime, String> {
    beat(bar_index * 4, 1)
}

fn bar_frame(bar_index: u64) -> u64 {
    bar_index * FRAMES_PER_BAR
}

fn device(ids: &mut IdAlloc, state: NativeDeviceState) -> DeviceSnapshot {
    DeviceSnapshot {
        modulation: DeviceModulation::default(),
        parent: None,
        automation: Vec::new(),
        comparison: None,
        id: ids.next(),
        bypassed: false,
        state,
    }
}

/// Build the validated showcase `Project` referencing the given synthesized WAV
/// files and durations.
pub fn build_showcase_project(
    drums_wav: (&Path, u64),
    perc_wav: (&Path, u64),
    texture_wav: (&Path, u64),
) -> Result<Project, String> {
    let mut ids = IdAlloc::new();
    let assets = ShowcaseAssets {
        drums_id: ids.next(),
        drums_frames: drums_wav.1,
        perc_id: ids.next(),
        perc_frames: perc_wav.1,
        texture_id: ids.next(),
        texture_frames: texture_wav.1,
    };
    let return_reverb_id = ids.next();
    let track_ids = ShowcaseTrackIds {
        drums_group: ids.next(),
        kick: ids.next(),
        perc: ids.next(),
        bass: ids.next(),
        lead: ids.next(),
        chords: ids.next(),
        texture: ids.next(),
    };

    let mark_types: Vec<MarkTypeSnapshot> = DEFAULT_MARK_TYPES
        .iter()
        .map(|&(name, color)| MarkTypeSnapshot {
            id: ids.next(),
            name: name.to_owned(),
            color,
        })
        .collect();
    let (foundation_mark, identity_mark, atmosphere_mark) =
        (mark_types[0].id, mark_types[1].id, mark_types[3].id);

    let scenes = ShowcaseScenes {
        intro: ids.next(),
        verse: ids.next(),
        chorus: ids.next(),
        outro: ids.next(),
    };
    let sections = vec![
        ArrangementSectionSnapshot {
            id: ids.next(),
            name: "intro".into(),
            color: ElementColor::Cyan,
            start: bar_beat(0)?,
            end: bar_beat(4)?,
            linked_scene: Some(scenes.intro),
        },
        ArrangementSectionSnapshot {
            id: ids.next(),
            name: "verse".into(),
            color: ElementColor::Green,
            start: bar_beat(4)?,
            end: bar_beat(8)?,
            linked_scene: Some(scenes.verse),
        },
        ArrangementSectionSnapshot {
            id: ids.next(),
            name: "chorus".into(),
            color: ElementColor::Orange,
            start: bar_beat(8)?,
            end: bar_beat(12)?,
            linked_scene: Some(scenes.chorus),
        },
        ArrangementSectionSnapshot {
            id: ids.next(),
            name: "outro".into(),
            color: ElementColor::Violet,
            start: bar_beat(12)?,
            end: bar_beat(16)?,
            linked_scene: Some(scenes.outro),
        },
    ];

    let tracks = build_tracks(&mut ids, &track_ids, &assets, return_reverb_id)?;
    let session = build_session(&mut ids, &track_ids, &assets, &scenes)?;

    let mut track_focal_ranges = vec![
        TrackFocalRangesSnapshot {
            track: track_ids.drums_group,
            ranges: vec![FocalRangeSnapshot {
                start: bar_beat(4)?,
                end: bar_beat(12)?,
                mark_type: foundation_mark,
            }],
        },
        TrackFocalRangesSnapshot {
            track: track_ids.perc,
            ranges: vec![FocalRangeSnapshot {
                start: bar_beat(0)?,
                end: bar_beat(4)?,
                mark_type: identity_mark,
            }],
        },
        TrackFocalRangesSnapshot {
            track: track_ids.texture,
            ranges: vec![FocalRangeSnapshot {
                start: bar_beat(4)?,
                end: bar_beat(8)?,
                mark_type: atmosphere_mark,
            }],
        },
    ];
    track_focal_ranges.sort_by_key(|entry| entry.track);

    let locators = vec![
        ArrangementLocatorSnapshot {
            id: ids.next(),
            frame: bar_frame(4),
            name: Some("drop".into()),
            review: None,
        },
        ArrangementLocatorSnapshot {
            id: ids.next(),
            frame: bar_frame(8),
            name: Some("hook".into()),
            review: None,
        },
    ];

    let return_tracks = vec![ReturnTrackSnapshot {
        pre_fader: false,
        id: return_reverb_id,
        name: "hall".into(),
        gain: 0.78,
        muted: false,
        devices: vec![device(&mut ids, default_effect(REVERB_TYPE_ID)?)],
    }];

    let main_devices = vec![
        device(&mut ids, default_effect(MULTIBAND_DYNAMICS_TYPE_ID)?),
        device(&mut ids, default_effect(LIMITER_TYPE_ID)?),
    ];

    let loop_region = Some(
        LoopRegion::new(bar_frame(4), bar_frame(12), true).map_err(|error| error.0.to_owned())?,
    );

    Project::from_legacy_snapshot(Snapshot {
        automatic_track_names: Vec::new(),
        mixer_automation: Vec::new(),
        group_device_automation: Vec::new(),
        frozen_tracks: Vec::new(),
        track_io: Vec::new(),
        scene_follow_actions: Vec::new(),
        clip_follow_actions: Vec::new(),
        scene_lead_ins: Vec::new(),
        scene_recalls: Vec::new(),
        console_pads: Vec::new(),
        track_midi_processors: Vec::new(),
        device_chain_out_sections: Vec::new(),
        group_track_limits: Vec::new(),
        solo_locked_tracks: Vec::new(),
        processing_bypassed_tracks: Vec::new(),
        main_processing_bypassed: false,
        main_mono: false,
        automation_modes: Vec::new(),
        reference_track: None,
        tag_colors: Default::default(),
        mark_types,
        track_focal_ranges,
        retained_source_paths: Vec::new(),
        aliases: Default::default(),
        native_sources: Vec::new(),
        arrangement_sections: sections,
        auto_first_section: Default::default(),
        target_gain_db: Some(-6.0),
        automation_write_style: Default::default(),
        groove_pool: Default::default(),
        metronome_settings: Default::default(),
        scene_metronome: None,
        track_sounds: Vec::new(),
        review_markers: Default::default(),
        arrangement_locators: locators,
        main_devices,
        tuning: Default::default(),
        sample_rate: SAMPLE_RATE,
        sample_rate_mode: Default::default(),
        next_id: ids.next(),
        assets: vec![
            AssetSnapshot {
                original_source: None,
                source_fingerprint: None,
                id: assets.drums_id,
                path: drums_wav.0.to_path_buf(),
                source_sample_rate: SAMPLE_RATE,
                source_frames: assets.drums_frames,
                playback_frames: assets.drums_frames,
                conversion_version: IDENTITY_CONVERSION,
            },
            AssetSnapshot {
                original_source: None,
                source_fingerprint: None,
                id: assets.perc_id,
                path: perc_wav.0.to_path_buf(),
                source_sample_rate: SAMPLE_RATE,
                source_frames: assets.perc_frames,
                playback_frames: assets.perc_frames,
                conversion_version: IDENTITY_CONVERSION,
            },
            AssetSnapshot {
                original_source: None,
                source_fingerprint: None,
                id: assets.texture_id,
                path: texture_wav.0.to_path_buf(),
                source_sample_rate: SAMPLE_RATE,
                source_frames: assets.texture_frames,
                playback_frames: assets.texture_frames,
                conversion_version: IDENTITY_CONVERSION,
            },
        ],
        tracks,
        return_tracks,
        session,
        loop_region,
        master_gain: 0.92,
        tempo_points: vec![TempoPoint::new(BeatTime::ZERO, Tempo::DEFAULT)],
        meter_points: vec![MeterPoint::new(BeatTime::ZERO, Meter::COMMON_TIME)],
        audio_feeds: Vec::new(),
        midi_routes: Vec::new(),
        sidechains: Vec::new(),
        device_output_routes: Vec::new(),
        return_feeds: Vec::new(),
        import_provenance: None,
    })
    .map_err(|error| format!("validate showcase project: {}", error.0))
}

/// Synthesize WAV stems and save `showcase.hex` into `directory`.
pub fn write_showcase_project(directory: &Path) -> Result<ShowcaseArtifacts, String> {
    fs::create_dir_all(directory)
        .map_err(|error| format!("create showcase directory {}: {error}", directory.display()))?;
    let directory = fs::canonicalize(directory)
        .map_err(|error| format!("canonicalize showcase directory: {error}"))?;
    let drums_path = directory.join("drums.wav");
    let perc_path = directory.join("perc.wav");
    let texture_path = directory.join("texture.wav");
    let drums_frames = synth_drums_wav(&drums_path)?;
    let perc_frames = synth_perc_wav(&perc_path)?;
    let texture_frames = synth_texture_wav(&texture_path)?;

    let project = build_showcase_project(
        (&drums_path, drums_frames),
        (&perc_path, perc_frames),
        (&texture_path, texture_frames),
    )?;
    let project_path = directory.join(PROJECT_FILENAME);
    hex_storage::save_new(&project_path, &project)
        .map_err(|error| format!("save showcase project: {error}"))?;

    Ok(ShowcaseArtifacts {
        project_path,
        selected_track_name: SHOWCASE_SELECTED_TRACK,
        total_frames: bar_frame(16),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("hex-{label}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn showcase_project_validates_saves_and_reopens_cleanly() {
        let dir = unique_temp_dir("showcase-roundtrip");
        let artifacts = write_showcase_project(&dir).expect("write showcase project");
        assert!(artifacts.project_path.is_file());
        assert_eq!(artifacts.selected_track_name, SHOWCASE_SELECTED_TRACK);

        let reopened = hex_storage::load(&artifacts.project_path).expect("reopen showcase project");
        assert_eq!(reopened.sample_rate(), SAMPLE_RATE);
        assert_eq!(reopened.tracks().len(), 7);
        assert_eq!(reopened.arrangement_sections().len(), 4);
        assert_eq!(reopened.target_gain_db(), Some(-6.0));
        assert!(
            reopened
                .tracks()
                .iter()
                .any(|track| track.name() == SHOWCASE_SELECTED_TRACK && track.devices().len() == 3)
        );
        assert!(
            reopened
                .tracks()
                .iter()
                .all(|track| track.name() == track.name().to_lowercase())
        );
        assert!(
            reopened
                .arrangement_sections()
                .iter()
                .all(|section| section.name() == section.name().to_lowercase())
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
