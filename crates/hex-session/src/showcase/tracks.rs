//! Track, device-chain, and Console session builders for the showcase project.

use super::media::{IdAlloc, bass_pattern, beat, chord_pattern, lead_pattern};
use super::{SHOWCASE_SELECTED_TRACK, bar_beat, bar_frame, device};
use hex_devices::{
    chorus::CHORUS_TYPE_ID,
    compressor::COMPRESSOR_TYPE_ID,
    eq::{EqState, Node, NodeId, NodeKind},
    filter_delay::FILTER_DELAY_TYPE_ID,
    operator_state::OPERATOR_TYPE_ID,
    reverb::REVERB_TYPE_ID,
    saturator::SATURATOR_TYPE_ID,
    wavetable::WAVETABLE_TYPE_ID,
};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
use hex_project::{
    ClipFade, ClipFlavor, ClipGain, ClipSnapshot, ElementColor, GainInterpolation, GainPoint,
    MidiClipSnapshot, MidiClipVolume, MidiNoteSnapshot, MidiOneShotBoundary, MidiSourceSnapshot,
    SceneSnapshot, SendLevelSnapshot, SessionAudioClipSnapshot, SessionAudioLoop,
    SessionCellContentSnapshot, SessionCellSnapshot, SessionMidiClipSnapshot, SessionSnapshot,
    TrackContentSnapshot, TrackKind, TrackSnapshot,
};

pub(super) struct ShowcaseTrackIds {
    pub(super) drums_group: u64,
    pub(super) kick: u64,
    pub(super) perc: u64,
    pub(super) bass: u64,
    pub(super) lead: u64,
    pub(super) chords: u64,
    pub(super) texture: u64,
}

pub(super) struct ShowcaseAssets {
    pub(super) drums_id: u64,
    pub(super) drums_frames: u64,
    pub(super) perc_id: u64,
    pub(super) perc_frames: u64,
    pub(super) texture_id: u64,
    pub(super) texture_frames: u64,
}

pub(super) struct ShowcaseScenes {
    pub(super) intro: u64,
    pub(super) verse: u64,
    pub(super) chorus: u64,
    pub(super) outro: u64,
}

struct AudioClipSpec<'a> {
    name: &'a str,
    asset: u64,
    source_length: u64,
    start_bar: u64,
    bars: u64,
    fade_in_frames: u64,
    fade_out_frames: u64,
    looping: bool,
}

pub(super) fn default_effect(type_id: DeviceTypeId) -> Result<NativeDeviceState, String> {
    let registry = hex_devices::native_registry().map_err(|error| format!("{error:?}"))?;
    registry.default_state(type_id).map_err(|error| {
        format!(
            "default effect state for {}: {error:?}",
            type_id.as_str().unwrap_or("unknown")
        )
    })
}

fn default_instrument(type_id: DeviceTypeId) -> Result<NativeDeviceState, String> {
    let registry =
        hex_devices::native_instrument_registry().map_err(|error| format!("{error:?}"))?;
    registry.default_state(type_id).map_err(|error| {
        format!(
            "default instrument state for {}: {error:?}",
            type_id.as_str().unwrap_or("unknown")
        )
    })
}

pub(super) fn sculpted_lead_eq() -> Result<NativeDeviceState, String> {
    let mut settings = EqState::default();
    let nodes = [
        (1, NodeKind::LowCut, 85.0_f32, 0.0_f32, 0.72_f32, 1_u8),
        (2, NodeKind::Bell, 320.0_f32, -2.6_f32, 1.35_f32, 0_u8),
        (3, NodeKind::Bell, 2_400.0_f32, 3.4_f32, 1.10_f32, 0_u8),
        (4, NodeKind::HighShelf, 9_200.0_f32, 2.4_f32, 0.75_f32, 0_u8),
    ];
    for (id, kind, frequency_hz, gain_db, q, slope) in nodes {
        let mut node = Node::new(
            NodeId::new(id).map_err(|error| format!("{error:?}"))?,
            frequency_hz,
            gain_db,
            0,
        )
        .map_err(|error| format!("showcase eq node: {error:?}"))?;
        node.kind = kind;
        node.q = q;
        node.slope = slope;
        settings
            .add(node)
            .map_err(|error| format!("showcase eq node: {error:?}"))?;
    }
    settings
        .encode()
        .map_err(|error| format!("encode showcase eq: {error:?}"))
}

fn midi_clip(
    ids: &mut IdAlloc,
    name: &str,
    start_bar: u64,
    bars: u64,
    build_notes: impl FnOnce(&mut IdAlloc) -> Result<Vec<MidiNoteSnapshot>, String>,
) -> Result<MidiClipSnapshot, String> {
    let id = ids.next();
    let notes = build_notes(ids)?;
    let length_raw = beat(bars * 4, 1)?.raw();
    Ok(MidiClipSnapshot {
        content_view: None,
        active: true,
        playback_offset_raw: 0,
        one_shot_boundary: MidiOneShotBoundary::SourceEnd,
        pattern_mode: false,
        generator: None,
        pattern_lengths: Vec::new(),
        volume: MidiClipVolume::default(),
        name: name.to_owned(),
        flavor: ClipFlavor::default(),
        id,
        start_raw: bar_beat(start_bar)?.raw(),
        length_raw,
        source_length_raw: length_raw,
        source_start_raw: 0,
        loop_start_raw: 0,
        loop_end_raw: length_raw,
        looping: false,
        notes,
        expression_lanes: Vec::new(),
    })
}

fn audio_clip(ids: &mut IdAlloc, spec: AudioClipSpec<'_>) -> Result<ClipSnapshot, String> {
    let duration = bar_frame(spec.bars);
    let fade = if spec.fade_in_frames > 0 || spec.fade_out_frames > 0 {
        ClipFade::new(duration, 0, spec.fade_in_frames, spec.fade_out_frames)
            .map_err(|error| error.0.to_owned())?
    } else {
        ClipFade::neutral(duration).map_err(|error| error.0.to_owned())?
    };
    Ok(ClipSnapshot {
        active: true,
        name: spec.name.to_owned(),
        flavor: ClipFlavor::default(),
        id: ids.next(),
        asset: spec.asset,
        start: bar_frame(spec.start_bar),
        duration,
        source_offset: 0,
        source_length: spec.source_length,
        looping: spec.looping,
        source_phase: 0,
        edit: None,
        fade,
        gain: ClipGain::UNITY,
    })
}

fn gain_point(bar: u64, gain: f32, outgoing: GainInterpolation) -> Result<GainPoint, String> {
    Ok(GainPoint {
        incoming_gain: None,
        beat: bar_beat(bar)?,
        gain,
        outgoing,
    })
}

pub(super) fn base_track(
    id: u64,
    name: &str,
    kind: TrackKind,
    parent_group: Option<u64>,
    color: ElementColor,
    gain: f32,
    balance: f32,
) -> TrackSnapshot {
    TrackSnapshot {
        group_output_mutes: Vec::new(),
        tags: Vec::new(),
        kind,
        parent_group,
        color,
        gain_envelope: Vec::new(),
        gain_touch_spans: Vec::new(),
        gain_touch_epoch: 0,
        id,
        name: name.to_owned(),
        gain,
        balance,
        muted: false,
        soloed: false,
        devices: Vec::new(),
        instrument: None,
        instrument_position: None,
        content: TrackContentSnapshot::Audio(Vec::new()),
        sends: Vec::new(),
    }
}

pub(super) fn build_tracks(
    ids: &mut IdAlloc,
    track_ids: &ShowcaseTrackIds,
    assets: &ShowcaseAssets,
    return_reverb_id: u64,
) -> Result<Vec<TrackSnapshot>, String> {
    let send = |gain: f32| {
        vec![SendLevelSnapshot {
            return_track: return_reverb_id,
            gain,
        }]
    };

    let mut drums_group = base_track(
        track_ids.drums_group,
        "drums",
        TrackKind::Group,
        None,
        ElementColor::Orange,
        0.90,
        0.0,
    );
    drums_group.devices = vec![
        device(ids, default_effect(COMPRESSOR_TYPE_ID)?),
        device(ids, default_effect(SATURATOR_TYPE_ID)?),
    ];

    let mut kick = base_track(
        track_ids.kick,
        "kick & hat",
        TrackKind::Ordinary,
        Some(track_ids.drums_group),
        ElementColor::Orange,
        0.92,
        0.0,
    );
    kick.devices = vec![device(ids, default_effect(COMPRESSOR_TYPE_ID)?)];
    kick.sends = send(0.14);
    kick.content = TrackContentSnapshot::Audio(vec![
        audio_clip(
            ids,
            AudioClipSpec {
                name: "kick intro",
                asset: assets.drums_id,
                source_length: assets.drums_frames,
                start_bar: 0,
                bars: 4,
                fade_in_frames: 0,
                fade_out_frames: 6_000,
                looping: true,
            },
        )?,
        audio_clip(
            ids,
            AudioClipSpec {
                name: "kick groove",
                asset: assets.drums_id,
                source_length: assets.drums_frames,
                start_bar: 4,
                bars: 4,
                fade_in_frames: 0,
                fade_out_frames: 0,
                looping: true,
            },
        )?,
        audio_clip(
            ids,
            AudioClipSpec {
                name: "kick chorus",
                asset: assets.drums_id,
                source_length: assets.drums_frames,
                start_bar: 8,
                bars: 4,
                fade_in_frames: 0,
                fade_out_frames: 0,
                looping: true,
            },
        )?,
        audio_clip(
            ids,
            AudioClipSpec {
                name: "kick outro",
                asset: assets.drums_id,
                source_length: assets.drums_frames,
                start_bar: 12,
                bars: 4,
                fade_in_frames: 0,
                fade_out_frames: 36_000,
                looping: true,
            },
        )?,
    ]);

    let mut perc = base_track(
        track_ids.perc,
        "percussion",
        TrackKind::Ordinary,
        Some(track_ids.drums_group),
        ElementColor::Amber,
        0.78,
        0.10,
    );
    perc.sends = send(0.24);
    perc.content = TrackContentSnapshot::Audio(vec![
        audio_clip(
            ids,
            AudioClipSpec {
                name: "perc loop a",
                asset: assets.perc_id,
                source_length: assets.perc_frames,
                start_bar: 4,
                bars: 4,
                fade_in_frames: 4_000,
                fade_out_frames: 0,
                looping: true,
            },
        )?,
        audio_clip(
            ids,
            AudioClipSpec {
                name: "perc loop b",
                asset: assets.perc_id,
                source_length: assets.perc_frames,
                start_bar: 8,
                bars: 4,
                fade_in_frames: 0,
                fade_out_frames: 12_000,
                looping: true,
            },
        )?,
    ]);

    let mut bass = base_track(
        track_ids.bass,
        "sub bass",
        TrackKind::Ordinary,
        None,
        ElementColor::Rose,
        0.88,
        0.0,
    );
    bass.devices = vec![device(ids, default_effect(SATURATOR_TYPE_ID)?)];
    bass.instrument = Some(device(ids, default_instrument(WAVETABLE_TYPE_ID)?));
    bass.instrument_position = Some(0);
    bass.content = TrackContentSnapshot::Hybrid {
        audio_clips: Vec::new(),
        midi_clips: vec![
            midi_clip(ids, "bass a", 4, 2, |a| bass_pattern(a, 0))?,
            midi_clip(ids, "bass b", 6, 2, |a| bass_pattern(a, 1))?,
            midi_clip(ids, "bass chorus a", 8, 2, |a| bass_pattern(a, 0))?,
            midi_clip(ids, "bass chorus b", 10, 2, |a| bass_pattern(a, 1))?,
            midi_clip(ids, "bass tail", 12, 2, |a| bass_pattern(a, 0))?,
        ],
    };

    let mut lead = base_track(
        track_ids.lead,
        SHOWCASE_SELECTED_TRACK,
        TrackKind::Ordinary,
        None,
        ElementColor::Cyan,
        0.86,
        -0.05,
    );
    lead.gain_envelope = vec![
        gain_point(4, 0.72, GainInterpolation::Linear)?,
        gain_point(8, 0.96, GainInterpolation::Linear)?,
        gain_point(12, 0.88, GainInterpolation::Linear)?,
        gain_point(16, 0.55, GainInterpolation::Step)?,
    ];
    lead.devices = vec![
        device(ids, sculpted_lead_eq()?),
        device(ids, default_effect(COMPRESSOR_TYPE_ID)?),
        device(ids, default_effect(FILTER_DELAY_TYPE_ID)?),
    ];
    lead.instrument = Some(device(ids, default_instrument(OPERATOR_TYPE_ID)?));
    lead.instrument_position = Some(0);
    lead.sends = send(0.34);
    lead.content = TrackContentSnapshot::Hybrid {
        audio_clips: Vec::new(),
        midi_clips: vec![
            midi_clip(ids, "arp intro", 2, 2, |a| lead_pattern(a, 0))?,
            midi_clip(ids, "hook a", 4, 2, |a| lead_pattern(a, 0))?,
            midi_clip(ids, "hook b", 6, 2, |a| lead_pattern(a, 1))?,
            midi_clip(ids, "chorus lead a", 8, 2, |a| lead_pattern(a, 1))?,
            midi_clip(ids, "chorus lead b", 10, 2, |a| lead_pattern(a, 0))?,
            midi_clip(ids, "arp outro", 12, 4, |a| lead_pattern(a, 0))?,
        ],
    };

    let mut chords = base_track(
        track_ids.chords,
        "chords",
        TrackKind::Ordinary,
        None,
        ElementColor::Violet,
        0.76,
        0.08,
    );
    chords.devices = vec![
        device(ids, default_effect(CHORUS_TYPE_ID)?),
        device(ids, default_effect(REVERB_TYPE_ID)?),
    ];
    chords.instrument = Some(device(ids, default_instrument(WAVETABLE_TYPE_ID)?));
    chords.instrument_position = Some(0);
    chords.sends = send(0.42);
    chords.content = TrackContentSnapshot::Hybrid {
        audio_clips: Vec::new(),
        midi_clips: vec![
            midi_clip(ids, "pad intro", 0, 4, |a| chord_pattern(a, 0))?,
            midi_clip(ids, "chords a", 4, 4, |a| chord_pattern(a, 0))?,
            midi_clip(ids, "chords b", 8, 4, |a| chord_pattern(a, 1))?,
            midi_clip(ids, "pad outro", 12, 4, |a| chord_pattern(a, 0))?,
        ],
    };

    let mut texture = base_track(
        track_ids.texture,
        "texture",
        TrackKind::Ordinary,
        None,
        ElementColor::Green,
        0.72,
        -0.12,
    );
    texture.gain_envelope = vec![
        gain_point(0, 0.45, GainInterpolation::Linear)?,
        gain_point(4, 0.85, GainInterpolation::Linear)?,
        gain_point(12, 0.92, GainInterpolation::Linear)?,
        gain_point(16, 0.35, GainInterpolation::Step)?,
    ];
    texture.devices = vec![device(ids, default_effect(REVERB_TYPE_ID)?)];
    texture.sends = send(0.50);
    texture.content = TrackContentSnapshot::Audio(vec![
        audio_clip(
            ids,
            AudioClipSpec {
                name: "swell intro",
                asset: assets.texture_id,
                source_length: assets.texture_frames,
                start_bar: 0,
                bars: 4,
                fade_in_frames: 36_000,
                fade_out_frames: 24_000,
                looping: false,
            },
        )?,
        audio_clip(
            ids,
            AudioClipSpec {
                name: "air chorus",
                asset: assets.texture_id,
                source_length: assets.texture_frames,
                start_bar: 8,
                bars: 4,
                fade_in_frames: 24_000,
                fade_out_frames: 24_000,
                looping: false,
            },
        )?,
        audio_clip(
            ids,
            AudioClipSpec {
                name: "swell outro",
                asset: assets.texture_id,
                source_length: assets.texture_frames,
                start_bar: 12,
                bars: 4,
                fade_in_frames: 18_000,
                fade_out_frames: 48_000,
                looping: false,
            },
        )?,
    ]);

    Ok(vec![drums_group, kick, perc, bass, lead, chords, texture])
}

fn audio_cell(
    ids: &mut IdAlloc,
    track: u64,
    scene: u64,
    name: &str,
    asset: u64,
    frames: u64,
) -> Result<SessionCellSnapshot, String> {
    Ok(SessionCellSnapshot {
        track,
        scene,
        content: SessionCellContentSnapshot::Audio(SessionAudioClipSnapshot {
            active: true,
            flavor: ClipFlavor::default(),
            id: ids.next(),
            name: name.to_owned(),
            asset,
            source_start: 0,
            source_end: frames,
            loop_range: Some(SessionAudioLoop::new(0, frames).map_err(|e| e.0.to_owned())?),
            gain: ClipGain::UNITY,
        }),
    })
}

pub(super) fn build_session(
    ids: &mut IdAlloc,
    track_ids: &ShowcaseTrackIds,
    assets: &ShowcaseAssets,
    scenes: &ShowcaseScenes,
) -> Result<SessionSnapshot, String> {
    let lead_notes = lead_pattern(ids, 1)?;
    let cells = vec![
        audio_cell(
            ids,
            track_ids.kick,
            scenes.intro,
            "kick intro",
            assets.drums_id,
            assets.drums_frames,
        )?,
        audio_cell(
            ids,
            track_ids.kick,
            scenes.verse,
            "kick groove",
            assets.drums_id,
            assets.drums_frames,
        )?,
        audio_cell(
            ids,
            track_ids.perc,
            scenes.verse,
            "perc loop",
            assets.perc_id,
            assets.perc_frames,
        )?,
        SessionCellSnapshot {
            track: track_ids.lead,
            scene: scenes.chorus,
            content: SessionCellContentSnapshot::Midi(SessionMidiClipSnapshot {
                content_view: None,
                return_length_raw: None,
                active: true,
                playback_offset_raw: 0,
                volume: MidiClipVolume::default(),
                flavor: ClipFlavor::default(),
                id: ids.next(),
                name: "chorus lead".into(),
                source: MidiSourceSnapshot {
                    one_shot_boundary: MidiOneShotBoundary::SourceEnd,
                    pattern_mode: false,
                    generator: None,
                    pattern_lengths: Vec::new(),
                    source_length_raw: beat(8, 1)?.raw(),
                    source_start_raw: 0,
                    loop_start_raw: 0,
                    loop_end_raw: beat(8, 1)?.raw(),
                    looping: true,
                    notes: lead_notes,
                    expression_lanes: Vec::new(),
                },
            }),
        },
    ];
    Ok(SessionSnapshot {
        scenes: vec![
            SceneSnapshot {
                timeline: None,
                alternative_origin: None,
                id: scenes.intro,
                name: "intro".into(),
            },
            SceneSnapshot {
                timeline: None,
                alternative_origin: None,
                id: scenes.verse,
                name: "verse".into(),
            },
            SceneSnapshot {
                timeline: None,
                alternative_origin: None,
                id: scenes.chorus,
                name: "chorus".into(),
            },
            SceneSnapshot {
                timeline: None,
                alternative_origin: None,
                id: scenes.outro,
                name: "outro".into(),
            },
        ],
        cells,
    })
}
