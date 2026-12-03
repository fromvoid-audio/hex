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
                    grid: ResolvedInputGrid::off(),
                    transport_epoch: 1,
                },
            );
            audition.bind_browser_audition_transport(1);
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
