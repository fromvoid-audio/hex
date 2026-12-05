use super::*;
use crate::StreamedSourceMetadata;
use hex_project::{Command, Created, Editor, Project as CanonicalProject, WarpResampler};
use std::{collections::BTreeMap, sync::Arc};

#[test]
fn long_pitch_uses_its_own_pages_without_changing_the_raw_clip() {
    const FRAMES: u64 = 20_000_000;
    let mut editor = Editor::new(CanonicalProject::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "long".into(),
            path: "long.wav".into(),
            sample_rate: 48_000,
            frames: FRAMES,
        }))
        .unwrap()
    else {
        panic!("audio fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let Created::Clip(pitched_clip) = editor
        .execute(Command::from(hex_project::ClipCommand::DuplicateClip(clip)))
        .unwrap()
    else {
        panic!("duplicate fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip: pitched_clip,
            cents: 700,
        }))
        .unwrap();
    let raw = Arc::new(
        StreamedSourceMetadata::new(
            crate::StreamSourceKey::new(7, asset),
            48_000,
            48_000,
            FRAMES,
            FRAMES,
            hex_project::IDENTITY_CONVERSION,
            [7; 32],
        )
        .unwrap(),
    );
    let derived = Arc::new(raw.with_plain_pitch(700, WarpResampler::V2).unwrap());
    let sources = BTreeMap::from([(asset, PreparedAudioSource::Streamed(Arc::clone(&raw)))]);
    assert!(project_with_prepared_audio_sources(editor.project(), &sources, 7).is_err());
    assert!(
        project_with_prepared_pitch_sources(editor.project(), &sources, &BTreeMap::new(), 7)
            .is_err()
    );
    let other = StreamedSourceMetadata::new(
        raw.key(),
        48_000,
        48_000,
        FRAMES,
        FRAMES,
        hex_project::IDENTITY_CONVERSION,
        [8; 32],
    )
    .unwrap()
    .with_plain_pitch(700, WarpResampler::V2)
    .unwrap();
    let wrong = BTreeMap::from([(derived.key(), Arc::new(other))]);
    assert!(project_with_prepared_pitch_sources(editor.project(), &sources, &wrong, 7).is_err());
    let catalog = BTreeMap::from([(derived.key(), Arc::clone(&derived))]);
    let project =
        project_with_prepared_pitch_sources(editor.project(), &sources, &catalog, 7).unwrap();
    struct Pages {
        raw: crate::StreamSourceKey,
        pitched: crate::StreamSourceKey,
        frames: [[f32; 2]; crate::STREAM_PAGE_FRAMES],
    }
    impl crate::MediaPages for Pages {
        fn page(
            &mut self,
            key: crate::StreamSourceKey,
            page_index: u64,
        ) -> Option<crate::BorrowedMediaPage<'_>> {
            let value = if key == self.raw {
                0.25
            } else if key == self.pitched {
                0.75
            } else {
                return None;
            };
            self.frames.fill([value; 2]);
            Some(crate::BorrowedMediaPage {
                page_index,
                frames: &self.frames,
            })
        }
        fn request_page(&mut self, _: crate::StreamSourceKey, _: u64) {
            panic!("pages are available")
        }
    }
    let mut pages = Pages {
        raw: raw.key(),
        pitched: derived.key(),
        frames: [[0.0; 2]; crate::STREAM_PAGE_FRAMES],
    };
    let mut renderer = crate::Renderer::new(&project);
    renderer.play();
    let mut output = [[0.0; 2]; 128];
    renderer.render_with_pages(&mut output, &mut pages).unwrap();
    assert!(output.iter().all(|frame| *frame == [0.25; 2]));
    renderer.seek(FRAMES);
    renderer.render_with_pages(&mut output, &mut pages).unwrap();
    assert!(output.iter().all(|frame| *frame == [0.75; 2]));
}

#[test]
fn raw_asset_compilation_refuses_derived_pitch_pages() {
    const FRAMES: u64 = 20_000_000;
    let mut editor = Editor::new(CanonicalProject::new(48_000).unwrap(), 4).unwrap();
    let Created::Imported { asset, clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "plain".into(),
            path: "plain.wav".into(),
            sample_rate: 48_000,
            frames: FRAMES,
        }))
        .unwrap()
    else {
        panic!("audio fixture")
    };
    let raw = StreamedSourceMetadata::new(
        crate::StreamSourceKey::new(7, asset),
        48_000,
        48_000,
        FRAMES,
        FRAMES,
        hex_project::IDENTITY_CONVERSION,
        [7; 32],
    )
    .unwrap();
    let pitched = raw.with_plain_pitch(700, WarpResampler::V2).unwrap();
    let raw_sources = BTreeMap::from([(asset, PreparedAudioSource::Streamed(Arc::new(raw)))]);
    let pitched_sources =
        BTreeMap::from([(asset, PreparedAudioSource::Streamed(Arc::new(pitched)))]);
    let check_sources = |project: &CanonicalProject| {
        let compiled = project_with_prepared_audio_sources(project, &raw_sources, 7).unwrap();
        assert!(compiled.contains_streamed_sources());
        assert!(
            project_with_prepared_audio_sources(project, &pitched_sources, 7).is_err(),
            "a raw clip must never consume pitched pages"
        );
    };
    check_sources(editor.project());
    let settings = editor
        .project()
        .audio_warp_settings_for_enable(clip)
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: None,
        }))
        .unwrap();
    check_sources(editor.project());
}
