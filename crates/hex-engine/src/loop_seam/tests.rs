use crate::playback::{Playback, PlaybackAction, PlaybackCommand};
use crate::{
    Audio, AudioSourceContext, BorrowedMediaPage, Frame, MediaPages, PreparedRevision,
    STREAM_PAGE_FRAMES, SineTable, StreamSourceKey, StreamedSourceMetadata,
    compile::PreparedAudioSource,
};
use hex_project::{AssetId, Command, Created, Editor, Project};
use std::{collections::BTreeMap, sync::Arc};

const RATE: u32 = 48_000;
const F: usize = 128;
const CLIP: usize = 12_000;
/// An arbitrary, block-unaligned loop inside the clip.
const LOOP_START: u64 = 2_345;
const LOOP_END: u64 = 8_901;
/// Where the DC content starts or stops inside the loop.
const EDGE: usize = 5_000;

/// One audio track with a clip at frame zero, looped over `region` if any.
fn project(region: Option<(u64, u64)>) -> (Project, AssetId) {
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 8).unwrap();
    let Created::Imported { asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "source.wav".into(),
            sample_rate: RATE,
            frames: CLIP as u64,
        }))
        .unwrap()
    else {
        panic!("import result");
    };
    if let Some((start, end)) = region {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start,
                end,
                enabled: true,
            }))
            .unwrap();
    }
    (editor.project().clone(), asset)
}

/// DC that stops (`dc_first`) or starts at `EDGE`, inside the loop, so every
/// wrap jumps from silence to full scale (`dc_first`) or back.
fn stepped_dc(dc_first: bool) -> Vec<Frame> {
    (0..CLIP)
        .map(|frame| {
            if (frame < EDGE) == dc_first {
                [1.0, -1.0]
            } else {
                [0.0, 0.0]
            }
        })
        .collect()
}

fn resident(project: &Project, asset: AssetId, samples: &[Frame]) -> Playback {
    let media = BTreeMap::from([(asset, Audio::new(RATE, samples.to_vec()).unwrap())]);
    let revision =
        PreparedRevision::prepare(project, &media, Arc::new(SineTable::new()), None).unwrap();
    Playback::from_prepared(Arc::new(revision))
}

fn streamed(project: &Project, asset: AssetId) -> Playback {
    let key = StreamSourceKey::new(31, asset);
    let metadata = StreamedSourceMetadata::new(
        key,
        RATE,
        RATE,
        CLIP as u64,
        CLIP as u64,
        hex_project::IDENTITY_CONVERSION,
        [31; 32],
    )
    .unwrap();
    let sources = BTreeMap::from([(asset, PreparedAudioSource::Streamed(Arc::new(metadata)))]);
    let revision = PreparedRevision::prepare_with_prepared_audio_sources(
        project,
        &sources,
        31,
        Arc::new(SineTable::new()),
        None,
    )
    .unwrap();
    Playback::from_prepared(Arc::new(revision))
}

/// Every page of one streamed source, always installed.
struct Pages<'a> {
    key: StreamSourceKey,
    samples: &'a [Frame],
}

impl MediaPages for Pages<'_> {
    fn page(&mut self, key: StreamSourceKey, index: u64) -> Option<BorrowedMediaPage<'_>> {
        let start = usize::try_from(index)
            .ok()?
            .checked_mul(STREAM_PAGE_FRAMES)?;
        (key == self.key && start < self.samples.len()).then(|| BorrowedMediaPage {
            page_index: index,
            frames: &self.samples[start..(start + STREAM_PAGE_FRAMES).min(self.samples.len())],
        })
    }

    fn request_page(&mut self, _: StreamSourceKey, _: u64) {}
}

/// Play and render `frames` in blocks of `block`.
fn play(
    playback: &mut Playback,
    block: usize,
    frames: usize,
    mut pages: Option<&mut Pages<'_>>,
) -> Vec<Frame> {
    playback
        .try_apply_declicked_action(PlaybackAction::Transport(PlaybackCommand::Play))
        .unwrap();
    let mut output = vec![[0.0; 2]; frames];
    for chunk in output.chunks_mut(block) {
        match pages.as_deref_mut() {
            Some(pages) => playback.render_with_pages(chunk, pages).unwrap(),
            None => playback.render(chunk).unwrap(),
        }
    }
    output
}

#[test]
fn loop_end_fades_without_softening_the_next_attack() {
    let (looped, asset) = project(Some((LOOP_START, LOOP_END)));
    let samples = vec![[1.0, -1.0]; CLIP];
    let total = LOOP_END as usize + 64;
    let output = play(&mut resident(&looped, asset, &samples), 256, total, None);
    assert_eq!(output[LOOP_END as usize - 1], [0.0, 0.0]);
    assert_eq!(output[LOOP_END as usize], samples[LOOP_START as usize]);
    let mut pages = Pages {
        key: StreamSourceKey::new(31, asset),
        samples: &samples,
    };
    assert_eq!(
        play(&mut streamed(&looped, asset), 64, total, Some(&mut pages)),
        output
    );
}

#[test]
fn wrapped_audio_matches_the_authored_loop_at_every_block_size() {
    let (looped, asset) = project(Some((LOOP_START, LOOP_END)));
    let samples = stepped_dc(true);
    let length = (LOOP_END - LOOP_START) as usize;
    let total = LOOP_END as usize + length * 2;
    for block in [64, 256, 512] {
        let output = play(&mut resident(&looped, asset, &samples), block, total, None);
        let first = &output[LOOP_START as usize..LOOP_END as usize];
        assert!(first == &samples[LOOP_START as usize..LOOP_END as usize]);
        for pass in 0..2 {
            let start = LOOP_END as usize + pass * length;
            assert!(
                output[start..start + length] == *first,
                "block {block}, pass {pass}"
            );
        }
        let mut pages = Pages {
            key: StreamSourceKey::new(31, asset),
            samples: &samples,
        };
        assert_eq!(
            play(
                &mut streamed(&looped, asset),
                block,
                total,
                Some(&mut pages)
            ),
            output
        );
    }
}

#[test]
fn continuous_material_only_changes_in_the_short_end_envelope() {
    const PERIOD: usize = 600;
    let (looped, asset) = project(Some((2_400, 8_400)));
    let period: Vec<Frame> = (0..PERIOD)
        .map(|i| {
            let value = (i as f32 * std::f32::consts::TAU / PERIOD as f32).sin() * 0.5;
            [value, -value]
        })
        .collect();
    let samples: Vec<Frame> = (0..CLIP).map(|i| period[i % PERIOD]).collect();
    let frames = 8_400 + 2 * 6_000;
    for block in [1, 64, 512] {
        let output = play(&mut resident(&looped, asset, &samples), block, frames, None);
        for (i, sample) in output.iter().enumerate() {
            let position = if i < 8_400 {
                i
            } else {
                2_400 + (i - 8_400) % 6_000
            };
            let distance = 8_400 - position;
            let gain = if distance <= 128 {
                (distance - 1) as f32 / 127.0
            } else {
                1.0
            };
            let expected = [samples[position][0] * gain, samples[position][1] * gain];
            assert!(
                (sample[0] - expected[0]).abs() < 1e-6 && (sample[1] - expected[1]).abs() < 1e-6,
                "frame {i}, block {block}"
            );
        }
    }
}

#[test]
fn short_loops_keep_their_start_and_end_without_block_dependence() {
    for length in [1, 2, 3, 64, 128, 129, 256] {
        let start = 2_400;
        let end = start + length;
        let (looped, asset) = project(Some((start, end)));
        let samples = vec![[1.0, -1.0]; CLIP];
        let frames = end as usize + length as usize * 3;
        let reference = play(&mut resident(&looped, asset, &samples), 1, frames, None);
        for wrap in (end as usize..frames).step_by(length as usize) {
            assert_eq!(reference[wrap], [1.0, -1.0], "length {length}");
            if length > 1 {
                assert_eq!(reference[wrap - 1], [0.0, 0.0], "length {length}");
            }
        }
        for block in [64, 512] {
            assert_eq!(
                play(&mut resident(&looped, asset, &samples), block, frames, None),
                reference
            );
            let mut pages = Pages {
                key: StreamSourceKey::new(31, asset),
                samples: &samples,
            };
            assert_eq!(
                play(
                    &mut streamed(&looped, asset),
                    block,
                    frames,
                    Some(&mut pages)
                ),
                reference
            );
        }
    }
}

#[test]
fn loop_off_output_is_the_unchanged_clip() {
    let (linear, asset) = project(None);
    for dc_first in [true, false] {
        let samples = stepped_dc(dc_first);
        for block in [1, 64, 512] {
            let output = play(
                &mut resident(&linear, asset, &samples),
                block,
                CLIP + 512,
                None,
            );
            assert_eq!(output[..CLIP], samples[..], "dc_first {dc_first}: {block}");
            assert!(output[CLIP..].iter().all(|frame| *frame == [0.0, 0.0]));
        }
    }
}

#[test]
fn the_first_pass_keeps_its_transient() {
    let (looped, asset) = project(Some((LOOP_START, LOOP_END)));
    let samples = stepped_dc(true);
    let mut playback = resident(&looped, asset, &samples);
    // Immediate Play (no transport resume fade) from the loop start.
    playback.apply(PlaybackCommand::PlayFrom(LOOP_START));
    let mut output = [[0.0; 2]; F];
    playback.render(&mut output).unwrap();
    assert!(output.iter().all(|frame| *frame == [1.0, -1.0]));
}

#[test]
fn streamed_demand_only_pins_audio_read_after_wrap() {
    let (looped, asset) = project(Some((LOOP_START, LOOP_END)));
    let samples = stepped_dc(true);
    let key = StreamSourceKey::new(31, asset);
    let mut pages = Pages {
        key,
        samples: &samples,
    };
    let context = AudioSourceContext {
        project_generation: 1,
        editor_revision: 1,
    };
    let next_pages = |playback: &mut Playback| {
        let mut indices = Vec::new();
        playback
            .stream_playback(context)
            .visit_next_stream_chunk(256, Some(true), &mut |extent| {
                indices.push(extent.page_index);
                Ok(())
            })
            .unwrap();
        indices
    };
    // The wrapped chunk reads page 0, but not the unrelated post-loop page 2.
    let overrun_page = LOOP_END / STREAM_PAGE_FRAMES as u64;
    let mut playback = streamed(&looped, asset);
    assert_eq!(next_pages(&mut playback), vec![0]);
    play(&mut playback, 512, LOOP_END as usize, Some(&mut pages));
    assert_eq!(playback.position(), LOOP_START);
    let wrapped = next_pages(&mut playback);
    assert!(wrapped.contains(&0), "{wrapped:?}");
    assert!(!wrapped.contains(&overrun_page), "{wrapped:?}");
    // The next chunk also demands only its own source pages.
    play(&mut playback, 512, F, Some(&mut pages));
    assert_eq!(next_pages(&mut playback), vec![0]);
    // Loop off demands only what the chunk itself reads.
    let (linear, asset) = project(None);
    let mut playback = streamed(&linear, asset);
    assert_eq!(next_pages(&mut playback), vec![0]);
}

#[test]
fn a_latent_graph_delays_the_end_fade_and_preserves_the_next_attack() {
    const LATENCY: usize = 7;
    // Keep three wraps and a loop longer than the fade, while making the
    // one-frame reference inexpensive. Its period is unaligned to both blocks.
    const START: u64 = 41;
    const END: u64 = 642;
    const LENGTH: usize = (END - START) as usize;
    const FRAMES: usize = END as usize + 3 * LENGTH - 100;
    let mut f = crate::signal_graph::tests::fixture(&[&[LATENCY as u32]], CLIP);
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: START,
            end: END,
            enabled: true,
        }))
        .unwrap();
    let samples = vec![[1.0, -1.0]; CLIP];
    for audio in f.media.values_mut() {
        *audio = Audio::new(RATE, samples.clone()).unwrap();
    }
    let latent = || Playback::from_prepared(crate::signal_graph::tests::prepare(&f).unwrap());
    let mut playback = latent();
    assert_eq!(playback.main_output_latency_frames(), LATENCY as u32);
    let reference = play(&mut playback, 1, FRAMES, None);
    for wrap in (END as usize..FRAMES).step_by(LENGTH) {
        let seam = wrap + LATENCY;
        assert_eq!(reference[seam - 1], [0.0, 0.0]);
        assert_eq!(reference[seam], [1.0, -1.0]);
    }
    for block in [64, 512] {
        assert_eq!(
            play(&mut latent(), block, FRAMES, None),
            reference,
            "block {block}"
        );
    }
}

#[test]
#[ignore = "release timing evidence; run explicitly"]
fn profile_loop_render() {
    use std::time::Instant;
    let (looped, asset) = project(Some((LOOP_START, LOOP_END)));
    let samples = vec![[0.25, -0.25]; CLIP];
    let mut playback = resident(&looped, asset, &samples);
    playback
        .try_apply_declicked_action(PlaybackAction::Transport(PlaybackCommand::Play))
        .unwrap();
    let mut block = [[0.0; 2]; 256];
    for _ in 0..100 {
        playback.render(&mut block).unwrap();
    }
    let mut times = Vec::with_capacity(2000);
    for _ in 0..2000 {
        let start = Instant::now();
        playback.render(&mut block).unwrap();
        times.push(start.elapsed().as_nanos());
    }
    times.sort_unstable();
    eprintln!(
        "loop render 48k/256 1 resident track: p50={}ns p95={}ns p99={}ns",
        times[1000], times[1900], times[1980]
    );
}
