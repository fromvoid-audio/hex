//! Translated musical copies at constant tempo share prepared roots exactly.
use super::*;
use hex_project::{AudioViewMode, AudioViewPlacement, BeatsPreserve, BeatsTail, ClipFade};

const MODES: [WarpMode; 7] = [
    WarpMode::RePitch,
    WarpMode::Beats {
        preserve: BeatsPreserve::Division(BeatTime::from_raw(BeatTime::ONE.raw() / 4)),
        tail: BeatsTail::Alternating,
        decay: 75,
    },
    WarpMode::Beats {
        preserve: BeatsPreserve::Transients,
        tail: BeatsTail::Forward,
        decay: 100,
    },
    WarpMode::Tones { grain_ms: 40 },
    WarpMode::Texture {
        grain_ms: 40,
        fluctuation: 60,
        seed: 91,
    },
    WarpMode::Complex,
    WarpMode::ComplexPro {
        formants: 75,
        envelope: 128,
    },
];

/// One beat is 4000 frames at the compact fixture's 8 kHz and the default 120 bpm.
const BEAT_FRAMES: u64 = 4_000;
const ALIGNED: [u64; 2] = [3 * BEAT_FRAMES, 6 * BEAT_FRAMES];
/// Not on a Q32 frame boundary once converted to beats.
const UNALIGNED: u64 = 9 * BEAT_FRAMES + 1;

#[test]
fn musical_left_extension_renders_silence_then_retained_audio_through_history() {
    let (mut editor, clip, media) = fixture(false);
    const FULL_BEAT_FRAMES: u64 = 8_000;
    let track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track,
            start: 2 * FULL_BEAT_FRAMES,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    let context = isolated(64 * 1024 * 1024, 32 * 1024 * 1024, 64);
    let original_state = editor.project().snapshot();
    let original_media = media.values().next().unwrap().frames().to_vec();
    let original = render(
        &prepare(&editor, &media, &context),
        2 * FULL_BEAT_FRAMES,
        8_000,
        127,
    );
    assert!(
        original
            .iter()
            .any(|frame| frame[0] != 0.0 || frame[1] != 0.0)
    );

    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: FULL_BEAT_FRAMES,
        }))
        .unwrap();
    let extended_state = editor.project().snapshot();
    let edited = editor.project().clip(clip).unwrap();
    assert_eq!(
        (edited.start(), edited.duration()),
        (FULL_BEAT_FRAMES, 16_000)
    );
    assert!(matches!(
        edited.audio_edit().unwrap().placement.unwrap().mode,
        AudioViewMode::OnceWithLead(_)
    ));
    let prepared = prepare(&editor, &media, &context);
    for block in [1, 127, 512] {
        let rendered = render(&prepared, FULL_BEAT_FRAMES, 16_000, block);
        assert!(rendered[..8_000].iter().all(|frame| *frame == [0.0; 2]));
        assert_eq!(&rendered[8_000..], original);
    }
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), original_state);
    assert_eq!(
        render(
            &prepare(&editor, &media, &context),
            2 * FULL_BEAT_FRAMES,
            8_000,
            127
        ),
        original
    );
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), extended_state);
    let restored = render(
        &prepare(&editor, &media, &context),
        FULL_BEAT_FRAMES,
        16_000,
        127,
    );
    assert!(restored[..8_000].iter().all(|frame| *frame == [0.0; 2]));
    assert_eq!(&restored[8_000..], original);
    assert_eq!(media.values().next().unwrap().frames(), original_media);
}

/// A warped musical clip, optionally a Repeat placement `outer` beats long,
/// pasted at aligned and unaligned onsets.
fn copies(
    mode: WarpMode,
    neutral_fades: bool,
    outer_halves: Option<u64>,
) -> (
    Editor,
    Vec<hex_project::ClipId>,
    BTreeMap<hex_project::AssetId, Audio>,
) {
    let (mut editor, clip, media) = fixture_at(8_000, 4_000, 499, 801, false);
    if neutral_fades {
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipSourceGain {
                clip,
                points: vec![
                    SourceGainPoint {
                        frame: 0,
                        gain_q16: 65_536,
                    },
                    SourceGainPoint {
                        frame: 2_500,
                        gain_q16: 24_000,
                    },
                ],
            },
        ))
        .unwrap();
    let settings = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        mode,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    if let Some(halves) = outer_halves {
        let mut snapshot = editor.project().snapshot();
        let row = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
        let edit = row.edit.as_mut().unwrap();
        let span = edit.domain.clock.length();
        edit.placement = Some(AudioViewPlacement {
            mode: AudioViewMode::Repeat,
            outer_length: AudioDomainClock::Beats(BeatTime::from_raw(span * halves / 2)),
            cycle_phase: 0,
        });
        row.duration = BEAT_FRAMES * halves / 2;
        row.fade = ClipFade::neutral(row.duration).unwrap();
        editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 32).unwrap();
    }
    let track = editor.project().tracks()[0].id();
    let clipboard = Arc::new(editor.project().capture_clips(&[clip]).unwrap());
    for frame in ALIGNED.into_iter().chain([UNALIGNED]) {
        editor
            .execute(Command::from(hex_project::ClipCommand::PasteClips {
                clipboard: Arc::clone(&clipboard),
                track,
                frame,
                insert: false,
            }))
            .unwrap();
    }
    let ids = editor.project().tracks()[0]
        .clips()
        .iter()
        .map(|clip| clip.id())
        .collect();
    (editor, ids, media)
}

fn views_by_start(editor: &Editor, prepared: &crate::PreparedRevision) -> BTreeMap<u64, Audio> {
    prepared
        .arrangement()
        .audio_clip_views()
        .iter()
        .map(|view| {
            (
                editor.project().clip(view.clip).unwrap().start(),
                view.audio.clone(),
            )
        })
        .collect()
}

/// An uncached context prepares every clip at its own origin: the oracle.
fn independent(
    editor: &Editor,
    media: &BTreeMap<hex_project::AssetId, Audio>,
) -> Vec<crate::Frame> {
    render(
        &prepare(editor, media, &isolated(64 * 1024 * 1024, 0, 0)),
        0,
        (UNALIGNED + 3 * BEAT_FRAMES) as usize,
        509,
    )
}

fn translated_musical_copies_share_roots_with_exact_output_at_constant_tempo(
    mode: WarpMode,
    outer_halves: Option<u64>,
) {
    let (editor, ids, media) = copies(mode, true, outer_halves);
    assert_eq!(ids.len(), 1 + ALIGNED.len() + 1);
    let context = isolated(64 * 1024 * 1024, 32 * 1024 * 1024, 64);
    let shared = prepare(&editor, &media, &context);
    let label = format!("{mode:?} outer={outer_halves:?}");
    assert_eq!(
        render(&shared, 0, (UNALIGNED + 3 * BEAT_FRAMES) as usize, 127),
        independent(&editor, &media),
        "{label}"
    );
    let views = views_by_start(&editor, &shared);
    let origin = &views[&0];
    for start in ALIGNED {
        assert!(origin.shares_pcm_with(&views[&start]), "{label} at {start}");
    }
    assert!(origin.shares_pcm_with(&views[&UNALIGNED]), "{label}");
}

macro_rules! translated_case {
    ($name:ident, $mode:expr, $outer:expr) => {
        #[test]
        fn $name() {
            translated_musical_copies_share_roots_with_exact_output_at_constant_tempo(
                MODES[$mode],
                $outer,
            );
        }
    };
}
translated_case!(repitch_original, 0, None);
translated_case!(repitch_repeat_one, 0, Some(2));
translated_case!(repitch_repeat_partial, 0, Some(5));
translated_case!(division_original, 1, None);
translated_case!(division_repeat_one, 1, Some(2));
translated_case!(division_repeat_partial, 1, Some(5));
translated_case!(transient_original, 2, None);
translated_case!(transient_repeat_one, 2, Some(2));
translated_case!(transient_repeat_partial, 2, Some(5));
translated_case!(tones_original, 3, None);
translated_case!(tones_repeat_one, 3, Some(2));
translated_case!(tones_repeat_partial, 3, Some(5));
translated_case!(texture_original, 4, None);
translated_case!(texture_repeat_one, 4, Some(2));
translated_case!(texture_repeat_partial, 4, Some(5));
translated_case!(complex_original, 5, None);
translated_case!(complex_repeat_one, 5, Some(2));
translated_case!(complex_repeat_partial, 5, Some(5));
translated_case!(complex_pro_original, 6, None);
translated_case!(complex_pro_repeat_one, 6, Some(2));
translated_case!(complex_pro_repeat_partial, 6, Some(5));

fn faded_musical_copies_stay_exact(mode: WarpMode) {
    // Authored fades record their absolute projection; still exact either way.
    let (editor, _, media) = copies(mode, false, None);
    let context = isolated(64 * 1024 * 1024, 32 * 1024 * 1024, 64);
    assert_eq!(
        render(
            &prepare(&editor, &media, &context),
            0,
            (UNALIGNED + 3 * BEAT_FRAMES) as usize,
            257
        ),
        independent(&editor, &media),
        "{mode:?} fades"
    );
}

fn tempo_musical_copies_stay_exact_and_unshared(mode: WarpMode) {
    // A second tempo makes every onset's projection distinct.
    let (mut editor, _, media) = copies(mode, true, Some(5));
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::from_raw(BeatTime::ONE.raw() * 4),
            tempo: Tempo::new(97_000_000).unwrap(),
        }))
        .unwrap();
    let context = isolated(64 * 1024 * 1024, 32 * 1024 * 1024, 64);
    let prepared = prepare(&editor, &media, &context);
    assert_eq!(
        render(&prepared, 0, (UNALIGNED + 3 * BEAT_FRAMES) as usize, 63),
        independent(&editor, &media),
        "{mode:?} tempo"
    );
    let views = views_by_start(&editor, &prepared);
    assert!(
        !views[&0].shares_pcm_with(&views[&ALIGNED[0]]),
        "{mode:?} tempo"
    );
}

#[test]
fn repitch_faded_copies_stay_exact() {
    faded_musical_copies_stay_exact(MODES[0]);
}
#[test]
fn transient_faded_copies_stay_exact() {
    faded_musical_copies_stay_exact(MODES[2]);
}
#[test]
fn texture_faded_copies_stay_exact() {
    faded_musical_copies_stay_exact(MODES[4]);
}
#[test]
fn repitch_tempo_copies_stay_exact_and_unshared() {
    tempo_musical_copies_stay_exact_and_unshared(MODES[0]);
}
#[test]
fn transient_tempo_copies_stay_exact_and_unshared() {
    tempo_musical_copies_stay_exact_and_unshared(MODES[2]);
}
#[test]
fn texture_tempo_copies_stay_exact_and_unshared() {
    tempo_musical_copies_stay_exact_and_unshared(MODES[4]);
}

#[test]
fn default_transform_cache_retains_over_256_distinct_entries_without_thrashing() {
    const DISTINCT_ENTRIES: usize = 260;
    let (editor, clip_id, media) = fixture_at(8_000, 16, 0, 0, false);
    let clip = editor.project().clip(clip_id).unwrap();
    let asset = editor.project().asset(clip.asset()).unwrap();
    let source = &media[&asset.id()];
    let edits: Vec<AudioClipEdit> = (1..=DISTINCT_ENTRIES)
        .map(|pitch| AudioClipEdit::reconstruct_plain_pitch(clip, pitch as i16).unwrap())
        .collect();
    let context = AudioTransformPreparation::default();
    let pass0: Vec<Audio> = context
        .transaction(|| {
            edits
                .iter()
                .map(|edit| context.prepare_audio(editor.project(), edit, asset, source))
                .collect::<Result<Vec<_>, _>>()
        })
        .unwrap();
    let hits_before = context.cache_hits();
    let pass1: Vec<Audio> = context
        .transaction(|| {
            edits
                .iter()
                .map(|edit| context.prepare_audio(editor.project(), edit, asset, source))
                .collect::<Result<Vec<_>, _>>()
        })
        .unwrap();
    assert_eq!(
        context.cache_hits() - hits_before,
        DISTINCT_ENTRIES as u64,
        "recompiling > 256 distinct transforms must reuse every cached entry"
    );
    for (index, (first, second)) in pass0.iter().zip(pass1.iter()).enumerate() {
        assert!(
            first.shares_pcm_with(second),
            "transform {index} was evicted and reallocated as an unshared PCM buffer"
        );
    }
    const {
        assert!(MAX_CACHED_DERIVED_BYTES <= MAX_RETAINED_DERIVED_BYTES);
        assert!(MAX_CACHED_TRANSFORMS >= 2_048);
    }
}

#[test]
fn duplicated_tracks_stay_clock_locked_across_tempo_changes() {
    use hex_project::{ClipCommand, TrackCommand};
    for (rate, bpm) in [(44_100_u32, 137_u64), (48_000, 140)] {
        let frames = u64::from(rate) / 2;
        let mut editor = Editor::new(Project::new(rate).unwrap(), 32).unwrap();
        let mut media = BTreeMap::new();
        // One track is arranged at 120 BPM before changing tempo. Build the
        // other afterwards. The right channels must null, the left proves
        // both silence and common-mode timing errors cannot pass unnoticed.
        for (index, impulse) in [[0.25, 0.25], [0.0, -0.25]].into_iter().enumerate() {
            let Created::Imported { clip, asset, .. } = editor
                .execute(Command::from(ClipCommand::ImportAudioTrack {
                    name: format!("track {index}"),
                    path: format!("track-{index}.wav").into(),
                    sample_rate: rate,
                    frames,
                }))
                .unwrap()
            else {
                panic!("import")
            };
            let mut pcm = vec![[0.0; 2]; frames as usize];
            pcm[0] = impulse;
            media.insert(asset, Audio::new(rate, pcm).unwrap());
            editor
                .execute(Command::from(ClipCommand::SetClipFades {
                    clip,
                    fade_in: 0,
                    fade_out: 0,
                }))
                .unwrap();
            let settings = default_audio_warp(
                editor.project().clip(clip).unwrap(),
                editor.project().tempo_map(),
                WarpMode::RePitch,
            )
            .unwrap();
            editor
                .execute(Command::from(ClipCommand::SetAudioClipWarp {
                    clip,
                    settings: Some(settings),
                }))
                .unwrap();
            if index == 1 {
                editor
                    .execute(Command::from(TrackCommand::SetProjectTempo {
                        tempo: Tempo::new((bpm * 1_000_000) as u32).unwrap(),
                    }))
                    .unwrap();
            }
            let mut last = clip;
            for _ in 1..16 {
                let Created::Clips { first, .. } = editor
                    .execute(Command::from(ClipCommand::DuplicateClips(vec![last])))
                    .unwrap()
                else {
                    panic!("duplicate")
                };
                last = first;
            }
        }
        let revision = prepare(&editor, &media, &AudioTransformPreparation::default());
        for beat in 0..16 {
            let frame = (beat * 60 * u64::from(rate) + bpm / 2) / bpm;
            let lead = frame.min(128);
            for block in [128, 97] {
                let audio = render(&revision, frame - lead, lead as usize + 32, block);
                assert!(
                    audio[lead as usize][0] > 0.1,
                    "{rate} beat {beat} frame {frame}"
                );
                assert!(
                    audio.iter().all(|sample| sample[1] == 0.0),
                    "{rate} beat {beat} frame {frame} block {block}"
                );
            }
        }
    }
}
