use super::*;
use hex_devices::SineTable;
use hex_engine::Audio;
use hex_lattice::{NativeDeviceDefinition, NativeDeviceRegistry, NativeInstrumentRegistry};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{Command, Created, Editor, Project};
use std::collections::BTreeMap;

use crate::latency_fixture;

#[test]
fn foreign_bounce_requires_completed_provider_before_wav_publication() {
    struct Provider {
        frames: usize,
        wanted: usize,
        block: usize,
        fail_finish: bool,
    }
    impl ForeignBounceRenderer for Provider {
        fn max_block_frames(&self) -> usize {
            self.block
        }
        fn render_block(
            &mut self,
            _: &mut SessionPlayback,
            output: &mut [hex_engine::Frame],
            _: Option<&mut dyn hex_engine::MediaPages>,
            _: &ExportControl,
        ) -> Result<(), ExportError> {
            assert!(output.len() <= self.block);
            if self.frames >= 12 {
                assert_eq!(output.len(), self.block.min(12 + self.wanted - self.frames));
            }
            for frame in output {
                self.frames += 1;
                *frame = [self.frames as f32 / 32.0, 0.0];
            }
            Ok(())
        }
        fn finish(&mut self, _: &ExportControl) -> Result<(), ExportError> {
            assert_eq!(self.frames, 5 + 7 + self.wanted);
            if self.fail_finish {
                Err(ExportError::Invalid("foreign provider failed"))
            } else {
                Ok(())
            }
        }
    }
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "source".into(),
                path: "memory.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 64,
                playback_frames: 64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import")
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: latency_fixture::Definition.default_state().unwrap(),
        }))
        .unwrap();
    let definitions: [&dyn NativeDeviceDefinition; 1] = [&latency_fixture::Definition];
    let effects = NativeDeviceRegistry::new(&definitions).unwrap();
    let instruments = NativeInstrumentRegistry::new(&[]).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_test_registries(
            editor.project(),
            &BTreeMap::from([(asset, Audio::new(48_000, vec![[0.0; 2]; 64]).unwrap())]),
            Arc::new(SineTable::new()),
            None,
            &effects,
            &instruments,
        )
        .unwrap(),
    );
    let directory = crate::test_temp::TempDir::new("hex-foreign-bounce");
    for (wanted, block) in [(19, 8), (8203, 127)] {
        let path = directory.join(format!("bounce-{wanted}.wav"));
        for fail_finish in [true, false] {
            let report = render_arrangement_bounce_with_foreign(
                BounceSpec {
                    path: &path,
                    revision: Arc::clone(&revision),
                    resources: None,
                    start: 5,
                    frames: wanted as u64,
                    include_tails: false,
                    control: &ExportControl::default(),
                },
                None,
                &mut Provider {
                    frames: 0,
                    wanted,
                    block,
                    fail_finish,
                },
            );
            if fail_finish {
                assert!(
                    matches!(report, Err(ExportError::Invalid("foreign provider failed"))),
                    "wanted={wanted} result={report:?}"
                );
                assert!(!path.exists());
            } else {
                assert_eq!(report.unwrap().frames, wanted as u64);
                let wav = std::fs::read(&path).unwrap();
                let samples: Vec<_> = wav[crate::FLOAT32_WAV_HEADER_BYTES as usize..]
                    .chunks_exact(8)
                    .map(|frame| f32::from_le_bytes(frame[..4].try_into().unwrap()))
                    .collect();
                assert_eq!(
                    samples,
                    (13..=12 + wanted)
                        .map(|n| n as f32 / 32.0)
                        .collect::<Vec<_>>()
                );
            }
        }
    }
    struct Partial {
        calls: usize,
        missing: usize,
    }
    impl ForeignBounceRenderer for Partial {
        fn max_block_frames(&self) -> usize {
            8
        }
        fn render_block(
            &mut self,
            _: &mut SessionPlayback,
            output: &mut [hex_engine::Frame],
            _: Option<&mut dyn hex_engine::MediaPages>,
            _: &ExportControl,
        ) -> Result<(), ExportError> {
            self.calls += 1;
            if self.calls == self.missing {
                if self.calls > 1 {
                    for frame in output {
                        frame[0] = 0.25;
                    }
                }
            } else {
                output.fill([0.5; 2]);
            }
            Ok(())
        }
        fn finish(&mut self, _: &ExportControl) -> Result<(), ExportError> {
            panic!("an incomplete render must abort before publication")
        }
    }
    let partial = directory.join("partial.wav");
    for missing in [1, 4] {
        let mut provider = Partial { calls: 0, missing };
        let report = render_arrangement_bounce_with_foreign(
            BounceSpec {
                path: &partial,
                revision: Arc::clone(&revision),
                resources: None,
                start: 5,
                frames: 19,
                include_tails: false,
                control: &ExportControl::default(),
            },
            None,
            &mut provider,
        );
        assert!(matches!(
            report,
            Err(ExportError::Invalid(
                "incomplete or non-finite foreign render block"
            ))
        ));
        assert_eq!(provider.calls, missing);
        assert!(!partial.exists());
    }
    let path = directory.join("existing.wav");
    std::fs::write(&path, b"keep").unwrap();
    for include_tails in [false, true] {
        let mut provider = Provider {
            frames: 0,
            wanted: 19,
            block: 8,
            fail_finish: false,
        };
        let report = render_arrangement_bounce_with_foreign(
            BounceSpec {
                path: &path,
                revision: Arc::clone(&revision),
                resources: None,
                start: 5,
                frames: 19,
                include_tails,
                control: &ExportControl::default(),
            },
            None,
            &mut provider,
        );
        assert!(
            matches!(report,Err(ExportError::Io {source,..}) if source.kind()==std::io::ErrorKind::AlreadyExists)
        );
        assert_eq!(provider.frames, 0);
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
    }
}

#[test]
fn latent_bounce_matches_reference_across_render_partitions() {
    let directory = crate::test_temp::TempDir::new("hex-bounce-partitions");
    let samples: Vec<_> = (0..557)
        .map(|frame| {
            let value = ((frame % 41) as f32 - 20.0) / 64.0;
            [value, -value]
        })
        .collect();
    let definitions: [&dyn NativeDeviceDefinition; 2] = [
        &latency_fixture::Definition,
        &hex_lattice::conformance::owned_delay::DEFINITION,
    ];
    let effects = NativeDeviceRegistry::new(&definitions).unwrap();
    let instruments = NativeInstrumentRegistry::new(&[]).unwrap();
    let mut revisions = Vec::new();
    for device_count in [0, 1, 40] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 128).unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "source".into(),
                    path: "memory.wav".into(),
                    source_sample_rate: 48_000,
                    source_frames: 557,
                    playback_frames: 557,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("import")
        };
        for _ in 0..device_count {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: latency_fixture::Definition.default_state().unwrap(),
                }))
                .unwrap();
        }
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_lattice::conformance::owned_delay::state(37).unwrap(),
            }))
            .unwrap();
        let media = BTreeMap::from([(asset, Audio::new(48_000, samples.clone()).unwrap())]);
        let revision = PreparedRevision::prepare_with_test_registries(
            editor.project(),
            &media,
            Arc::new(SineTable::new()),
            None,
            &effects,
            &instruments,
        )
        .unwrap();
        assert_eq!(
            revision.arrangement().main_latency_frames(),
            device_count * 7
        );
        revisions.push(Arc::new(revision));
    }
    for block in [16, 127, 256] {
        for (start, frames, tails) in [(29, 310, false), (28, 8203, false), (0, 557, true)] {
            let mut reference = None;
            for (index, revision) in revisions.iter().enumerate() {
                let path = directory.join(format!("{block}-{start}-{tails}-{index}.wav"));
                let report = render_arrangement_bounce_partitioned(
                    BounceSpec {
                        path: &path,
                        revision: Arc::clone(revision),
                        resources: None,
                        start,
                        frames,
                        include_tails: tails,
                        control: &ExportControl::default(),
                    },
                    RenderInputs {
                        pages: None,
                        foreign: None,
                    },
                    block,
                )
                .unwrap();
                if tails {
                    assert!(report.frames >= 594, "the musical tail must survive");
                } else {
                    assert_eq!(report.frames, frames);
                }
                let bytes = std::fs::read(path).unwrap();
                let actual: Vec<_> = bytes[FLOAT32_WAV_HEADER_BYTES as usize..]
                    .chunks_exact(4)
                    .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
                    .collect();
                if let Some((expected_frames, expected)) = &reference {
                    assert_eq!(
                        report.frames, *expected_frames,
                        "block={block}, devices={index}, tails={tails}"
                    );
                    assert_eq!(
                        &actual, expected,
                        "block={block}, devices={index}, tails={tails}"
                    );
                } else {
                    reference = Some((report.frames, actual));
                }
            }
        }
    }
}

#[test]
fn unbounded_foreign_tail_exits_after_sustained_silence_and_preserves_delayed_echo() {
    let rate = 8_000_u32;
    let span = 256_u64;
    let mut editor = Editor::new(Project::new(rate).unwrap(), 4).unwrap();
    let Created::Imported { asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "source".into(),
                path: "memory.wav".into(),
                source_sample_rate: rate,
                source_frames: span,
                playback_frames: span,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import");
    };
    let revision = Arc::new(
        PreparedRevision::prepare_with_test_registries(
            editor.project(),
            &BTreeMap::from([(
                asset,
                Audio::new(rate, vec![[0.25; 2]; span as usize]).unwrap(),
            )]),
            Arc::new(SineTable::new()),
            None,
            &NativeDeviceRegistry::new(&[]).unwrap(),
            &NativeInstrumentRegistry::new(&[]).unwrap(),
        )
        .unwrap(),
    );
    let directory = crate::test_temp::TempDir::new("hex-unbounded-foreign-tail");

    // Case 1: 200-frame audible tail then silence -> stops ~1s after tail instead of 30s cap.
    struct TailProvider {
        cursor: u64,
        audible_ranges: Vec<std::ops::Range<u64>>,
    }
    impl ForeignBounceRenderer for TailProvider {
        fn max_block_frames(&self) -> usize {
            256
        }
        fn has_unbounded_tail(&self) -> bool {
            true
        }
        fn render_block(
            &mut self,
            _: &mut SessionPlayback,
            output: &mut [hex_engine::Frame],
            _: Option<&mut dyn hex_engine::MediaPages>,
            _: &ExportControl,
        ) -> Result<(), ExportError> {
            for frame in output {
                let active = self.audible_ranges.iter().any(|r| r.contains(&self.cursor));
                *frame = if active { [0.5, -0.5] } else { [0.0, 0.0] };
                self.cursor += 1;
            }
            Ok(())
        }
        fn finish(&mut self, _: &ExportControl) -> Result<(), ExportError> {
            Ok(())
        }
    }

    let mut short_tail = TailProvider {
        cursor: 0,
        audible_ranges: std::iter::once(0..span + 200).collect(),
    };
    let short_path = directory.join("short-tail.wav");
    let short_report = render_arrangement_bounce_with_foreign(
        BounceSpec {
            path: &short_path,
            revision: Arc::clone(&revision),
            resources: None,
            start: 0,
            frames: span,
            include_tails: true,
            control: &ExportControl::default(),
        },
        None,
        &mut short_tail,
    )
    .unwrap();
    // 1s silence hold at 8 kHz = 8000 frames; 30s cap would be 240,256 frames.
    assert!(
        short_tail.cursor < span + 200 + u64::from(rate) * 2,
        "unbounded tail rendered too many silent frames: {}",
        short_tail.cursor
    );
    let expected_padding = u64::from(rate.div_ceil(20));
    assert_eq!(short_report.frames, span + 200 + expected_padding);

    // Case 2: 0.5s silent gap followed by a delayed echo -> gap < 1s must not stop early.
    let echo_start = span + u64::from(rate) / 2;
    let echo_end = echo_start + 128;
    let mut delayed_echo = TailProvider {
        cursor: 0,
        audible_ranges: vec![0..span, echo_start..echo_end],
    };
    let echo_path = directory.join("delayed-echo.wav");
    let echo_report = render_arrangement_bounce_with_foreign(
        BounceSpec {
            path: &echo_path,
            revision: Arc::clone(&revision),
            resources: None,
            start: 0,
            frames: span,
            include_tails: true,
            control: &ExportControl::default(),
        },
        None,
        &mut delayed_echo,
    )
    .unwrap();
    assert_eq!(echo_report.frames, echo_end + expected_padding);
    assert!(
        delayed_echo.cursor < echo_end + u64::from(rate) * 2,
        "delayed echo rendered too many trailing silent frames: {}",
        delayed_echo.cursor
    );
}
