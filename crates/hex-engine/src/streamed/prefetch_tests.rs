//! The shared streamed span renderer asks for the next page immediately from
//! the first present callback of each page, and never past the source end
//! (#4075, #14487).
use crate::playback::{Playback, PlaybackCommand};
use crate::{
    BorrowedMediaPage, Frame, MediaPages, PreparedRevision, STREAM_PAGE_FRAMES, SineTable,
    StreamSourceKey, StreamedSourceMetadata, compile::PreparedAudioSource,
};
use hex_project::{Command, Created, Editor, Project};
use std::{collections::BTreeMap, sync::Arc};

const RATE: u32 = 48_000;
/// Two and a half pages.
const CLIP: usize = 5 * STREAM_PAGE_FRAMES / 2;

struct Pages {
    key: StreamSourceKey,
    samples: Vec<Frame>,
    /// (playhead frame, requested page) for every prefetch call.
    prefetches: Vec<(u64, u64)>,
    position: u64,
}

impl MediaPages for Pages {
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

    fn prefetch_page(&mut self, key: StreamSourceKey, index: u64) {
        assert_eq!(key, self.key);
        self.prefetches.push((self.position, index));
    }
}

#[test]
fn present_pages_prefetch_the_next_page_immediately_and_never_past_eof() {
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
        editor.project(),
        &sources,
        31,
        Arc::new(SineTable::new()),
        None,
    )
    .unwrap();
    let mut playback = Playback::from_prepared(Arc::new(revision));
    playback.apply(PlaybackCommand::Play);
    let mut pages = Pages {
        key,
        samples: vec![[0.5; 2]; CLIP],
        prefetches: Vec::new(),
        position: 0,
    };
    let mut block = [[0.0; 2]; 256];
    while pages.position < CLIP as u64 + 1_024 {
        playback.render_with_pages(&mut block, &mut pages).unwrap();
        pages.position += block.len() as u64;
    }
    let page = STREAM_PAGE_FRAMES as u64;
    assert!(!pages.prefetches.is_empty());
    // Lookahead begins on the very first callback of page 0 (no half-page cliff).
    assert_eq!(pages.prefetches[0], (0, 1));
    for (position, next) in &pages.prefetches {
        let reading = next - 1;
        assert!(
            *position >= reading * page && *position < next * page,
            "{position} -> {next}"
        );
        // The final half page has no successor to ask for.
        assert!(*next < 3, "{next}");
    }
    assert!(
        pages
            .prefetches
            .iter()
            .any(|&(pos, next)| pos == 0 && next == 1)
    );
    assert!(
        pages
            .prefetches
            .iter()
            .any(|&(pos, next)| pos == page && next == 2)
    );
}

struct HorizonPages {
    sources: BTreeMap<StreamSourceKey, Vec<Frame>>,
    lookahead: usize,
    exact_prefetches: Vec<(StreamSourceKey, u64)>,
    span_prefetches: Vec<(StreamSourceKey, u64)>,
}

impl MediaPages for HorizonPages {
    fn page(&mut self, key: StreamSourceKey, index: u64) -> Option<BorrowedMediaPage<'_>> {
        let samples = self.sources.get(&key)?;
        let start = usize::try_from(index)
            .ok()?
            .checked_mul(STREAM_PAGE_FRAMES)?;
        (start < samples.len()).then(|| BorrowedMediaPage {
            page_index: index,
            frames: &samples[start..(start + STREAM_PAGE_FRAMES).min(samples.len())],
        })
    }

    fn request_page(&mut self, _: StreamSourceKey, _: u64) {}

    fn prefetch_page(&mut self, key: StreamSourceKey, index: u64) {
        self.span_prefetches.push((key, index));
    }

    fn prefetch_lookahead_pages(&self) -> usize {
        self.lookahead
    }

    fn prefetch_exact_page(&mut self, key: StreamSourceKey, index: u64) {
        self.exact_prefetches.push((key, index));
    }
}

#[test]
fn timeline_horizon_prefetches_upcoming_clips_loop_wrap_and_clamps_short_looping_clips() {
    let page = STREAM_PAGE_FRAMES as u64;
    let loop_end = 4 * page;
    let long_source = 10 * page;
    let late_start = 2 * page + 500;

    let mut editor = Editor::new(Project::new(RATE).unwrap(), 16).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: loop_end,
            enabled: true,
        }))
        .unwrap();

    // Track 0: continuous stem longer than the loop region (pages 0..10).
    let Created::Track(track0) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "stem".into(),
        }))
        .unwrap()
    else {
        panic!("track0");
    };
    let Created::Asset(asset0) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "stem.wav".into(),
            sample_rate: RATE,
            frames: long_source,
        }))
        .unwrap()
    else {
        panic!("asset0");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: track0,
            asset: asset0,
            start: 0,
            duration: long_source,
            source_offset: 0,
            source_length: long_source,
            looping: false,
        }))
        .unwrap();

    // Track 1: upcoming clip entering mid-arrangement at `late_start`.
    let Created::Track(track1) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "late".into(),
        }))
        .unwrap()
    else {
        panic!("track1");
    };
    let Created::Asset(asset1) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "late.wav".into(),
            sample_rate: RATE,
            frames: 2 * page,
        }))
        .unwrap()
    else {
        panic!("asset1");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: track1,
            asset: asset1,
            start: late_start,
            duration: 2 * page,
            source_offset: 0,
            source_length: 2 * page,
            looping: false,
        }))
        .unwrap();

    // Track 2: short 64-frame looping clip to verify cycle clamping.
    let Created::Track(track2) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "short-loop".into(),
        }))
        .unwrap()
    else {
        panic!("track2");
    };
    let Created::Asset(asset2) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "short.wav".into(),
            sample_rate: RATE,
            frames: 64,
        }))
        .unwrap()
    else {
        panic!("asset2");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: track2,
            asset: asset2,
            start: 0,
            duration: loop_end,
            source_offset: 0,
            source_length: 64,
            looping: true,
        }))
        .unwrap();

    let key0 = StreamSourceKey::new(32, asset0);
    let key1 = StreamSourceKey::new(32, asset1);
    let key2 = StreamSourceKey::new(32, asset2);
    let make_meta = |key, frames| {
        Arc::new(
            StreamedSourceMetadata::new(
                key,
                RATE,
                RATE,
                frames,
                frames,
                hex_project::IDENTITY_CONVERSION,
                [32; 32],
            )
            .unwrap(),
        )
    };
    let sources = BTreeMap::from([
        (
            asset0,
            PreparedAudioSource::Streamed(make_meta(key0, long_source)),
        ),
        (
            asset1,
            PreparedAudioSource::Streamed(make_meta(key1, 2 * page)),
        ),
        (asset2, PreparedAudioSource::Streamed(make_meta(key2, 64))),
    ]);
    let revision = PreparedRevision::prepare_with_prepared_audio_sources(
        editor.project(),
        &sources,
        32,
        Arc::new(SineTable::new()),
        None,
    )
    .unwrap();
    let mut playback = Playback::from_prepared(Arc::new(revision));
    playback.apply(PlaybackCommand::Play);

    let mut pages = HorizonPages {
        sources: BTreeMap::from([
            (key0, vec![[0.25; 2]; long_source as usize]),
            (key1, vec![[0.5; 2]; (2 * page) as usize]),
            (key2, vec![[0.125; 2]; 64]),
        ]),
        lookahead: 3,
        exact_prefetches: Vec::new(),
        span_prefetches: Vec::new(),
    };
    let mut block = [[0.0; 2]; 256];

    // First block [0..256): commits arrangement_frame = 256; horizon is
    // [256, 256 + 3*4096) which already reaches `late_start` (2*4096 + 500)!
    playback.render_with_pages(&mut block, &mut pages).unwrap();
    assert!(
        pages.span_prefetches.is_empty(),
        "per-span prefetch must yield to timeline-horizon prefetch when lookahead > 0"
    );
    assert!(
        pages.exact_prefetches.contains(&(key1, 0)),
        "upcoming clip starting at 2*page+500 must be prefetched before playhead reaches it"
    );
    let short_calls = pages
        .exact_prefetches
        .iter()
        .filter(|&&(k, _)| k == key2)
        .count();
    assert!(
        short_calls <= 2,
        "64-frame looping clip must clamp to one cycle instead of repeating across horizon, got {short_calls}"
    );

    // Seek near loop_end (3*page + 2048): horizon wraps around loop_end (4*page)
    // back to 0. Must prefetch page 3 BEFORE wrapped page 0, and NEVER page 4+.
    pages.exact_prefetches.clear();
    playback.apply(PlaybackCommand::Seek(3 * page + 2048));
    playback.render_with_pages(&mut block, &mut pages).unwrap();
    let stem_pages: Vec<u64> = pages
        .exact_prefetches
        .iter()
        .filter_map(|&(k, p)| (k == key0).then_some(p))
        .collect();
    assert!(
        stem_pages.iter().all(|&p| p < 4),
        "loop wrap must never waste prefetch I/O past loop_end: {stem_pages:?}"
    );
    let pos_3 = stem_pages
        .iter()
        .position(|&p| p == 3)
        .expect("pre-wrap page 3");
    let pos_0 = stem_pages
        .iter()
        .position(|&p| p == 0)
        .expect("post-wrap page 0");
    assert!(
        pos_3 < pos_0,
        "pre-wrap page 3 must be prefetched before wrapped page 0: {stem_pages:?}"
    );
}

#[test]
fn queued_session_audio_prefetch_tracks_the_launch_horizon_and_cancellation() {
    use crate::{LaunchQuantization, SessionPlayback, SessionPlaybackCommand};
    use hex_project::ClipCommand;
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "target".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Scene(scene) = editor
        .execute(Command::from(ClipCommand::AddScene {
            name: "next".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let frames = 4 * STREAM_PAGE_FRAMES as u64;
    let Created::Asset(asset) = editor
        .execute(Command::from(ClipCommand::AddAsset {
            path: "queued.wav".into(),
            sample_rate: RATE,
            frames,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let Created::SessionClip(clip) = editor
        .execute(Command::from(ClipCommand::CreateSessionAudioClip {
            track,
            scene,
            name: "incoming".into(),
            asset,
            source_start: STREAM_PAGE_FRAMES as u64,
            source_end: frames,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    let key = StreamSourceKey::new(32, asset);
    let source = StreamedSourceMetadata::new(
        key,
        RATE,
        RATE,
        frames,
        frames,
        hex_project::IDENTITY_CONVERSION,
        [32; 32],
    )
    .unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_prepared_audio_sources(
            editor.project(),
            &BTreeMap::from([(asset, PreparedAudioSource::Streamed(Arc::new(source)))]),
            32,
            Arc::new(SineTable::new()),
            None,
        )
        .unwrap(),
    );
    for block in [32, 64] {
        let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut pages = HorizonPages {
            sources: BTreeMap::new(),
            lookahead: 1,
            exact_prefetches: Vec::new(),
            span_prefetches: Vec::new(),
        };
        let mut output = vec![[0.; 2]; block];
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render_with_pages(&mut output, &mut pages).unwrap();
        // Frame 6000 is outside the 4096-frame lookahead, frame 3000 is inside.
        playback
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Sixteenth,
            })
            .unwrap();
        playback.render_with_pages(&mut output, &mut pages).unwrap();
        assert!(pages.exact_prefetches.is_empty());
        playback
            .apply(SessionPlaybackCommand::LaunchScene {
                scene,
                quantization: LaunchQuantization::ThirtySecond,
            })
            .unwrap();
        playback.render_with_pages(&mut output, &mut pages).unwrap();
        assert_eq!(pages.exact_prefetches, [(key, 1)]);
        pages.exact_prefetches.clear();
        playback
            .apply(SessionPlaybackCommand::StopTrack {
                track,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        playback.render_with_pages(&mut output, &mut pages).unwrap();
        assert!(pages.exact_prefetches.is_empty());
    }
}
