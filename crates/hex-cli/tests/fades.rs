//! Saved metadata, media resolution, compilation and WAV publication together.
mod common;

use common::TestTempDir;
use hex_project::{Command, Created, Editor, Project};
use std::{fs, process::Command as ProcessCommand};

struct Fixture(TestTempDir);
impl Fixture {
    fn new(frames: u32) -> Self {
        let path = TestTempDir::new("hex-cli-fades");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + frames * 2).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&48_000_u32.to_le_bytes());
        wav.extend_from_slice(&96_000_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(frames * 2).to_le_bytes());
        for _ in 0..frames {
            wav.extend_from_slice(&8_192_i16.to_le_bytes());
        }
        fs::write(path.join("Original-MiXeD.WAV"), wav).expect("write own quarter-scale PCM");
        Self(path)
    }

    fn editor(&self, frames: u64) -> (Editor, hex_project::ClipId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "original".into(),
                path: "Original-MiXeD.WAV".into(),
                sample_rate: 48_000,
                frames,
            }))
            .unwrap()
        else {
            panic!("import creates clip");
        };
        (editor, clip)
    }

    fn render(&self, project: &Project, stem: &str) -> Vec<u8> {
        let metadata = format!("{stem}.hex");
        let output = format!("{stem}.wav");
        hex_storage::save_new(self.0.join(&metadata), project).unwrap();
        assert_eq!(hex_storage::load(self.0.join(&metadata)).unwrap(), *project);
        let result = ProcessCommand::new(env!("CARGO_BIN_EXE_hex-cli"))
            .current_dir(self.0.path())
            .args(["render-project", &metadata, &output])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        fs::read(self.0.join(output)).unwrap()
    }
}

fn assert_stereo_pcm(wav: &[u8], expected: &[i16]) {
    // PCM16 export applies ±1 LSB TPDF dither; digital silence stays exact.
    assert_stereo_pcm_within(wav, expected, 1);
}

fn assert_stereo_pcm_within(wav: &[u8], expected: &[i16], tolerance: i32) {
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[36..40], b"data");
    assert_eq!(wav.len(), 44 + expected.len() * 4);
    for (frame, value) in wav[44..].chunks_exact(4).zip(expected) {
        for actual in [
            i16::from_le_bytes([frame[0], frame[1]]),
            i16::from_le_bytes([frame[2], frame[3]]),
        ] {
            assert!(
                (i32::from(actual) - i32::from(*value)).abs() <= tolerance,
                "{actual} not within {tolerance} lsb of {value}"
            );
        }
    }
}

#[test]
fn saved_exports_keep_fades_through_recursive_splits_and_history() {
    for shaped in [false, true] {
        let fixture = Fixture::new(13);
        let (mut editor, clip) = fixture.editor(13);
        if shaped {
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::SetClipFadeEnvelope {
                        clip,
                        fade: hex_project::ClipFade::new(13, 0, 5, 5)
                            .unwrap()
                            .with_shape(1, 1, 500, -500)
                            .unwrap(),
                    },
                ))
                .unwrap();
        } else {
            editor
                .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                    clip,
                    fade_in: 5,
                    fade_out: 5,
                }))
                .unwrap();
        }
        let original = fixture.render(editor.project(), "faded");
        let expected: &[i16] = if shaped {
            &[
                0, 0, 820, 2050, 4099, 8192, 8192, 8192, 7372, 6142, 4093, 0, 0,
            ]
        } else {
            &[
                0, 2048, 4096, 6144, 8192, 8192, 8192, 8192, 8192, 6144, 4096, 2048, 0,
            ]
        };
        assert_stereo_pcm(&original, expected);
        let Created::Clip(right) = editor
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip,
                frame: 2,
            }))
            .unwrap()
        else {
            panic!("split creates right clip");
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip,
                frame: 1,
            }))
            .unwrap();
        let Created::Clip(tail) = editor
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip: right,
                frame: 10,
            }))
            .unwrap()
        else {
            panic!("split creates tail");
        };
        // Every cut lands in a ramp, and each part keeps its share of it. Stored
        // shapes have a resolution of a thousandth: straight ramps stay within
        // that, refitted curves within 2% of full level.
        let tolerance = if shaped { 164 } else { 9 };
        // A split also removes the silent endpoints older projects can hold,
        // so those ramps start at the clip's corners.
        let expected_split: &[i16] = if shaped {
            &[
                0, 820, 2050, 4099, 8192, 8192, 8192, 8192, 8192, 7372, 6142, 4093, 0,
            ]
        } else {
            expected
        };
        let three_frame_tail = fixture.render(editor.project(), "three-frame-tail");
        assert_stereo_pcm_within(&three_frame_tail, expected_split, tolerance);

        editor
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip: tail,
                frame: 11,
            }))
            .unwrap();
        let two_frame_tail = fixture.render(editor.project(), "split");
        assert_stereo_pcm_within(&two_frame_tail, expected_split, tolerance);
        assert!(editor.try_undo().unwrap());
        assert_eq!(fixture.render(editor.project(), "undo"), three_frame_tail);
        assert!(editor.try_redo().unwrap());
        assert_eq!(fixture.render(editor.project(), "redo"), two_frame_tail);
    }
}

#[test]
fn overlapping_saved_ramps_multiply_and_reset_restores_neutral_pcm() {
    let fixture = Fixture::new(5);
    let (mut editor, clip) = fixture.editor(5);
    let neutral = fixture.render(editor.project(), "neutral");
    assert_stereo_pcm(&neutral, &[8192; 5]);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 5,
            fade_out: 5,
        }))
        .unwrap();
    assert_stereo_pcm(
        &fixture.render(editor.project(), "overlap"),
        &[0, 1536, 2048, 1536, 0],
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    assert_eq!(fixture.render(editor.project(), "reset"), neutral);
}

#[test]
fn endpoint_only_fades_save_prepare_and_export_silence() {
    for (start, end) in [(3, 0), (0, 4), (3, 4)] {
        let fixture = Fixture::new(13);
        let (mut editor, clip) = fixture.editor(13);
        editor
            .execute(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope {
                    clip,
                    fade: hex_project::ClipFade::new(13, 0, 0, 0)
                        .unwrap()
                        .with_shape(start, end, 500, -500)
                        .unwrap(),
                },
            ))
            .unwrap();
        let mut expected = [8192_i16; 13];
        expected[..start as usize].fill(0);
        expected[13 - end as usize..].fill(0);
        let bytes = fixture.render(editor.project(), "endpoint-only");
        assert_stereo_pcm(&bytes, &expected);
    }
}

#[test]
fn lower_fade_resize_save_reopen_exports_the_resized_boundary_and_one_step_history() {
    let fixture = Fixture::new(13);
    let (mut editor, clip) = fixture.editor(13);
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 6,
            fade_out: 5,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipFadeEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 2,
        }))
        .unwrap();
    let left = fixture.render(editor.project(), "left");
    assert_stereo_pcm(
        &left,
        &[
            0, 0, 0, 2731, 5461, 8192, 8192, 8192, 8192, 6144, 4096, 2048, 0,
        ],
    );
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipFadeEdge {
            clip,
            edge: hex_project::TrimEdge::Right,
            frame: 11,
        }))
        .unwrap();
    let resized = fixture.render(editor.project(), "both");
    assert_stereo_pcm(
        &resized,
        &[0, 0, 0, 2731, 5461, 8192, 8192, 8192, 8192, 4096, 0],
    );
    assert!(editor.try_undo().unwrap());
    assert_eq!(fixture.render(editor.project(), "undo-resize"), left);
    assert!(editor.try_redo().unwrap());
    assert_eq!(fixture.render(editor.project(), "redo-resize"), resized);
}
