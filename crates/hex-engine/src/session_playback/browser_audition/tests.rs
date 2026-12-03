//! Playback continuity across canonical edits to a browser-monitored clip.
use super::*;
use crate::{
    Audio, PreparedRevision, SineTable,
    playback::{Playback, PlaybackCommand},
};
use hex_project::{Command, Created, Editor, ResolvedInputGrid};
use std::{collections::BTreeMap, sync::Arc};

#[test]
fn resizing_a_browser_audition_keeps_its_live_end_and_authored_playback_in_sync() {
    let signal = [0.25, -0.5];
    for (start, original, edited, elapsed) in
        [(512, 2048, 64, 32), (512, 64, 160, 32), (96, 64, 160, 80)]
    {
        let mut editor = Editor::new(hex_project::Project::new(44_100).unwrap(), 4).unwrap();
        let Created::Imported { track, asset, clip } = editor
            .execute(Command::ImportPreparedAudioTrackAt {
                name: "sample".into(),
                before_track: None,
                start,
                path: "sample.wav".into(),
                source_sample_rate: 44_100,
                source_frames: 2048,
                playback_frames: 2048,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            })
            .unwrap()
        else {
            panic!("expected import");
        };
        let resize = |duration| Command::TrimClip {
            clip,
            start,
            duration,
            source_offset: 0,
            source_length: duration,
        };
        if original < 2048 {
            editor.execute(resize(original)).unwrap();
        }
        let media = BTreeMap::from([(asset, Audio::new(44_100, vec![signal; 2048]).unwrap())]);
        let table = Arc::new(SineTable::new());
        let prepare = |editor: &Editor| {
            Arc::new(
                PreparedRevision::prepare(editor.project(), &media, Arc::clone(&table), None)
                    .unwrap(),
            )
        };
        let initial = prepare(&editor);
        editor.execute(resize(edited)).unwrap();
        let changed = prepare(&editor);
        for block in [1, 128] {
            let mut old = Playback::try_from_prepared_with_session(Arc::clone(&initial)).unwrap();
            old.apply(PlaybackCommand::Play);
            old.render(&mut [[0.0; 2]; 64]).unwrap();
            let mut audition =
                Playback::try_from_prepared_with_session(Arc::clone(&initial)).unwrap();
            audition.arm_browser_audition(
                track,
                start,
                BrowserAuditionTiming {
                    output_identity: 7,
                    grid: ResolvedInputGrid::off(),
                    transport_epoch: 1,
                },
            );
            audition.bind_browser_audition_transport(7, 1);
            audition
                .try_inherit_runtime_in_control_context(&mut old, Some(1), Some(1))
                .unwrap();
            audition
                .render(&mut vec![[0.0; 2]; elapsed as usize])
                .unwrap();
            let mut trimmed =
                Playback::try_from_prepared_with_session(Arc::clone(&changed)).unwrap();
            trimmed
                .try_inherit_runtime_in_control_context(&mut audition, Some(1), Some(1))
                .unwrap();
            let mut output = vec![[0.0; 2]; 700];
            for chunk in output.chunks_mut(block) {
                trimmed.render(chunk).unwrap();
            }
            for (i, sample) in output.iter().enumerate() {
                let frame = 64 + elapsed + i as u64;
                let live = elapsed < original && frame < 64 + edited;
                // If the original monitor finished within this authored occurrence,
                // that occurrence stays suppressed until it ends, even after extension.
                let authored = start >= 64 + edited && (start..start + edited).contains(&frame);
                assert_eq!(
                    *sample,
                    if live || authored { signal } else { [0.0; 2] },
                    "frame {frame}, gate {original} -> {edited}, block {block}"
                );
            }
        }
    }
}

#[test]
fn rapid_triggers_on_distinct_tracks_suppress_only_the_monitored_occurrences() {
    let mut editor = Editor::new(hex_project::Project::new(44_100).unwrap(), 8).unwrap();
    let table = Arc::new(SineTable::new());
    let mut media = BTreeMap::new();
    let prepare = |editor: &Editor, media: &BTreeMap<_, _>| {
        let revision =
            PreparedRevision::prepare(editor.project(), media, Arc::clone(&table), None).unwrap();
        Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap()
    };
    let import = |editor: &mut Editor, media: &mut BTreeMap<_, _>, start, level| {
        let Created::Imported { asset, track, .. } = editor
            .execute(Command::ImportPreparedAudioTrackAt {
                name: format!("sample {start}"),
                before_track: editor.project().tracks().first().map(|track| track.id()),
                start,
                path: format!("{start}.wav").into(),
                source_sample_rate: 44_100,
                source_frames: 1024,
                playback_frames: 1024,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            })
            .unwrap()
        else {
            panic!("expected import");
        };
        media.insert(asset, Audio::new(44_100, vec![[level; 2]; 1024]).unwrap());
        track
    };
    let backing = 0.03125;
    import(&mut editor, &mut media, 0, backing);
    editor
        .execute(Command::SetLoopRegion {
            start: 0,
            end: 512,
            enabled: true,
        })
        .unwrap();
    let mut old = prepare(&editor, &media);
    old.apply(PlaybackCommand::Play);
    old.render(&mut [[0.0; 2]; 64]).unwrap();
    for (start, level) in [(64, 0.125), (96, 0.25), (128, 0.5), (160, 0.0625)] {
        let track = import(&mut editor, &mut media, start, level);
        let mut next = prepare(&editor, &media);
        next.arm_browser_audition(
            track,
            start,
            BrowserAuditionTiming {
                output_identity: 7,
                grid: ResolvedInputGrid::off(),
                transport_epoch: 1,
            },
        );
        next.bind_browser_audition_transport(7, 1);
        next.try_inherit_runtime_in_control_context(&mut old, Some(1), Some(1))
            .unwrap();
        let mut pcm = [[0.0; 2]; 32];
        next.render(&mut pcm).unwrap();
        assert!(
            pcm.iter().all(|sample| *sample == [level + backing; 2]),
            "trigger at {start}, first frame {:?}",
            pcm[0]
        );
        old = next;
    }
    // A replacement at the same authored position can sound immediately.
    let first = editor
        .project()
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .find(|clip| clip.start() == 64)
        .unwrap()
        .asset();
    media.insert(
        first,
        Audio::new(44_100, vec![[0.015625; 2]; 1024]).unwrap(),
    );
    let mut replaced = prepare(&editor, &media);
    replaced
        .try_inherit_runtime_in_control_context(&mut old, Some(1), Some(1))
        .unwrap();
    let mut immediate = [[0.0; 2]; 8];
    replaced.render(&mut immediate).unwrap();
    assert_eq!(immediate, [[backing + 0.015625 + 0.0625; 2]; 8]);

    // After wrap, the earlier authored clips are eligible on the new pass.
    let mut across_wrap = [[0.0; 2]; 528];
    replaced.render(&mut across_wrap).unwrap();
    assert_eq!(across_wrap[520], [0.828125 + backing; 2]);
    replaced.apply(PlaybackCommand::Seek(200));
    let mut pcm = [[0.0; 2]; 64];
    replaced.render(&mut pcm).unwrap();
    assert_eq!(pcm, [[0.828125 + backing; 2]; 64]);
}
