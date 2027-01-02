//! Original delayed processors enter through the normal registry/compiler seam.
use super::*;
use crate::routed_midi_fixture;
use crate::{
    Audio, Clip, MediaPages, PreparedRevision, Renderer, SessionPlayback, SessionPlaybackCommand,
    SineTable, Track,
};
use hex_lattice::{
    NativeDeviceDefinition, NativeDeviceRegistry, NativeProcessorRuntime, OutputTail,
    PreparedNativeProcessor, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterValue,
};
use hex_project::{Command, Created, Editor};
use std::any::Any;

#[path = "tests/audio_rate.rs"]
mod audio_rate;
mod auto_feed;
#[path = "tests/limiter_latency.rs"]
mod limiter_latency;

#[path = "tests/eq_automation.rs"]
mod eq_automation;
#[path = "tests/held_instrument_move.rs"]
mod held_instrument_move;
#[path = "tests/return_pass_ring.rs"]
mod return_pass_ring;
#[path = "tests/shared_legacy.rs"]
mod shared_legacy;
#[path = "tests/shared_sources.rs"]
mod shared_sources;
pub(crate) use held_instrument_move::verify_held_move_clock;

const TYPE: DeviceTypeId = DeviceTypeId::from_static("test.compensation.delay");

#[test]
fn track_cut_proof_requires_every_retained_stage_at_the_current_origin() {
    let f = fixture(&[&[0, 0], &[0, 3], &[3, 0], &[]], 32);
    let revision = prepare(&f).unwrap();
    let graph = revision.arrangement().signal_graph.as_ref().unwrap();
    assert!(graph.track_prefix_has_unbuffered_input(0, 2, false));
    assert!(!graph.track_prefix_has_unbuffered_input(0, 2, true));
    assert!(graph.track_prefix_has_unbuffered_input(1, 1, false));
    assert!(!graph.track_prefix_has_unbuffered_input(1, 2, false));
    assert!(!graph.track_prefix_has_unbuffered_input(2, 1, false));
    assert!(!graph.track_prefix_has_unbuffered_input(3, 0, false));
}

#[test]
fn return_cut_proof_rejects_delayed_sends_and_delayed_stages() {
    let mut f = fixture(&[&[], &[3]], 32);
    for (track, latency) in [(f.tracks[0], 0), (f.tracks[1], 0), (f.tracks[0], 5)] {
        let Created::ReturnTrack(bus) = f
            .editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "delay".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        f.editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track: bus,
                gain: 1.0,
            }))
            .unwrap();
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: bus,
                    before: None,
                    state: state(latency).unwrap(),
                },
            ))
            .unwrap();
    }
    let revision = prepare(&f).unwrap();
    let graph = revision.arrangement().signal_graph.as_ref().unwrap();
    assert!(graph.return_chain_has_unbuffered_input(0));
    assert!(!graph.return_chain_has_unbuffered_input(1));
    assert!(!graph.return_chain_has_unbuffered_input(2));
}

#[test]
fn owner_waves_group_independent_tracks_and_order_groups_and_returns_strictly() {
    // 1. Flat 8-track graph -> single wave covering all 8 tracks in order.
    let flat = fixture(&[&[0], &[0], &[0], &[0], &[0], &[0], &[0], &[0]], 32);
    let rev = prepare(&flat).unwrap();
    let graph = rev.arrangement().signal_graph.as_ref().unwrap();
    assert_eq!(graph.owner_waves(), &[OwnerWave { start: 0, end: 8 }]);
    assert_eq!(graph.owner_order.len(), 8);

    // 2. Leaf tracks -> group bus -> return A -> return B -> 4 waves.
    let mut routed = fixture(&[&[0], &[0]], 32);
    let Created::Track(group) = routed
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&routed.tracks).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    let Created::ReturnTrack(ret_a) = routed
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret-a".into(),
        }))
        .unwrap()
    else {
        panic!("return a");
    };
    let Created::ReturnTrack(ret_b) = routed
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret-b".into(),
        }))
        .unwrap()
    else {
        panic!("return b");
    };
    routed
        .editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: group,
            return_track: ret_a,
            gain: 0.5,
        }))
        .unwrap();
    routed
        .editor
        .execute(Command::from(hex_project::RoutingCommand::SetReturnFeed {
            source: ret_a,
            destination: ret_b,
            gain: 0.5,
        }))
        .unwrap();
    let rev = prepare(&routed).unwrap();
    let graph = rev.arrangement().signal_graph.as_ref().unwrap();
    // Wave 0: leaf_a, leaf_b; Wave 1: group; Wave 2: ret_a; Wave 3: ret_b.
    assert_eq!(
        graph.owner_waves(),
        &[
            OwnerWave { start: 0, end: 2 },
            OwnerWave { start: 2, end: 3 },
            OwnerWave { start: 3, end: 4 },
            OwnerWave { start: 4, end: 5 },
        ]
    );
    assert_eq!(
        &graph.owner_order[0..2],
        &[Owner::Track(1), Owner::Track(2)]
    );
    assert_eq!(graph.owner_order[2], Owner::Track(0));
    assert_eq!(graph.owner_order[3], Owner::Return(0));
    assert_eq!(graph.owner_order[4], Owner::Return(1));
}

pub(crate) struct Definition;
impl NativeDeviceMetadata for Definition {
    fn type_id(&self) -> DeviceTypeId {
        TYPE
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        state(0)
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        if state.type_id() != TYPE || state.state_version() != 1 || state.payload().len() != 4 {
            return Err(DeviceContractError::MalformedState);
        }
        Ok(state.clone())
    }
    fn read_parameter(
        &self,
        _: &NativeDeviceState,
        _: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
    fn patch_parameter(
        &self,
        _: &NativeDeviceState,
        _: ParameterId,
        _: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
}
pub(crate) fn state(delay: u32) -> Result<NativeDeviceState, DeviceContractError> {
    NativeDeviceState::new(TYPE, 1, delay.to_le_bytes().to_vec())
}
impl NativeDeviceDefinition for Definition {
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        self.migrate_state(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        _context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        self.migrate_state(state)?;
        let delay = u32::from_le_bytes(
            state
                .payload()
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        Ok(Some(Box::new(Prepared {
            delay: (delay != u32::MAX).then_some(delay),
        })))
    }
}
struct Prepared {
    delay: Option<u32>,
}
impl PreparedNativeProcessor for Prepared {
    fn runtime_version(&self) -> u32 {
        1
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        self.delay
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<Runtime>() + self.delay.unwrap_or(0) as usize * size_of::<Frame>()
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite { max_tail_frames: 0 }
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(Runtime {
            ring: vec![[0.0; 2]; self.delay.unwrap_or(0) as usize],
            cursor: 0,
        })
    }
}
struct Runtime {
    ring: Vec<Frame>,
    cursor: usize,
}
impl NativeProcessorRuntime for Runtime {
    fn process_block(
        &mut self,
        frames: &mut [Frame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        for frame in frames {
            if !self.ring.is_empty() {
                std::mem::swap(frame, &mut self.ring[self.cursor]);
                self.cursor = (self.cursor + 1) % self.ring.len();
            }
        }
    }
    fn reset(&mut self) {
        self.ring.fill([0.0; 2]);
        self.cursor = 0;
    }
    fn is_quiescent(&self) -> bool {
        self.ring.iter().all(|frame| *frame == [0.0; 2])
    }
    fn can_copy_history_from(&self, old: &dyn NativeProcessorRuntime) -> bool {
        old.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| old.ring.len() == self.ring.len())
    }
    fn copy_history_from(&mut self, old: &dyn NativeProcessorRuntime) {
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            self.ring.copy_from_slice(&old.ring);
            self.cursor = old.cursor;
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
pub(crate) struct Fixture {
    pub(crate) editor: Editor,
    pub(crate) tracks: Vec<TrackId>,
    pub(crate) media: BTreeMap<hex_project::AssetId, Audio>,
    pub(crate) samples: Vec<Frame>,
}
pub(crate) fn fixture(delays: &[&[u32]], frames: usize) -> Fixture {
    fixture_at_rate(delays, frames, 48000)
}
pub(crate) fn fixture_at_rate(delays: &[&[u32]], frames: usize, rate: u32) -> Fixture {
    let mut editor = Editor::new(hex_project::Project::new(rate).unwrap(), 32).unwrap();
    let mut samples = vec![[0.0; 2]; frames];
    samples[0] = [0.25, -0.5];
    samples[frames - 1] = [-0.125, 0.375];
    let mut media = BTreeMap::new();
    let mut tracks = Vec::new();
    for chain in delays {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "source".into(),
                    path: "memory.wav".into(),
                    source_sample_rate: rate,
                    source_frames: frames as u64,
                    playback_frames: frames as u64,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("import")
        };
        tracks.push(track);
        media.insert(asset, Audio::new(rate, samples.clone()).unwrap());
        for &delay in *chain {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: state(delay).unwrap(),
                }))
                .unwrap();
        }
    }
    Fixture {
        editor,
        tracks,
        media,
        samples,
    }
}
pub(crate) fn prepare(f: &Fixture) -> Result<Arc<PreparedRevision>, Invalid> {
    let definition = Definition;
    let definitions: [&dyn NativeDeviceDefinition; 1] = [&definition];
    let effects = NativeDeviceRegistry::new(&definitions).unwrap();
    let instruments = hex_devices::native_instrument_registry().unwrap();
    PreparedRevision::prepare_with_registries(
        f.editor.project(),
        &f.media,
        Arc::new(SineTable::new()),
        None,
        &effects,
        &instruments,
    )
    .map(Arc::new)
}
fn session(revision: Arc<PreparedRevision>, frames: usize, partition: usize) -> Vec<Frame> {
    let mut runtime = SessionPlayback::new(revision).unwrap();
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    let mut output = vec![[0.0; 2]; frames];
    for block in output.chunks_mut(partition) {
        runtime.render(block).unwrap();
    }
    output
}
#[test]
fn actual_dry_and_seven_frame_paths_align_capture_and_both_renderers_across_partitions() {
    for sample_rate in [44_100, 48_000, 96_000] {
        actual_dry_and_seven_frame_paths_align_capture_and_both_renderers_across_partitions_at_rate(
            sample_rate,
        );
    }
}

#[test]
fn pre_main_capture_source_end_checks_missing_and_overflow() {
    let f = fixture(&[&[], &[7]], 300);
    let revision = prepare(&f).unwrap();
    let mut project = (**revision.arrangement()).clone();
    let source_end = project.audible_end_frame().unwrap();
    assert_eq!(
        project.untrimmed_capture_source_end_frame().unwrap(),
        Some(source_end + 7)
    );

    project.audible_end_frame = Some(u64::MAX);
    assert!(project.untrimmed_capture_source_end_frame().is_err());
    project.audible_end_frame = None;
    assert_eq!(project.untrimmed_capture_source_end_frame().unwrap(), None);
}

fn actual_dry_and_seven_frame_paths_align_capture_and_both_renderers_across_partitions_at_rate(
    sample_rate: u32,
) {
    let f = fixture_at_rate(&[&[], &[7]], 300, sample_rate);
    let revision = prepare(&f).unwrap();
    assert_eq!(revision.arrangement().main_latency_frames(), 7);
    let mut expected = vec![[0.0; 2]; 307];
    for (to, source) in expected[7..].iter_mut().zip(&f.samples) {
        *to = [source[0] * 2.0, source[1] * 2.0];
    }
    for partition in [1, 63, 256, 513] {
        assert_eq!(session(Arc::clone(&revision), 307, partition), expected);
    }
    let mut renderer = Renderer::new(revision.arrangement());
    renderer.play();
    let mut legacy = expected.clone();
    renderer.render(&mut legacy).unwrap();
    assert_eq!(legacy, expected);
    let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    let ids: Vec<_> = f
        .tracks
        .iter()
        .copied()
        .map(crate::OutputCaptureId::Track)
        .collect();
    let plan = runtime.output_capture_plan(&ids, 307).unwrap();
    let mut main = expected.clone();
    let mut a = main.clone();
    let mut b = main.clone();
    let mut views = [&mut a[..], &mut b[..]];
    let mut capture = crate::OutputCapture::new(&plan, &mut views);
    runtime
        .render_with_capture(&mut main, &mut capture)
        .unwrap();
    assert_eq!(main, expected);
    for index in 0..307 {
        let source = if index < 7 {
            [0.0; 2]
        } else {
            f.samples[index - 7]
        };
        assert_eq!(capture.output(0).unwrap()[index], source);
        assert_eq!(capture.output(1).unwrap()[index], source);
    }
}

#[test]
fn resident_raw_source_windows_preserve_overlapping_clip_sum_order() {
    let first = Audio::new(48_000, vec![[0.125, -0.25]; 8]).unwrap();
    let second = Audio::new(48_000, vec![[0.25, 0.0625]; 4]).unwrap();
    let track = Track::new(
        vec![
            Clip::new(first, 0, 8, false).unwrap(),
            Clip::new(second, 2, 4, false).unwrap(),
        ],
        1.0,
        false,
    )
    .unwrap();
    let expected = [
        [0.125, -0.25],
        [0.125, -0.25],
        [0.375, -0.1875],
        [0.375, -0.1875],
        [0.375, -0.1875],
        [0.375, -0.1875],
        [0.125, -0.25],
        [0.125, -0.25],
    ];
    let mut window = [[0.0; 2]; 8];
    track
        .render_raw_audio::<dyn MediaPages>(0, &mut window, None)
        .unwrap();
    assert_eq!(window, expected);
    let mut single = [[0.0; 2]; 8];
    for (index, frame) in single.iter_mut().enumerate() {
        track
            .render_raw_audio::<dyn MediaPages>(index as u64, std::slice::from_mut(frame), None)
            .unwrap();
    }
    assert_eq!(single, expected);
}

#[test]
fn resident_compensated_windows_match_independent_loop_pcm() {
    let mut f = fixture(&[&[7]], 32);
    let asset = *f.media.keys().next().unwrap();
    let source: Vec<_> = (0..32)
        .map(|frame| [frame as f32 / 128.0, -(frame as f32) / 256.0])
        .collect();
    f.media
        .insert(asset, Audio::new(48_000, source.clone()).unwrap());
    // Explicitly author both short neighbors. Overwriting the middle of
    // one clip would discard sub-1/128 remnants before playback sees them.
    let clip = f.editor.project().track(f.tracks[0]).unwrap().clips()[0].id();
    for frame in [19, 3] {
        f.editor
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip,
                frame,
            }))
            .unwrap();
    }
    f.editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: f.tracks[0],
            asset,
            start: 3,
            duration: 16,
            source_offset: 2,
            source_length: 16,
            looping: false,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 4,
            end: 24,
            enabled: true,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    assert!(
        revision
            .arrangement()
            .signal_graph
            .as_ref()
            .unwrap()
            .needs_upstream_frame_routing()
    );
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    let mut actual = [[0.0; 2]; 85];
    runtime.render(&mut actual).unwrap();
    let mut expected = [[0.0; 2]; 85];
    for (frame, output) in expected.iter_mut().enumerate().skip(7) {
        let elapsed = frame - 7;
        let timeline = if elapsed < 24 {
            elapsed
        } else {
            4 + (elapsed - 24) % 20
        };
        *output = if (3..19).contains(&timeline) {
            source[timeline - 3 + 2]
        } else {
            source[timeline]
        };
        if (19..24).contains(&timeline) {
            let gain = (23 - timeline) as f32 / 4.0;
            output[0] *= gain;
            output[1] *= gain;
        }
    }
    assert_eq!(actual, expected);
    for partition in [1, 17, 64, 256] {
        assert_eq!(
            session(Arc::clone(&revision), expected.len(), partition),
            expected
        );
    }
}

#[test]
fn compensated_resident_session_loop_keeps_pcm_and_clocks_across_partitions() {
    for count in [1, 4] {
        let delays: Vec<&[u32]> = (0..count)
            .map(|i| if i == 0 { &[7][..] } else { &[][..] })
            .collect();
        let mut f = fixture(&delays, 32);
        let source: Vec<_> = (0..32)
            .map(|frame| [frame as f32 / 128.0, -(frame as f32) / 256.0])
            .collect();
        for audio in f.media.values_mut() {
            *audio = Audio::new(48_000, source.clone()).unwrap();
        }
        f.editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 16,
                end: 32,
                enabled: true,
            }))
            .unwrap();
        let Created::Scene(scene) = f
            .editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "scene".into(),
            }))
            .unwrap()
        else {
            panic!("scene")
        };
        for &track in &f.tracks {
            let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
            let Created::SessionClip(clip) = f
                .editor
                .execute(Command::from(
                    hex_project::ClipCommand::CreateSessionAudioClip {
                        track,
                        scene,
                        name: "loop".into(),
                        asset,
                        source_start: 0,
                        source_end: 32,
                    },
                ))
                .unwrap()
            else {
                panic!("clip")
            };
            f.editor
                .execute(Command::from(
                    hex_project::ClipCommand::SetSessionAudioClipLoop {
                        clip,
                        loop_range: Some(hex_project::SessionAudioLoop::new(4, 12).unwrap()),
                    },
                ))
                .unwrap();
        }
        let revision = prepare(&f).unwrap();
        let mut expected = [[0.0; 2]; 137];
        for (frame, output) in expected.iter_mut().enumerate().skip(7) {
            let elapsed = frame - 7;
            let source_frame = if elapsed < 12 {
                elapsed
            } else {
                4 + (elapsed - 12) % 8
            };
            *output = source[source_frame].map(|sample| sample * count as f32);
        }
        for partition in [1, 7, 17, 64, 256] {
            let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
            runtime
                .apply(SessionPlaybackCommand::LaunchScene {
                    scene,
                    quantization: crate::LaunchQuantization::Immediate,
                })
                .unwrap();
            runtime.apply(SessionPlaybackCommand::Play).unwrap();
            let mut actual = [[0.0; 2]; 137];
            for block in actual.chunks_mut(partition) {
                runtime.render(block).unwrap();
            }
            assert_eq!(actual, expected, "tracks {count}, partition {partition}");
            assert_eq!(runtime.performance_frame(), 137);
            assert_eq!(runtime.arrangement_frame(), 25);
        }
    }
}

#[test]
fn resident_session_batch_stops_at_quantized_relaunch_boundary() {
    let mut f = fixture(&[&[7], &[], &[], &[]], 32);
    let assets: Vec<_> = f
        .tracks
        .iter()
        .map(|track| f.editor.project().track(*track).unwrap().clips()[0].asset())
        .collect();
    for (index, asset) in assets.iter().enumerate() {
        let value = if index == 1 {
            [0.25, -0.5]
        } else {
            [0.125, -0.25]
        };
        f.media
            .insert(*asset, Audio::new(48_000, vec![value; 32]).unwrap());
    }
    let Created::Scene(first_scene) = f
        .editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "first".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::Scene(next_scene) = f
        .editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "next".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    for (index, &track) in f.tracks.iter().enumerate() {
        f.editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track,
                    scene: first_scene,
                    name: "first".into(),
                    asset: assets[index],
                    source_start: 0,
                    source_end: 32,
                },
            ))
            .unwrap();
    }
    let Created::SessionClip(next_clip) = f
        .editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionAudioClip {
                track: f.tracks[0],
                scene: next_scene,
                name: "next".into(),
                asset: assets[1],
                source_start: 0,
                source_end: 32,
            },
        ))
        .unwrap()
    else {
        panic!("clip")
    };
    let revision = prepare(&f).unwrap();
    let mut expected = [[0.0; 2]; 49];
    for (frame, output) in expected.iter_mut().enumerate().skip(7) {
        let elapsed = frame - 7;
        let others = if elapsed < 32 { [0.5, -1.0] } else { [0.0; 2] };
        let first = if elapsed < 10 {
            [0.125, -0.25]
        } else if elapsed < 42 {
            [0.25, -0.5]
        } else {
            [0.0; 2]
        };
        // The replaced first clip fades over the shared 128-frame declick
        // until its own 32-frame end.
        let release = if (10..32).contains(&elapsed) {
            let gain = (128 - (elapsed - 10)) as f32 / 128.0;
            [0.125 * gain, -0.25 * gain]
        } else {
            [0.0; 2]
        };
        *output = [
            others[0] + first[0] + release[0],
            others[1] + first[1] + release[1],
        ];
    }
    for partition in [1, 7, 17, 48] {
        let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        runtime.apply(SessionPlaybackCommand::Seek(95_990)).unwrap();
        runtime
            .apply(SessionPlaybackCommand::LaunchScene {
                scene: first_scene,
                quantization: crate::LaunchQuantization::Immediate,
            })
            .unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        let mut actual = [[0.0; 2]; 49];
        runtime.render(&mut actual[..1]).unwrap();
        runtime
            .apply(SessionPlaybackCommand::LaunchClip {
                clip: next_clip,
                quantization: crate::LaunchQuantization::FourQuarter,
            })
            .unwrap();
        for chunk in actual[1..].chunks_mut(partition) {
            runtime.render(chunk).unwrap();
        }
        assert_eq!(actual, expected, "partition {partition}");
    }
}

#[test]
fn resident_batch_yields_to_quantized_session_audio_at_exact_boundary() {
    let mut f = fixture(&[&[7]], 32);
    let asset = *f.media.keys().next().unwrap();
    let source: Vec<_> = (0..32)
        .map(|frame| [frame as f32 / 128.0, -(frame as f32) / 256.0])
        .collect();
    f.media
        .insert(asset, Audio::new(48_000, source.clone()).unwrap());
    f.editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: f.tracks[0],
            asset,
            start: 95_990,
            duration: 32,
            source_offset: 0,
            source_length: 32,
            looping: false,
        }))
        .unwrap();
    let Created::Scene(scene) = f
        .editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("created scene");
    };
    let Created::SessionClip(clip) = f
        .editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionAudioClip {
                track: f.tracks[0],
                scene,
                name: "session".into(),
                asset,
                source_start: 0,
                source_end: 32,
            },
        ))
        .unwrap()
    else {
        panic!("created session clip")
    };
    let revision = prepare(&f).unwrap();
    let mut expected = [[0.0; 2]; 49];
    for (frame, output) in expected.iter_mut().enumerate().skip(7) {
        let elapsed = frame - 7;
        let source_frame = if elapsed < 10 { elapsed } else { elapsed - 10 };
        *output = source[source_frame];
    }
    for partition in [1, 9, 10, 17, 49] {
        let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        runtime.apply(SessionPlaybackCommand::Seek(95_990)).unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        runtime
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: crate::LaunchQuantization::FourQuarter,
            })
            .unwrap();
        let mut actual = [[0.0; 2]; 49];
        for block in actual.chunks_mut(partition) {
            runtime.render(block).unwrap();
        }
        assert_eq!(actual, expected, "partition {partition}");
        assert_eq!(
            runtime.owner(f.tracks[0]),
            Some(crate::SessionPlaybackOwner::Session { clip })
        );
    }
}

#[test]
fn compensated_continuous_audio_matches_single_frame_rendering_across_loop_wraps() {
    let mut f = fixture(&[&[], &[7], &[3]], 173);
    for (track, audio) in f.media.values_mut().enumerate() {
        let samples = (0..173)
            .map(|frame| {
                let value = ((frame * (track + 1)) % 29) as f32 / 64.0;
                [value, -value * 0.5]
            })
            .collect();
        *audio = Audio::new(48000, samples).unwrap();
    }
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 173,
            enabled: true,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let expected = session(Arc::clone(&revision), 1200, 1);
    assert!(expected.iter().any(|frame| frame[0] != 0.0));
    for partition in [63, 256, 513] {
        assert_eq!(session(Arc::clone(&revision), 1200, partition), expected);
    }
}
#[test]
fn serial_three_plus_five_matches_eight_and_return_feed_cumulative_delay() {
    let mut f = fixture(&[&[3, 5], &[8]], 32);
    let revision = prepare(&f).unwrap();
    let pcm = session(revision, 40, 63);
    assert_eq!(pcm[8], [0.5, -1.0]);
    assert_eq!(pcm[39], [-0.25, 0.75]);
    let mut returns = Vec::new();
    for delay in [3, 5] {
        let Created::ReturnTrack(bus) = f
            .editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: bus,
                    before: None,
                    state: state(delay).unwrap(),
                },
            ))
            .unwrap();
        returns.push(bus);
    }
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: f.tracks[0],
            return_track: returns[0],
            gain: 1.0,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetReturnFeed {
            source: returns[0],
            destination: returns[1],
            gain: 1.0,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    assert_eq!(revision.arrangement().main_latency_frames(), 16);
    let mut expected = vec![[0.0; 2]; 48];
    let mut expected_tap = expected.clone();
    for (index, source) in f.samples.iter().enumerate() {
        expected[index + 16] = [source[0] * 4.0, source[1] * 4.0];
        expected_tap[index + 16] = *source;
    }
    for block in [1, 3, 7, 17, 64] {
        assert_eq!(
            session(Arc::clone(&revision), 48, block),
            expected,
            "Main block {block}"
        );
        let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        let plan = runtime
            .output_capture_plan(
                &[
                    crate::OutputCaptureId::Track(f.tracks[0]),
                    crate::OutputCaptureId::Track(f.tracks[1]),
                    crate::OutputCaptureId::Return(returns[0]),
                    crate::OutputCaptureId::Return(returns[1]),
                ],
                block,
            )
            .unwrap();
        let mut main = vec![[0.0; 2]; 48];
        let mut a = main.clone();
        let mut b = main.clone();
        let mut first_return = main.clone();
        let mut second_return = main.clone();
        for ((((m, a), b), first), second) in main
            .chunks_mut(block)
            .zip(a.chunks_mut(block))
            .zip(b.chunks_mut(block))
            .zip(first_return.chunks_mut(block))
            .zip(second_return.chunks_mut(block))
        {
            let mut buffers = [a, b, first, second];
            runtime
                .render_with_capture(m, &mut crate::OutputCapture::new(&plan, &mut buffers))
                .unwrap();
        }
        assert_eq!(main, expected, "captured Main block {block}");
        for (name, tap) in [
            ("track A", a),
            ("track B", b),
            ("return A", first_return),
            ("return B", second_return),
        ] {
            assert_eq!(tap, expected_tap, "{name} block {block}");
        }
    }
}
#[test]
fn gain_uses_delayed_content_frame_and_loop_history_survives_wrap() {
    let mut f = fixture(&[&[7]], 8);
    let beat = f.editor.project().tempo_map().frame_to_beat(3).unwrap();
    f.editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track: f.tracks[0],
                points: vec![
                    hex_project::GainPoint {
                        incoming_gain: None,
                        beat: hex_project::BeatTime::ZERO,
                        gain: 0.5,
                        outgoing: hex_project::GainInterpolation::Step,
                    },
                    hex_project::GainPoint {
                        incoming_gain: None,
                        beat,
                        gain: 1.0,
                        outgoing: hex_project::GainInterpolation::Step,
                    },
                ],
            },
        ))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 8,
            enabled: true,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let whole = session(Arc::clone(&revision), 40, 40);
    assert_eq!(whole, session(revision, 40, 1));
    for (index, frame) in whole.iter().enumerate() {
        let expected = if index < 7 {
            [0.0; 2]
        } else {
            let origin = (index - 7) % 8;
            let gain = if origin < 3 { 0.5 } else { 1.0 };
            let fade = if origin == 7 { 0.0 } else { 1.0 };
            [
                f.samples[origin][0] * fade * gain,
                f.samples[origin][1] * fade * gain,
            ]
        };
        assert_eq!(*frame, expected, "frame {index}");
    }
}
#[test]
fn compatible_gain_handoff_preserves_inflight_impulse_and_changed_latency_restarts() {
    let mut f = fixture(&[&[], &[7]], 32);
    let revision = prepare(&f).unwrap();
    let mut old = SessionPlayback::new(revision).unwrap();
    old.apply(SessionPlaybackCommand::Play).unwrap();
    old.render(&mut [[0.0; 2]; 3]).unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track: f.tracks[0],
            gain: 0.5,
        }))
        .unwrap();
    let mut candidate = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
    candidate.try_inherit_state_from(&mut old).unwrap();
    let mut output = [[0.0; 2]; 8];
    candidate.render(&mut output).unwrap();
    assert_eq!(output[4], [0.5, -1.0]);
    let device = f.editor.project().track(f.tracks[1]).unwrap().devices()[0].id();
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: state(8).unwrap(),
            },
        ))
        .unwrap();
    let frame = candidate.performance_frame();
    let mut changed = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
    // Changed latency while playing restarts audio at the cursor (Pulse #3769).
    changed.try_inherit_state_from(&mut candidate).unwrap();
    assert!(changed.playing());
    assert_eq!(changed.performance_frame(), frame);
}
#[test]
fn unknown_latency_and_cumulative_overflow_refuse_actual_preparation() {
    assert!(prepare(&fixture(&[&[u32::MAX]], 8)).is_err());
    assert!(prepare(&fixture(&[&[40000, 40000]], 8)).is_err());
}

thread_local! { static CONTEXT_PREPARATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
thread_local! { static INSTRUMENT_PREPARATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
struct InstrumentDefinition;
const INSTRUMENT: DeviceTypeId = DeviceTypeId::from_static("test.compensation.generator");
impl NativeDeviceMetadata for InstrumentDefinition {
    fn type_id(&self) -> DeviceTypeId {
        INSTRUMENT
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(INSTRUMENT, 1, vec![])
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        if state.type_id() != INSTRUMENT
            || state.state_version() != 1
            || !state.payload().is_empty()
        {
            return Err(DeviceContractError::MalformedState);
        }
        Ok(state.clone())
    }
    fn read_parameter(
        &self,
        _: &NativeDeviceState,
        _: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
    fn patch_parameter(
        &self,
        _: &NativeDeviceState,
        _: ParameterId,
        _: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
}
struct Instrument;
impl hex_lattice::NativeInstrumentDefinition for InstrumentDefinition {
    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        _context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Box<dyn hex_lattice::PreparedNativeInstrument>, DeviceContractError> {
        self.migrate_state(state)?;
        INSTRUMENT_PREPARATIONS.with(|count| count.set(count.get() + 1));
        Ok(Box::new(Instrument))
    }
}
impl hex_lattice::PreparedNativeInstrument for Instrument {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(5)
    }
    fn prepare_shared_analytic_context(
        &self,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedSharedAnalyticContext>>, DeviceContractError>
    {
        CONTEXT_PREPARATIONS.with(|count| count.set(count.get() + 1));
        Ok(Some(Box::new(Instrument)))
    }
    fn prepare_note(
        &self,
        _: u8,
        _: u8,
    ) -> Result<hex_lattice::PreparedAnalyticNote, DeviceContractError> {
        Ok(hex_lattice::PreparedAnalyticNote::new(
            [0; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS],
            5,
            |_, age, _, _, _| if age == 5 { [0.25, -0.5] } else { [0.0; 2] },
        ))
    }
}
impl hex_lattice::PreparedSharedAnalyticContext for Instrument {
    fn declared_context_bytes(&self) -> usize {
        1
    }
    fn prepare_note(
        &self,
        _: u8,
        _: u8,
    ) -> Result<hex_lattice::PreparedSharedAnalyticNote, DeviceContractError> {
        Ok(hex_lattice::PreparedSharedAnalyticNote::new([0; 8], 5))
    }
    fn sample(
        &self,
        _: &hex_lattice::PreparedSharedAnalyticNote,
        age: u64,
        _: u64,
        _: &dyn hex_lattice::DeviceResources,
    ) -> Frame {
        if age == 5 { [0.25, -0.5] } else { [0.0; 2] }
    }
}
#[test]
fn printed_audio_bypasses_source_chain_and_aligns_before_fader() {
    let mut f = fixture(&[&[7]], 32);
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: f.tracks[0],
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let mut project = (**revision.arrangement()).clone();
    let track = &mut project.tracks[0];
    track.instrument_position = 0;
    track.instrument_latency = Some(5);
    track.instrument_runtime_latency = Some(5);
    track.instrument_output_gain = 0.5;
    track.mix = crate::PreparedTrackMix::new(0.5, 0.0, false).unwrap();
    let graph =
        Arc::new(SignalGraph::prepare_value(&project, &[], f.editor.project(), &[0]).unwrap());
    assert!(SignalGraph::prepare_value(&project, &[], f.editor.project(), &[1]).is_err());
    assert!(SignalGraph::prepare_value(&project, &[], f.editor.project(), &[0, 0]).is_err());
    for block in [1, 3, 7, 16] {
        let mut runtime = SignalRuntime::new(Arc::clone(&graph)).unwrap();
        let track = &project.tracks[0];
        let mut chain = track.new_device_runtime().unwrap();
        let mut actual = Vec::new();
        for start in (0..24).step_by(block) {
            runtime.delays.begin_transaction().unwrap();
            chain.begin_block();
            for frame in start..(start + block).min(24) {
                runtime
                    .delays
                    .push_transport_stamp(TransportStamp {
                        authored_clock_epoch: None,
                        tempo_micro_bpm: None,
                        performance_frame: frame as u64,
                        transport_is_running: true,
                        arrangement_frame: frame as u64,
                        loop_pass: 0,
                        performance_beat_raw: 0,
                        arrangement_beat_raw: Some(0),
                        meter: None,
                        cycle_beats_raw: None,
                    })
                    .unwrap();
                let audio = if frame == 0 { [0.25, -0.5] } else { [0.0; 2] };
                let generator = if frame == 5 { [1.0, -1.0] } else { [0.0; 2] };
                let mixed = runtime
                    .process_track(
                        0,
                        track,
                        &mut chain,
                        TrackFrameInput {
                            audio,
                            generator,
                            offset: frame - start,
                            metered: false,
                        },
                        &mut None,
                    )
                    .unwrap();
                actual.push(runtime.fader(track, 0, None, mixed).unwrap());
            }
            runtime.delays.commit_transaction().unwrap();
            chain.commit_block();
        }
        let mut expected = vec![[0.0; 2]; 24];
        expected[12] = [0.375, -0.5];
        assert_eq!(actual, expected, "block {block}");
    }
}

#[test]
fn zero_latency_printed_branch_still_requires_compensated_routing() {
    let mut f = fixture(&[&[0]], 8);
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: f.tracks[0],
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let mut project = (**revision.arrangement()).clone();
    let ordinary = SignalGraph::prepare_value(&project, &[], f.editor.project(), &[]).unwrap();
    let printed = SignalGraph::prepare_value(&project, &[], f.editor.project(), &[0]).unwrap();
    assert!(!ordinary.needs_runtime());
    assert!(printed.needs_runtime());
    assert!(printed.needs_upstream_frame_routing());
    assert!(!printed.supports_closed_group_stream());
    assert!(!printed.history_compatible(&ordinary));
    project.tracks[0].instrument_bypassed = true;
    let bypassed = SignalGraph::prepare_value(&project, &[], f.editor.project(), &[0]).unwrap();
    assert!(bypassed.needs_runtime());
    assert!(bypassed.tracks[0].generator.is_none());
}

#[test]
fn independent_generator_five_and_audio_prefix_three_align_before_sum() {
    let mut f = fixture(&[&[3]], 32);
    let mut snapshot = f.editor.project().snapshot();
    let next = snapshot.next_id;
    snapshot.next_id += 3;
    let owner = &mut snapshot.tracks[0];
    owner.instrument = Some(hex_project::DeviceSnapshot {
        modulation: Default::default(),
        parent: None,
        automation: Vec::new(),
        comparison: None,
        id: next,
        bypassed: false,
        state: InstrumentDefinition.default_state().unwrap(),
    });
    owner.instrument_position = Some(1);
    let audio_clips = match &owner.content {
        hex_project::TrackContentSnapshot::Hybrid { audio_clips, .. } => audio_clips.clone(),
        _ => panic!("hybrid"),
    };
    owner.content = hex_project::TrackContentSnapshot::Hybrid {
        audio_clips,
        midi_clips: vec![hex_project::MidiClipSnapshot {
            content_view: None,
            active: true,
            playback_offset_raw: 0,
            one_shot_boundary: hex_project::MidiOneShotBoundary::SourceEnd,
            pattern_mode: false,
            generator: None,
            pattern_lengths: Vec::new(),
            volume: hex_project::MidiClipVolume::default(),
            name: "clip".into(),
            flavor: hex_project::ClipFlavor::default(),
            id: next + 1,
            start_raw: 0,
            length_raw: hex_project::BeatTime::ONE.raw(),
            source_length_raw: hex_project::BeatTime::ONE.raw(),
            source_start_raw: 0,
            loop_start_raw: 0,
            loop_end_raw: hex_project::BeatTime::ONE.raw(),
            looping: false,
            notes: vec![hex_project::MidiNoteSnapshot {
                active: true,
                id: next + 2,
                start_raw: 0,
                duration_raw: hex_project::BeatTime::ONE.raw(),
                pitch: 69,
                velocity: 127,
                channel: 0,
                expression: Default::default(),
                expression_points: Vec::new(),
            }],
            expression_lanes: Vec::new(),
        }],
    };
    routed_midi_fixture::separate_midi(&mut snapshot, 0);
    f.editor = Editor::new(
        hex_project::Project::from_legacy_snapshot(snapshot).unwrap(),
        8,
    )
    .unwrap();
    let effects: [&dyn NativeDeviceDefinition; 1] = [&Definition];
    let effects = NativeDeviceRegistry::new(&effects).unwrap();
    let instruments: [&dyn hex_lattice::NativeInstrumentDefinition; 1] = [&InstrumentDefinition];
    let instruments = hex_lattice::NativeInstrumentRegistry::new(&instruments).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_registries(
            f.editor.project(),
            &f.media,
            Arc::new(SineTable::new()),
            None,
            &effects,
            &instruments,
        )
        .unwrap(),
    );
    assert_eq!(revision.arrangement().main_latency_frames(), 5);
    // The analytic generator emits only one impulse at its declared five-frame
    // latency; the 3-frame audio path is aligned to that same output frame.
    let mut expected = vec![[0.0; 2]; 37];
    expected[5] = [0.5, -1.0];
    expected[36] = f.samples[31];
    for block in [1, 3, 7, 17, 64] {
        assert_eq!(
            session(Arc::clone(&revision), 37, block),
            expected,
            "Main block {block}"
        );
        let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        let plan = runtime
            .output_capture_plan(&[crate::OutputCaptureId::Track(f.tracks[0])], block)
            .unwrap();
        let mut output = vec![[0.0; 2]; 37];
        let mut tap = output.clone();
        for (main, track) in output.chunks_mut(block).zip(tap.chunks_mut(block)) {
            let mut captures = [track];
            runtime
                .render_with_capture(main, &mut crate::OutputCapture::new(&plan, &mut captures))
                .unwrap();
        }
        assert_eq!(output, expected, "captured Main block {block}");
        assert_eq!(tap, expected, "track tap block {block}");
    }
    let mut legacy = Renderer::new(revision.arrangement());
    legacy.play();
    let mut output = expected.clone();
    legacy.render(&mut output).unwrap();
    assert_eq!(output, expected);
}

#[test]
fn actual_delay_storage_limit_refuses_before_runtime_allocation() {
    let mut chains = vec![vec![]; 256];
    chains[0] = vec![500; 9];
    let refs: Vec<_> = chains.iter().map(Vec::as_slice).collect();
    let f = fixture(&refs, 8);
    assert!(prepare(&f).is_err());
}

#[test]
fn typed_audio_track_inputs_align_before_prefix_and_preserve_main_capture() {
    let mut f = fixture(&[&[3], &[7]], 17);
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
            source: hex_project::RoutingOwner::Track(f.tracks[1]),
            destination: f.tracks[0],
            gain: 0.5,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    assert_eq!(revision.arrangement().main_latency_frames(), 10);
    let mut expected = vec![[0.0; 2]; 27];
    for (to, source) in expected[10..].iter_mut().zip(&f.samples) {
        *to = [source[0] * 2.5, source[1] * 2.5];
    }
    for partition in [1, 63, 256, 513] {
        assert_eq!(session(Arc::clone(&revision), 27, partition), expected);
    }
    let mut renderer = Renderer::new(revision.arrangement());
    renderer.play();
    let mut actual = expected.clone();
    renderer.render(&mut actual).unwrap();
    assert_eq!(actual, expected);
    let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    let plan = runtime
        .output_capture_plan(
            &[
                crate::OutputCaptureId::Track(f.tracks[0]),
                crate::OutputCaptureId::Track(f.tracks[1]),
            ],
            27,
        )
        .unwrap();
    let mut a = vec![[0.0; 2]; 27];
    let mut b = a.clone();
    let mut outputs = [&mut a[..], &mut b[..]];
    runtime
        .render_with_capture(
            &mut actual,
            &mut crate::OutputCapture::new(&plan, &mut outputs),
        )
        .unwrap();
    assert_eq!(actual, expected);
    assert_eq!(a[10], [0.375, -0.75]);
    assert_eq!(b[10], f.samples[0]);

    // The direct source and its 0.5 feed meet before the three-frame
    // prefix; both the fader tap and Main must retain the aligned transient.
    let mut expected_a = vec![[0.0; 2]; 27];
    let mut expected_b = expected_a.clone();
    for (index, source) in f.samples.iter().enumerate() {
        expected_a[index + 10] = [source[0] * 1.5, source[1] * 1.5];
        expected_b[index + 10] = *source;
    }
    for block in [1, 3, 7, 17] {
        let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        let plan = runtime
            .output_capture_plan(
                &[
                    crate::OutputCaptureId::Track(f.tracks[0]),
                    crate::OutputCaptureId::Track(f.tracks[1]),
                ],
                block,
            )
            .unwrap();
        let mut actual_main = vec![[0.0; 2]; 27];
        let mut actual_a = actual_main.clone();
        let mut actual_b = actual_main.clone();
        for ((main, a), b) in actual_main
            .chunks_mut(block)
            .zip(actual_a.chunks_mut(block))
            .zip(actual_b.chunks_mut(block))
        {
            let mut outputs = [a, b];
            runtime
                .render_with_capture(main, &mut crate::OutputCapture::new(&plan, &mut outputs))
                .unwrap();
        }
        assert_eq!(actual_main, expected, "Main, block {block}");
        assert_eq!(actual_a, expected_a, "track A, block {block}");
        assert_eq!(actual_b, expected_b, "track B, block {block}");
    }
}

#[test]
fn return_to_track_inputs_follow_combined_topology_with_zero_and_positive_latency() {
    for latency in [0, 5] {
        let mut f = fixture(&[&[], &[]], 17);
        let Created::ReturnTrack(bus) = f
            .editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "feed".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: bus,
                    before: None,
                    state: state(latency).unwrap(),
                },
            ))
            .unwrap();
        f.editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track: f.tracks[1],
                return_track: bus,
                gain: 0.5,
            }))
            .unwrap();
        f.editor
            .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
                source: hex_project::RoutingOwner::Return(bus),
                destination: f.tracks[0],
                gain: 0.5,
            }))
            .unwrap();
        let revision = prepare(&f).unwrap();
        let mut expected = vec![[0.0; 2]; 17 + latency as usize];
        for (to, sample) in expected[latency as usize..].iter_mut().zip(&f.samples) {
            *to = [sample[0] * 2.75, sample[1] * 2.75];
        }
        assert_eq!(session(Arc::clone(&revision), expected.len(), 63), expected);
        let mut renderer = Renderer::new(revision.arrangement());
        renderer.play();
        let mut actual = expected.clone();
        renderer.render(&mut actual).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn disabling_input_monitoring_removes_only_the_monitored_copy_of_a_routed_track() {
    use hex_project::{InputMonitoring, RoutingCommand, RoutingOwner};
    let mut f = fixture(&[&[], &[]], 17);
    let [source, destination] = [f.tracks[0], f.tracks[1]];
    f.editor
        .execute(
            RoutingCommand::AssignTrackAudioInput {
                destination,
                source: Some(RoutingOwner::Track(source)),
            }
            .into(),
        )
        .unwrap();
    // Two independent clips, plus the first track monitored through the second.
    for (mode, copies) in [
        (InputMonitoring::Auto, 3.0),
        (InputMonitoring::Off, 2.0),
        (InputMonitoring::Auto, 3.0),
    ] {
        f.editor
            .execute(
                RoutingCommand::SetTrackInputMonitoring {
                    track: destination,
                    mode,
                }
                .into(),
            )
            .unwrap();
        let actual = session(prepare(&f).unwrap(), 17, 7);
        for (frame, sample) in actual.iter().zip(&f.samples) {
            assert_eq!(*frame, [sample[0] * copies, sample[1] * copies], "{mode:?}");
        }
        assert_eq!(f.editor.project().audio_feeds().len(), 1);
    }
}

#[test]
fn changing_an_input_with_delayed_audio_cannot_reuse_the_old_delay_bank() {
    let mut f = fixture(&[&[7], &[], &[]], 256);
    let [slow, fast, destination] = [f.tracks[0], f.tracks[1], f.tracks[2]];
    let mut route = |source| {
        f.editor
            .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
                source: hex_project::RoutingOwner::Track(source),
                destination,
                gain: 1.0,
            }))
            .unwrap();
        let revision = prepare(&f).unwrap();
        SignalRuntime::new(Arc::clone(
            revision.arrangement().signal_graph.as_ref().unwrap(),
        ))
        .unwrap()
    };
    let single = route(slow);
    let mixed = route(fast);
    // The second feed waits seven samples to align with the first. Even
    // though all node arrivals are unchanged, that ring cannot be dropped.
    assert!(!single.can_copy_from(&mixed, None));
    assert!(!mixed.can_copy_from(&single, None));
}

#[test]
fn audio_feed_gain_only_handoff_preserves_pending_samples_and_updates_new_source_gain() {
    let mut f = fixture(&[&[3], &[7]], 17);
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
            source: hex_project::RoutingOwner::Track(f.tracks[1]),
            destination: f.tracks[0],
            gain: 0.5,
        }))
        .unwrap();
    let mut old = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
    old.apply(SessionPlaybackCommand::Play).unwrap();
    old.render(&mut [[0.0; 2]; 4]).unwrap();
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
            source: hex_project::RoutingOwner::Track(f.tracks[1]),
            destination: f.tracks[0],
            gain: 1.0,
        }))
        .unwrap();
    let mut next = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
    next.try_inherit_state_from(&mut old).unwrap();
    let mut pcm = [[0.0; 2]; 23];
    next.render(&mut pcm).unwrap();
    // The source impulse is still upstream of the feed boundary when the edit lands.
    assert_eq!(pcm[6], [0.75, -1.5]);
    assert_eq!(pcm[22], [-0.375, 1.125]);
}

/// Control-owned construction and buffers stay outside the timed render scope.
/// This throughput benchmark does not measure native callback deadlines.
#[test]
#[ignore = "release throughput evidence; run explicitly with --release --ignored --nocapture"]
fn profile_real_compensated_and_routed_graph() {
    use std::time::Instant;
    for (label, delays, routed, grouped) in [
        ("dry", [&[][..], &[][..]], false, false),
        ("compensated", [&[][..], &[7][..]], false, false),
        ("routed", [&[3][..], &[7][..]], true, false),
        ("grouped", [&[][..], &[][..]], false, true),
    ] {
        let mut f = fixture(&delays, 48000);
        // Keep authored source traversal and nonzero input active for the whole
        // warmup and measured interval, including the last timing sample.
        for (index, sample) in f.samples.iter_mut().enumerate() {
            *sample = [
                (index as f32 * 0.013).sin() * 0.1,
                (index as f32 * 0.017).cos() * 0.1,
            ];
        }
        for audio in f.media.values_mut() {
            *audio = Audio::new(48000, f.samples.clone()).unwrap();
        }
        for &track in &f.tracks {
            let clip = f.editor.project().track(track).unwrap().clips()[0].id();
            f.editor
                .execute(Command::from(hex_project::ClipCommand::SetClipLooping {
                    clip,
                    looping: true,
                }))
                .unwrap();
            f.editor
                .execute(Command::from(hex_project::ClipCommand::TrimClip {
                    clip,
                    start: 0,
                    duration: 500000,
                    source_offset: 0,
                    source_length: 48000,
                }))
                .unwrap();
        }
        if routed {
            f.editor
                .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
                    source: hex_project::RoutingOwner::Track(f.tracks[1]),
                    destination: f.tracks[0],
                    gain: 0.5,
                }))
                .unwrap();
        }
        if grouped {
            f.editor
                .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                    tracks: hex_project::TrackSelectionIds::new(&f.tracks).unwrap(),
                    name: "group".into(),
                }))
                .unwrap();
        }
        let mut runtime = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        let mut block = [[0.0; 2]; 256];
        for _ in 0..32 {
            runtime.render(&mut block).unwrap();
        }
        let mut samples = [0u128; 101];
        for sample in &mut samples {
            let start = Instant::now();
            for _ in 0..16 {
                runtime.render(&mut block).unwrap();
                std::hint::black_box(&block);
            }
            *sample = start.elapsed().as_nanos();
        }
        samples.sort_unstable();
        let frames = 16.0 * 256.0;
        println!(
            "{label}: rate=48000 tracks={} block=256 warmup=8192 samples=101 median_ns_per_frame={:.2} p99_ns_per_frame={:.2} median_frames_per_second={:.0}",
            if grouped { 3 } else { 2 },
            samples[50] as f64 / frames,
            samples[99] as f64 / frames,
            frames * 1e9 / samples[50] as f64
        );
    }
}

#[test]
fn compensated_stopped_and_live_handoffs_reject_rate_change_without_touching_donor() {
    for playing in [false, true] {
        let f = fixture_at_rate(&[&[7]], 17, 44100);
        let other = fixture(&[&[7]], 17);
        let revision = prepare(&f).unwrap();
        let mut old = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut reference = SessionPlayback::new(revision).unwrap();
        if playing {
            old.apply(SessionPlaybackCommand::Play).unwrap();
            reference.apply(SessionPlaybackCommand::Play).unwrap();
            old.render(&mut [[0.0; 2]; 4]).unwrap();
            reference.render(&mut [[0.0; 2]; 4]).unwrap();
        }
        let mut candidate = SessionPlayback::new(prepare(&other).unwrap()).unwrap();
        assert_eq!(
            candidate.try_inherit_state_from(&mut old),
            Err(crate::SessionPlaybackError::RevisionSampleRateMismatch)
        );
        assert_eq!(old.performance_frame(), if playing { 4 } else { 0 });
        old.apply(SessionPlaybackCommand::Play).unwrap();
        reference.apply(SessionPlaybackCommand::Play).unwrap();
        let mut actual = [[0.0; 2]; 24];
        let mut expected = actual;
        old.render(&mut actual).unwrap();
        reference.render(&mut expected).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn zero_latency_audio_feed_and_device_insertion_adopt_fresh_empty_delay_layouts_live() {
    let mut f = fixture(&[&[], &[]], 17);
    let mut old = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
    old.apply(SessionPlaybackCommand::Play).unwrap();
    old.render(&mut [[0.0; 2]; 4]).unwrap();
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
            source: hex_project::RoutingOwner::Track(f.tracks[1]),
            destination: f.tracks[0],
            gain: 0.5,
        }))
        .unwrap();
    let mut routed = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
    routed.try_inherit_state_from(&mut old).unwrap();
    assert_eq!(routed.performance_frame(), 4);
    assert_eq!(
        routed
            .prepared_revision()
            .arrangement()
            .main_latency_frames(),
        0
    );
    routed.render(&mut [[0.0; 2]; 4]).unwrap();
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: f.tracks[0],
            before: None,
            state: state(0).unwrap(),
        }))
        .unwrap();
    let mut inserted = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
    inserted.try_inherit_state_from(&mut routed).unwrap();
    let mut actual = [[0.0; 2]; 9];
    inserted.render(&mut actual).unwrap();
    for (offset, frame) in actual.iter().enumerate() {
        let sample = f.samples[8 + offset];
        assert_eq!(*frame, [sample[0] * 2.5, sample[1] * 2.5]);
    }
}

#[test]
fn zero_latency_device_edits_preserve_track_compensation_history() {
    for partition in [1, 257] {
        let mut f = fixture(&[&[7], &[]], 1024);
        let revision = prepare(&f).unwrap();
        assert_eq!(revision.arrangement().main_latency_frames(), 7);
        let mut donor = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut oracle = SessionPlayback::new(revision).unwrap();
        for runtime in [&mut donor, &mut oracle] {
            runtime.apply(SessionPlaybackCommand::Play).unwrap();
            runtime.render(&mut [[0.0; 2]; 32]).unwrap();
        }
        let Created::Device(device) = f
            .editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: f.tracks[1],
                before: None,
                state: state(0).unwrap(),
            }))
            .unwrap()
        else {
            panic!("device");
        };
        for remove in [false, true] {
            if remove {
                f.editor
                    .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
                        device,
                    )))
                    .unwrap();
            }
            let mut candidate = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
            candidate.try_inherit_state_from(&mut donor).unwrap();
            let mut actual = [[0.0; 2]; 257];
            let mut expected = actual;
            for chunk in actual.chunks_mut(partition) {
                candidate.render(chunk).unwrap();
            }
            for chunk in expected.chunks_mut(partition) {
                oracle.render(chunk).unwrap();
            }
            assert_eq!(actual, expected, "partition={partition} remove={remove}");
            donor = candidate;
        }
    }
}

#[test]
fn routed_tempo_edit_keeps_the_current_beat_and_queued_pcm() {
    for latency in [0, 7] {
        let mut f = fixture(&[&[latency], &[]], 17);
        f.editor
            .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
                source: hex_project::RoutingOwner::Track(f.tracks[1]),
                destination: f.tracks[0],
                gain: 0.5,
            }))
            .unwrap();
        let revision = prepare(&f).unwrap();
        let mut old = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut reference = SessionPlayback::new(revision).unwrap();
        for runtime in [&mut old, &mut reference] {
            runtime.apply(SessionPlaybackCommand::Play).unwrap();
            runtime.render(&mut [[0.0; 2]; 4]).unwrap();
        }
        let beat = f.editor.project().tempo_map().frame_to_beat(4).unwrap();
        f.editor
            .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                beat: hex_project::BeatTime::ZERO,
                tempo: hex_project::Tempo::new(90_000_000).unwrap(),
            }))
            .unwrap();
        let new_revision = prepare(&f).unwrap();
        let mut candidate = SessionPlayback::new(Arc::clone(&new_revision)).unwrap();
        candidate.try_inherit_state_from(&mut old).unwrap();
        let mapped = f.editor.project().tempo_map().beat_to_frame(beat).unwrap();
        assert_eq!(candidate.arrangement_frame(), mapped);
        assert_eq!(candidate.performance_frame(), 4);

        let mut expected = [[0.0; 2]; 24];
        let mut fresh = SessionPlayback::new(new_revision).unwrap();
        fresh.play_from(mapped).unwrap();
        fresh.render(&mut expected).unwrap();
        // Previously queued audio still sounds through the original routing.
        let kept = usize::try_from(latency).unwrap();
        reference.render(&mut expected[..kept]).unwrap();
        let mut actual = [[0.0; 2]; 24];
        candidate.render(&mut actual).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn delayed_origin_clock_reports_source_performance_and_transport_without_guesses() {
    use hex_lattice::NativeInstrumentClock;
    let unknown = OriginClock(None);
    assert_eq!(unknown.performance_frame_at_offset(0), None);
    assert_eq!(unknown.transport_is_running(), None);
    let source = TransportStamp {
        authored_clock_epoch: None,
        tempo_micro_bpm: Some(123_000_000),
        performance_frame: 900,
        transport_is_running: true,
        arrangement_frame: 12,
        loop_pass: 7,
        performance_beat_raw: 5 << 32,
        arrangement_beat_raw: Some(1 << 32),
        meter: None,
        cycle_beats_raw: None,
    };
    let clock = OriginClock(Some(&source));
    assert_eq!(clock.tempo_micro_bpm_at_offset(0), Some(123_000_000));
    assert_eq!(clock.tempo_micro_bpm_at_offset(1), None);
    assert_eq!(unknown.tempo_micro_bpm_at_offset(0), None);
    assert_eq!(clock.performance_frame_at_offset(0), Some(900));
    assert_eq!(clock.arrangement_frame_at_offset(0), Some(12));
    assert_eq!(clock.loop_pass_at_offset(0), Some(7));
    assert_eq!(clock.beat_at_offset(0), Some(5 << 32));
    assert_eq!(clock.arrangement_beat_at_offset(0), Some(1 << 32));
    assert_eq!(clock.transport_is_running(), Some(true));
    assert_eq!(clock.performance_frame_at_offset(1), None);
    let unavailable_beat = OriginClock(Some(&TransportStamp {
        arrangement_beat_raw: None,
        ..source
    }));
    assert_eq!(unavailable_beat.arrangement_beat_at_offset(0), None);
    assert_eq!(unavailable_beat.arrangement_frame_at_offset(0), Some(12));
    assert_eq!(unavailable_beat.beat_at_offset(0), Some(5 << 32));
    let stopped = OriginClock(Some(&TransportStamp {
        transport_is_running: false,
        ..source
    }));
    assert_eq!(stopped.transport_is_running(), Some(false));
    assert_eq!(stopped.performance_frame_at_offset(0), None);
    assert_eq!(stopped.beat_at_offset(0), Some(5 << 32));
}

#[test]
fn main_review_serial_latency_reports_final_output_without_moving_pre_main_capture() {
    let mut f = fixture(&[&[], &[7]], 300);
    for delay in [3, 5] {
        f.editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: state(delay).unwrap(),
                },
            ))
            .unwrap();
    }
    f.editor
        .execute(Command::from(hex_project::TrackCommand::MasterGain {
            gain: 0.5,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    eprintln!(
        "actual Project layout {} bytes; pre-Main 7 + Main 3 + Main 5 = final 15",
        size_of::<Project>()
    );
    assert_eq!(
        revision
            .arrangement()
            .signal_graph
            .as_ref()
            .unwrap()
            .main_latency(),
        7,
        "upstream alignment stays at pre-Main merge"
    );
    assert_eq!(
        revision.arrangement().main_latency_frames(),
        15,
        "causal report includes serial Main processing"
    );
    let mut expected = vec![[0.0; 2]; 315];
    expected[15..].copy_from_slice(&f.samples);
    for partition in [1, 63, 256] {
        assert_eq!(session(Arc::clone(&revision), 315, partition), expected);
    }
    let mut renderer = Renderer::new(revision.arrangement());
    renderer.play();
    let mut rendered = vec![[0.0; 2]; 315];
    renderer.render(&mut rendered).unwrap();
    assert_eq!(rendered, expected, "Main serial DSP/master executes once");
    let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    let ids: Vec<_> = f
        .tracks
        .iter()
        .copied()
        .map(crate::OutputCaptureId::Track)
        .collect();
    let plan = runtime.output_capture_plan(&ids, 315).unwrap();
    let mut main = vec![[0.0; 2]; 315];
    let mut a = main.clone();
    let mut b = main.clone();
    let mut views = [&mut a[..], &mut b[..]];
    let mut capture = crate::OutputCapture::new(&plan, &mut views);
    runtime
        .render_with_capture(&mut main, &mut capture)
        .unwrap();
    assert_eq!(main, expected);
    for output in 0..2 {
        for index in 0..315 {
            assert_eq!(
                capture.output(output).unwrap()[index],
                if (7..307).contains(&index) {
                    f.samples[index - 7]
                } else {
                    [0.0; 2]
                },
                "Track taps/stems retain pre-Main seven-frame alignment"
            );
        }
    }
}

#[test]
fn main_review_unknown_latency_refuses_before_candidate_publication() {
    let mut f = fixture(&[&[]], 8);
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: state(u32::MAX).unwrap(),
            },
        ))
        .unwrap();
    let before = f.editor.project().clone();
    assert!(
        prepare(&f).is_err(),
        "enabled unknown Main latency must refuse"
    );
    assert_eq!(f.editor.project(), &before);
    let id = before.main_devices()[0].id();
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device: id,
            bypassed: true,
        }))
        .unwrap();
    let bypassed = prepare(&f).unwrap();
    assert_eq!(bypassed.arrangement().main_latency_frames(), 0);
    assert!(
        bypassed
            .arrangement()
            .signal_graph
            .as_ref()
            .is_some_and(|graph| !graph.needs_runtime())
    );
    assert_eq!(session(bypassed, 8, 3), f.samples);
}

#[test]
fn main_review_cumulative_latency_limit_includes_upstream_and_serial_main() {
    let mut f = fixture(&[&[1]], 8);
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: state(MAX_COMPENSATION_FRAMES).unwrap(),
            },
        ))
        .unwrap();
    let before = f.editor.project().clone();
    assert!(
        prepare(&f).is_err(),
        "valid separate paths must refuse when final cumulative arrival exceeds cap"
    );
    assert_eq!(f.editor.project(), &before);
}

#[test]
fn main_review_main_only_delay_retains_fast_pre_main_path_and_bypass() {
    for sample_rate in [44_100, 48_000, 96_000] {
        main_review_main_only_delay_retains_fast_pre_main_path_and_bypass_at_rate(sample_rate);
    }
}

fn main_review_main_only_delay_retains_fast_pre_main_path_and_bypass_at_rate(sample_rate: u32) {
    let mut f = fixture_at_rate(&[&[]], 8, sample_rate);
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: state(3).unwrap(),
            },
        ))
        .unwrap();
    let revision = prepare(&f).unwrap();
    assert!(
        revision
            .arrangement()
            .signal_graph
            .as_ref()
            .unwrap()
            .main_latency()
            == 0,
        "Main clock history must not add upstream alignment delay"
    );
    assert_eq!(revision.arrangement().main_latency_frames(), 3);
    let mut expected = vec![[0.0; 2]; 11];
    expected[3..].copy_from_slice(&f.samples);
    assert_eq!(session(revision, 11, 2), expected);
    let id = f.editor.project().main_devices()[0].id();
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device: id,
            bypassed: true,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    assert_eq!(revision.arrangement().main_latency_frames(), 0);
    assert_eq!(session(revision, 8, 3), f.samples);
    assert_eq!(
        Project::new(sample_rate, vec![])
            .unwrap()
            .main_latency_frames(),
        0
    );
}

#[test]
fn main_review_known_latency_handoff_preserves_history_and_refuses_changed_runtime_layout() {
    let mut f = fixture(&[&[]], 32);
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: state(3).unwrap(),
            },
        ))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let mut old = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut oracle = SessionPlayback::new(revision).unwrap();
    old.apply(SessionPlaybackCommand::Play).unwrap();
    oracle.apply(SessionPlaybackCommand::Play).unwrap();
    old.render(&mut [[0.0; 2]; 2]).unwrap();
    oracle.render(&mut [[0.0; 2]; 2]).unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::MasterGain {
            gain: 0.5,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    assert_eq!(revision.arrangement().main_latency_frames(), 3);
    let mut candidate = SessionPlayback::new(revision).unwrap();
    candidate.try_inherit_state_from(&mut old).unwrap();
    let mut expected = [[0.0; 2]; 6];
    let mut actual = expected;
    oracle.render(&mut expected).unwrap();
    candidate.render(&mut actual).unwrap();
    assert_eq!(
        actual,
        expected.map(|f| [f[0] * 0.5, f[1] * 0.5]),
        "Main delay history remains warm"
    );
    let device = f.editor.project().main_devices()[0].id();
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: state(5).unwrap(),
            },
        ))
        .unwrap();
    let mut changed = SessionPlayback::new(prepare(&f).unwrap()).unwrap();
    let positions = (
        candidate.performance_frame(),
        candidate.arrangement_frame(),
        candidate.playing(),
    );
    assert!(
        changed.try_inherit_state_from(&mut candidate).is_err(),
        "existing native history preflight refuses incompatible delay storage"
    );
    assert_eq!(
        (
            candidate.performance_frame(),
            candidate.arrangement_frame(),
            candidate.playing()
        ),
        positions,
        "refused handoff preserves old transport"
    );
}

#[test]
fn nested_default_outputs_sum_once_through_each_group() {
    let mut f = fixture(&[&[], &[]], 8);
    let Created::Track(inner) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&f.tracks).unwrap(),
            name: "inner".into(),
        }))
        .unwrap()
    else {
        panic!("inner group")
    };
    let Created::Track(outer) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[inner]).unwrap(),
            name: "outer".into(),
        }))
        .unwrap()
    else {
        panic!("outer group")
    };
    let canonical = f.editor.project();
    let mut tracks = Vec::new();
    for row in canonical.tracks() {
        let clips = if f.tracks.contains(&row.id()) {
            vec![
                crate::Clip::new(Audio::new(48000, f.samples.clone()).unwrap(), 0, 8, false)
                    .unwrap(),
            ]
        } else {
            Vec::new()
        };
        let gain = if row.id() == inner {
            0.5
        } else if row.id() == outer {
            0.25
        } else {
            1.0
        };
        let mut track = Track::new(clips, gain, false).unwrap();
        track.track_id = Some(row.id());
        tracks.push(track);
    }
    let mut project = Project::new(48000, tracks).unwrap();
    project.signal_graph = SignalGraph::prepare(&project, &[], canonical).unwrap();
    project.tempo_map = Some(canonical.tempo_map().clone());
    let mut renderer = Renderer::new(&project);
    renderer.play();
    let mut actual = [[0.0; 2]; 8];
    renderer.render(&mut actual).unwrap();
    for (actual, source) in actual.iter().zip(&f.samples) {
        assert_eq!(*actual, [source[0] * 0.25, source[1] * 0.25]);
    }
    drop(renderer);
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
            source: hex_project::RoutingOwner::Track(f.tracks[0]),
            destination: inner,
            gain: 0.5,
        }))
        .unwrap();
    project.signal_graph = SignalGraph::prepare(&project, &[], f.editor.project()).unwrap();
    let mut renderer = Renderer::new(&project);
    renderer.play();
    renderer.render(&mut actual).unwrap();
    for (actual, source) in actual.iter().zip(&f.samples) {
        assert_eq!(*actual, [source[0] * 0.3125, source[1] * 0.3125]);
    }
}

#[test]
fn compiled_nested_groups_process_shared_effect_gain_and_captures_once() {
    let mut f = fixture(&[&[], &[]], 8);
    let Created::Track(inner) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&f.tracks).unwrap(),
            name: "inner".into(),
        }))
        .unwrap()
    else {
        panic!("inner group")
    };
    let Created::Track(outer) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[inner]).unwrap(),
            name: "outer".into(),
        }))
        .unwrap()
    else {
        panic!("outer group")
    };
    f.editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track: inner,
            gain: 0.5,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track: outer,
            gain: 0.25,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: inner,
            before: None,
            state: state(3).unwrap(),
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let mut expected = vec![[0.0; 2]; 11];
    for (out, source) in expected[3..].iter_mut().zip(&f.samples) {
        *out = [source[0] * 0.25, source[1] * 0.25];
    }
    for partition in [1, 3, 11] {
        assert_eq!(session(Arc::clone(&revision), 11, partition), expected);
    }
    let mut renderer = Renderer::new(revision.arrangement());
    renderer.play();
    let mut output = [[0.0; 2]; 11];
    renderer.render(&mut output).unwrap();
    assert_eq!(output.as_slice(), expected);
    let mut runtime = SessionPlayback::new(revision).unwrap();
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    let plan = runtime
        .output_capture_plan(
            &[
                crate::OutputCaptureId::Track(inner),
                crate::OutputCaptureId::Track(outer),
            ],
            11,
        )
        .unwrap();
    let mut main = [[0.0; 2]; 11];
    let mut group_capture = main;
    let mut outer_capture = main;
    let mut buffers: [&mut [Frame]; 2] = [&mut group_capture, &mut outer_capture];
    let mut capture = crate::OutputCapture::new(&plan, &mut buffers);
    runtime
        .render_with_capture(&mut main, &mut capture)
        .unwrap();
    for (index, frame) in expected.iter().enumerate() {
        assert_eq!(capture.output(0).unwrap()[index], frame.map(|x| x * 4.0));
        assert_eq!(capture.output(1).unwrap()[index], *frame);
        assert_eq!(main[index], *frame);
    }
}

#[test]
fn compiled_group_default_and_additive_feed_preserve_independent_return_send() {
    let mut f = fixture(&[&[], &[]], 8);
    let Created::Track(group) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&f.tracks).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    f.editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track: group,
            gain: 0.5,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
            source: hex_project::RoutingOwner::Track(f.tracks[0]),
            destination: group,
            gain: 0.5,
        }))
        .unwrap();
    let Created::ReturnTrack(bus) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: f.tracks[0],
            return_track: bus,
            gain: 0.5,
        }))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let output = session(revision, 8, 3);
    for (actual, source) in output.iter().zip(&f.samples) {
        // Two children plus the explicit half feed through the group, and a
        // separate half send to Return: 2.5 * 0.5 + 0.5 = 1.75.
        assert_eq!(*actual, [source[0] * 1.75, source[1] * 1.75]);
    }
    f.editor
        .execute(Command::from(hex_project::TrackCommand::Balance {
            track: group,
            balance: 0.5,
        }))
        .unwrap();
    let output = session(prepare(&f).unwrap(), 8, 3);
    for (actual, source) in output.iter().zip(&f.samples) {
        assert_eq!(*actual, [source[0] * 1.125, source[1] * 1.75]);
    }
    f.editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: group,
            muted: true,
        }))
        .unwrap();
    let output = session(prepare(&f).unwrap(), 8, 3);
    for (actual, source) in output.iter().zip(&f.samples) {
        assert_eq!(*actual, [source[0] * 0.5, source[1] * 0.5]);
    }
}

#[test]
fn compiled_group_solo_and_unmute_open_only_the_selected_path() {
    let mut f = fixture(&[&[], &[], &[]], 8);
    let Created::Track(group) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&f.tracks[..2]).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSoloTracks {
            tracks: hex_project::TrackSelectionIds::new(&[group]).unwrap(),
            exclusive: true,
        }))
        .unwrap();
    let output = session(prepare(&f).unwrap(), 8, 3);
    for (actual, source) in output.iter().zip(&f.samples) {
        assert_eq!(*actual, [source[0] * 2.0, source[1] * 2.0]);
    }
    assert!(!f.editor.project().track(f.tracks[0]).unwrap().soloed());
    assert!(!f.editor.project().track(f.tracks[1]).unwrap().soloed());
    // A soloed child must pass through the group even if every track was muted.
    f.editor
        .execute(
            hex_project::TrackCommand::ToggleTracksMute(
                hex_project::TrackSelectionIds::new(&[
                    group,
                    f.tracks[0],
                    f.tracks[1],
                    f.tracks[2],
                ])
                .unwrap(),
            )
            .into(),
        )
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSoloTracks {
            tracks: hex_project::TrackSelectionIds::new(&[f.tracks[0]]).unwrap(),
            exclusive: true,
        }))
        .unwrap();
    let output = session(prepare(&f).unwrap(), 8, 3);
    assert_eq!(output, f.samples);
    assert!(!f.editor.project().track(group).unwrap().muted());
    f.editor
        .execute(hex_project::TrackCommand::ClearAllSolos.into())
        .unwrap();
    assert_eq!(session(prepare(&f).unwrap(), 8, 3), [[0.0; 2]; 8]);
    f.editor
        .execute(hex_project::TrackCommand::ToggleMute(group).into())
        .unwrap();
    f.editor
        .execute(hex_project::TrackCommand::ToggleMute(f.tracks[0]).into())
        .unwrap();
    assert_eq!(session(prepare(&f).unwrap(), 8, 3), f.samples);
}

#[test]
fn delayed_group_solo_and_mute_preserve_main_and_capture_across_blocks() {
    for sample_rate in [44_100, 48_000, 96_000] {
        delayed_group_solo_and_mute_preserve_main_and_capture_across_blocks_at_rate(sample_rate);
    }
}

fn delayed_group_solo_and_mute_preserve_main_and_capture_across_blocks_at_rate(sample_rate: u32) {
    let mut f = fixture_at_rate(&[&[], &[], &[]], 8, sample_rate);
    let Created::Track(group) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&f.tracks[..2]).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: group,
            before: None,
            state: state(3).unwrap(),
        }))
        .unwrap();
    // Keep the outside track silent when solo clears so the group is isolated.
    f.editor
        .execute(hex_project::TrackCommand::ToggleMute(f.tracks[2]).into())
        .unwrap();
    let solo = |id| hex_project::TrackCommand::ToggleSolo {
        track: id,
        exclusive: true,
    };
    for (command, factor) in [
        (solo(group), 2.0),
        (solo(f.tracks[0]), 1.0),
        // An active child solo overrides a subsequent group mute until solo clears.
        (hex_project::TrackCommand::ToggleMute(group), 1.0),
        (hex_project::TrackCommand::ClearAllSolos, 0.0),
    ] {
        f.editor.execute(command.into()).unwrap();
        let muted = f.editor.project().track(group).unwrap().muted();
        let revision = prepare(&f).unwrap();
        assert_eq!(revision.arrangement().main_latency_frames(), 3);
        let mut expected = vec![[0.0; 2]; 11];
        for (index, source) in f.samples.iter().enumerate() {
            expected[index + 3] = [source[0] * factor, source[1] * factor];
        }
        for block in [1, 3, 7, 17] {
            let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
            runtime.apply(SessionPlaybackCommand::Play).unwrap();
            let plan = runtime
                .output_capture_plan(&[crate::OutputCaptureId::Track(group)], block)
                .unwrap();
            let mut main = vec![[0.0; 2]; 11];
            let mut group_tap = main.clone();
            for (main_chunk, tap_chunk) in main.chunks_mut(block).zip(group_tap.chunks_mut(block)) {
                let mut outputs = [tap_chunk];
                runtime
                    .render_with_capture(
                        main_chunk,
                        &mut crate::OutputCapture::new(&plan, &mut outputs),
                    )
                    .unwrap();
            }
            assert_eq!(
                main, expected,
                "Main rate={sample_rate}, muted={muted}, block={block}"
            );
            assert_eq!(
                group_tap, expected,
                "group rate={sample_rate}, muted={muted}, block={block}"
            );
        }
    }
}

#[test]
fn group_gain_automation_tracks_delayed_content_across_render_partitions() {
    let mut f = fixture(&[&[]], 8);
    let Created::Track(group) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&f.tracks).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: group,
            before: None,
            state: state(3).unwrap(),
        }))
        .unwrap();
    let beat = f.editor.project().tempo_map().frame_to_beat(3).unwrap();
    f.editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track: group,
                points: vec![
                    hex_project::GainPoint {
                        incoming_gain: None,
                        beat: hex_project::BeatTime::ZERO,
                        gain: 0.5,
                        outgoing: hex_project::GainInterpolation::Step,
                    },
                    hex_project::GainPoint {
                        incoming_gain: None,
                        beat,
                        gain: 1.0,
                        outgoing: hex_project::GainInterpolation::Step,
                    },
                ],
            },
        ))
        .unwrap();
    let revision = prepare(&f).unwrap();
    let whole = session(Arc::clone(&revision), 11, 11);
    assert_eq!(whole, session(revision, 11, 1));
    assert_eq!(whole[3], f.samples[0].map(|value| value * 0.5));
    assert_eq!(whole[10], f.samples[7]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompressorDestination {
    Track,
    Return,
    Main,
}

fn insert_test_compressor(
    f: &mut Fixture,
    destination: CompressorDestination,
) -> hex_project::DeviceId {
    let state = hex_devices::compressor::COMPRESSOR_DEFINITION
        .default_state()
        .unwrap();
    insert_keyed_test_effect(f, destination, state)
}

fn insert_keyed_test_effect(
    f: &mut Fixture,
    destination: CompressorDestination,
    state: NativeDeviceState,
) -> hex_project::DeviceId {
    let main = f.tracks[0];
    let insert = match destination {
        CompressorDestination::Track => Command::from(hex_project::DeviceCommand::InsertDevice {
            track: main,
            before: None,
            state,
        }),
        CompressorDestination::Return => {
            let Created::ReturnTrack(return_track) = f
                .editor
                .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                    name: "parallel".into(),
                }))
                .unwrap()
            else {
                panic!("return");
            };
            f.editor
                .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                    track: main,
                    return_track,
                    gain: 1.0,
                }))
                .unwrap();
            Command::from(hex_project::DeviceCommand::InsertReturnDevice {
                return_track,
                before: None,
                state,
            })
        }
        CompressorDestination::Main => {
            Command::from(hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            })
        }
    };
    let Created::Device(device) = f.editor.execute(insert).unwrap() else {
        panic!("compressor");
    };
    device
}

fn prepare_with_compressor(f: &Fixture) -> Arc<PreparedRevision> {
    let definitions: [&dyn NativeDeviceDefinition; 2] =
        [&Definition, &hex_devices::compressor::COMPRESSOR_DEFINITION];
    let effects = NativeDeviceRegistry::new(&definitions).unwrap();
    let instruments = hex_devices::native_instrument_registry().unwrap();
    Arc::new(
        PreparedRevision::prepare_with_registries(
            f.editor.project(),
            &f.media,
            Arc::new(SineTable::new()),
            None,
            &effects,
            &instruments,
        )
        .unwrap(),
    )
}

#[test]
fn compressor_sidechain_aligns_independent_key_and_main_in_both_renderers() {
    const FRAMES: usize = 1_024;
    const DELAY: usize = 7;
    let render = |destination: CompressorDestination, key_late: bool, connected: bool| {
        let delay = [DELAY as u32];
        let mut f = if key_late {
            fixture(&[&[], &delay], FRAMES)
        } else {
            fixture(&[&delay, &[]], FRAMES)
        };
        let main = f.tracks[0];
        let key = f.tracks[1];
        for (track, samples) in [
            (main, vec![[0.0625, -0.03125]; FRAMES]),
            (key, vec![[0.0, 0.75]; FRAMES]),
        ] {
            let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
            f.media.insert(asset, Audio::new(48_000, samples).unwrap());
        }
        let device = insert_test_compressor(&mut f, destination);
        if connected {
            f.editor
                .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
                    device,
                    source: Some(key),
                }))
                .unwrap();
        }
        let revision = prepare_with_compressor(&f);
        assert_eq!(revision.arrangement().main_latency_frames(), DELAY as u32);
        let expected = session(Arc::clone(&revision), FRAMES + DELAY, 17);
        assert_eq!(&expected[..DELAY], &[[0.0; 2]; DELAY]);
        assert_eq!(
            session(Arc::clone(&revision), FRAMES + DELAY, 256),
            expected
        );
        let mut legacy = vec![[0.0; 2]; FRAMES + DELAY];
        let mut renderer = Renderer::new(revision.arrangement());
        renderer.play();
        renderer.render(&mut legacy).unwrap();
        assert_eq!(legacy, expected);
        if connected && key_late && destination == CompressorDestination::Track {
            let seek = |warm| {
                let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
                if warm {
                    playback.apply(SessionPlaybackCommand::Play).unwrap();
                    playback.render(&mut [[0.0; 2]; 768]).unwrap();
                }
                playback.apply(SessionPlaybackCommand::Seek(201)).unwrap();
                playback.apply(SessionPlaybackCommand::Play).unwrap();
                let mut pcm = [[0.0; 2]; 128];
                playback.render(&mut pcm).unwrap();
                pcm
            };
            assert_eq!(seek(false), seek(true));

            f.editor
                .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 17,
                    end: 397,
                    enabled: true,
                }))
                .unwrap();
            let looping = prepare_with_compressor(&f);
            assert_eq!(
                session(Arc::clone(&looping), FRAMES, 1),
                session(looping, FRAMES, 63)
            );
        }
        expected
    };

    for destination in [
        CompressorDestination::Track,
        CompressorDestination::Return,
        CompressorDestination::Main,
    ] {
        let delayed_key = render(destination, true, true);
        assert_eq!(delayed_key, render(destination, false, true));
        let internal = render(destination, true, false);
        assert_ne!(
            delayed_key[900], internal[900],
            "destination {destination:?}"
        );
    }
}

#[test]
fn empty_track_edits_retain_compensated_sidechain_history() {
    const CUT: usize = 768;
    const BLOCK: usize = 257;
    for destination in [
        CompressorDestination::Track,
        CompressorDestination::Return,
        CompressorDestination::Main,
    ] {
        for partition in [1, BLOCK] {
            let mut f = fixture(&[&[], &[7], &[]], 2_048);
            let [main, key, alternate] = f.tracks.as_slice() else {
                panic!("tracks")
            };
            let (main, key, alternate) = (*main, *key, *alternate);
            for (track, frame) in [
                (main, [0.0625, -0.03125]),
                (key, [0.0, 0.75]),
                (alternate, [0.0; 2]),
            ] {
                let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
                f.media
                    .insert(asset, Audio::new(48_000, vec![frame; 2_048]).unwrap());
            }
            let device = insert_test_compressor(&mut f, destination);
            let unkeyed = session(prepare_with_compressor(&f), CUT + 1, BLOCK);
            f.editor
                .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
                    device,
                    source: Some(key),
                }))
                .unwrap();
            let original = prepare_with_compressor(&f);
            assert_eq!(original.arrangement().main_latency_frames(), 7);
            let expected = session(Arc::clone(&original), CUT + BLOCK * 2, BLOCK);
            assert_ne!(expected[CUT], unkeyed[CUT], "active sidechain");

            let mut current = SessionPlayback::new(original).unwrap();
            current.apply(SessionPlaybackCommand::Play).unwrap();
            let mut warm = [[0.0; 2]; CUT];
            current.render(&mut warm).unwrap();
            assert_eq!(&warm, &expected[..CUT]);
            let insert = || {
                Command::from(hex_project::TrackCommand::InsertTrack {
                    name: "empty".into(),
                    before_track: Some(main),
                })
            };
            let Created::Track(empty) = f.editor.execute(insert()).unwrap() else {
                panic!("empty track");
            };
            for (index, expected) in expected[CUT..].chunks_exact(BLOCK).enumerate() {
                if index == 1 {
                    f.editor
                        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(empty)))
                        .unwrap();
                }
                let mut next = SessionPlayback::new(prepare_with_compressor(&f)).unwrap();
                next.try_inherit_state_from(&mut current).unwrap();
                let mut actual = [[0.0; 2]; BLOCK];
                for chunk in actual.chunks_mut(partition) {
                    next.render(chunk).unwrap();
                }
                for (frame, (actual, expected)) in actual.into_iter().zip(expected).enumerate() {
                    assert_eq!(
                        &actual, expected,
                        "{destination:?}, partition {partition}, edit {index}, frame {frame}"
                    );
                }
                current = next;
            }

            f.editor.execute(insert()).unwrap();
            f.editor
                .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
                    device,
                    source: Some(alternate),
                }))
                .unwrap();
            let mut rerouted = SessionPlayback::new(prepare_with_compressor(&f)).unwrap();
            rerouted.try_inherit_state_from(&mut current).unwrap();
            let mut output = [[0.0; 2]; 16];
            for chunk in output.chunks_mut(partition) {
                rerouted.render(chunk).unwrap();
            }
            assert_eq!(output[..7], [[0.0; 2]; 7]);
            assert_ne!(output[7], [0.0; 2]);
        }
    }
}

#[test]
fn live_sidechain_route_changes_preserve_compensated_history_when_arrivals_stay_unchanged() {
    const DELAY: usize = 7;
    const WARM: usize = 64;
    const BLOCK: usize = 128;

    for destination in [
        CompressorDestination::Track,
        CompressorDestination::Return,
        CompressorDestination::Main,
    ] {
        // Track 0 carries a 7-frame latency device before the compressor (or feeds
        // Return/Main at arrival 7). Tracks 1 and 2 have 0 latency, so routing
        // either track into the compressor's sidechain preserves every node arrival
        // and surviving non-key edge delay while adding a 7-frame key edge.
        let mut f = fixture(&[&[DELAY as u32], &[], &[]], 2_048);
        let [main, key_a, key_b] = f.tracks.as_slice() else {
            panic!("tracks");
        };
        let (main, key_a, key_b) = (*main, *key_a, *key_b);
        for (track, frame) in [
            (main, [0.25, -0.125]),
            (key_a, [0.0, 0.85]),
            (key_b, [0.0, 0.0]),
        ] {
            let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
            f.media
                .insert(asset, Audio::new(48_000, vec![frame; 2_048]).unwrap());
        }
        let device = insert_test_compressor(&mut f, destination);
        let base_rev = prepare_with_compressor(&f);
        assert_eq!(base_rev.arrangement().main_latency_frames(), DELAY as u32);

        let mut current = SessionPlayback::new(Arc::clone(&base_rev)).unwrap();
        current.apply(SessionPlaybackCommand::Play).unwrap();
        let mut warm = [[0.0; 2]; WARM];
        current.render(&mut warm).unwrap();
        assert_ne!(warm[WARM - 1], [0.0; 2], "{destination:?} warm audio");

        // 1. Add sidechain from zero-latency `key_a`: must preserve all delay
        // history with zero restart frames and duck once the new key ring fills.
        f.editor
            .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
                device,
                source: Some(key_a),
            }))
            .unwrap();
        let keyed_a_rev = prepare_with_compressor(&f);
        let base_rt = SignalRuntime::new(Arc::clone(
            base_rev.arrangement().signal_graph.as_ref().unwrap(),
        ))
        .unwrap();
        let keyed_a_rt = SignalRuntime::new(Arc::clone(
            keyed_a_rev.arrangement().signal_graph.as_ref().unwrap(),
        ))
        .unwrap();
        assert!(
            keyed_a_rt.can_copy_from(&base_rt, None),
            "{destination:?}: adding arrival-preserving sidechain must map history"
        );
        let mut keyed_a = SessionPlayback::new(Arc::clone(&keyed_a_rev)).unwrap();
        let report = keyed_a.try_inherit_state_from(&mut current).unwrap();
        assert!(
            !report.running_audio_restart(),
            "{destination:?}: adding arrival-preserving sidechain must not restart"
        );
        let mut after_connect = [[0.0; 2]; BLOCK];
        keyed_a.render(&mut after_connect).unwrap();
        assert!(
            after_connect[..DELAY].iter().all(|f| *f != [0.0; 2]),
            "{destination:?}: retained pre-Main audio must not drop to silence across cut"
        );
        assert!(
            after_connect[BLOCK - 1][0].abs() < warm[WARM - 1][0].abs(),
            "{destination:?}: loud sidechain key must duck compressor output"
        );

        // 2. Switch sidechain to silent `key_b`: seamless handoff without restart.
        f.editor
            .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
                device,
                source: Some(key_b),
            }))
            .unwrap();
        let keyed_b_rev = prepare_with_compressor(&f);
        let mut keyed_b = SessionPlayback::new(Arc::clone(&keyed_b_rev)).unwrap();
        let report = keyed_b.try_inherit_state_from(&mut keyed_a).unwrap();
        assert!(!report.running_audio_restart());
        let mut after_switch = [[0.0; 2]; BLOCK];
        keyed_b.render(&mut after_switch).unwrap();
        assert!(after_switch[..DELAY].iter().all(|f| *f != [0.0; 2]));

        // 3. Remove sidechain (`source: None`): seamless handoff without restart.
        f.editor
            .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
                device,
                source: None,
            }))
            .unwrap();
        let unkeyed_rev = prepare_with_compressor(&f);
        let mut unkeyed = SessionPlayback::new(Arc::clone(&unkeyed_rev)).unwrap();
        let report = unkeyed.try_inherit_state_from(&mut keyed_b).unwrap();
        assert!(!report.running_audio_restart());
        let mut after_disconnect = [[0.0; 2]; BLOCK];
        unkeyed.render(&mut after_disconnect).unwrap();
        assert!(after_disconnect[..DELAY].iter().all(|f| *f != [0.0; 2]));
    }

    // Negative contract 1: a sidechain source with higher latency than the
    // compressor's input shifts the compressor's arrival and must NOT claim
    // history compatibility.
    let mut late = fixture(&[&[], &[DELAY as u32]], 256);
    let device = insert_test_compressor(&mut late, CompressorDestination::Track);
    let before = SignalRuntime::new(Arc::clone(
        prepare_with_compressor(&late)
            .arrangement()
            .signal_graph
            .as_ref()
            .unwrap(),
    ))
    .unwrap();
    late.editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device,
            source: Some(late.tracks[1]),
        }))
        .unwrap();
    let after = SignalRuntime::new(Arc::clone(
        prepare_with_compressor(&late)
            .arrangement()
            .signal_graph
            .as_ref()
            .unwrap(),
    ))
    .unwrap();
    assert!(
        !after.can_copy_from(&before, None),
        "arrival-shifting sidechain must refuse seamless history copy"
    );

    // Negative contract 2: a SendsOnly high-latency track routed to a Main
    // compressor shifts Main device arrival and must refuse seamless copy.
    let mut sends_only = fixture(&[&[], &[DELAY as u32]], 256);
    sends_only
        .editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: sends_only.tracks[1],
            destination: hex_project::TrackOutputDestination::SendsOnly,
        }))
        .unwrap();
    let main_comp = insert_test_compressor(&mut sends_only, CompressorDestination::Main);
    let before_main = SignalRuntime::new(Arc::clone(
        prepare_with_compressor(&sends_only)
            .arrangement()
            .signal_graph
            .as_ref()
            .unwrap(),
    ))
    .unwrap();
    sends_only
        .editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: main_comp,
            source: Some(sends_only.tracks[1]),
        }))
        .unwrap();
    let after_main = SignalRuntime::new(Arc::clone(
        prepare_with_compressor(&sends_only)
            .arrangement()
            .signal_graph
            .as_ref()
            .unwrap(),
    ))
    .unwrap();
    assert!(
        !after_main.can_copy_from(&before_main, None),
        "SendsOnly high-latency sidechain shifting Main device arrival must refuse seamless copy"
    );
}

#[test]
fn vst3_sidechain_delivers_latency_compensated_key_and_main_to_foreign_endpoint() {
    use hex_lattice::{
        DevicePreparationContext, PreparedProcessorFactory, ProcessorInstanceIdentity,
        foreign::ForeignProcessorNode, foreign::ForeignProcessors,
        foreign::PreparedForeignProcessor,
    };
    use hex_lattice_contract::VST3_DEVICE_TYPE_ID;

    struct Vst3SidechainDef;
    impl NativeDeviceMetadata for Vst3SidechainDef {
        fn type_id(&self) -> DeviceTypeId {
            VST3_DEVICE_TYPE_ID
        }
        fn state_version(&self) -> u32 {
            1
        }
        fn descriptors(&self) -> &'static [ParameterDescriptor] {
            &[]
        }
        fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
            NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![1])
        }
        fn migrate_state(
            &self,
            state: &NativeDeviceState,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            if state.type_id() != VST3_DEVICE_TYPE_ID || state.state_version() != 1 {
                return Err(DeviceContractError::MalformedState);
            }
            Ok(state.clone())
        }
        fn read_parameter(
            &self,
            _: &NativeDeviceState,
            _: ParameterId,
        ) -> Result<ParameterValue, DeviceContractError> {
            Err(DeviceContractError::UnknownParameter)
        }
        fn patch_parameter(
            &self,
            _: &NativeDeviceState,
            _: ParameterId,
            _: ParameterValue,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            Err(DeviceContractError::UnknownParameter)
        }
    }
    impl NativeDeviceDefinition for Vst3SidechainDef {
        fn prepare_matrix(
            &self,
            _: &NativeDeviceState,
        ) -> Result<StereoMatrix, DeviceContractError> {
            Ok(StereoMatrix::identity())
        }
        fn prepare_runtime_factory(
            &self,
            _: &NativeDeviceState,
            _: &DevicePreparationContext<'_>,
        ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
            Err(DeviceContractError::UnsupportedProcessingClass)
        }
        fn prepare_instance_runtime_factory(
            &self,
            _: ProcessorInstanceIdentity,
            _: &NativeDeviceState,
            _: &DevicePreparationContext<'_>,
        ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
            Ok(Some(PreparedProcessorFactory::Foreign(
                PreparedForeignProcessor::new(8, 0, 16)?,
            )))
        }
    }

    struct SidechainProbe {
        seen_main: Vec<[f32; 2]>,
        seen_key: Vec<[f32; 2]>,
        ducked: bool,
    }
    impl ForeignProcessors for SidechainProbe {
        fn process_segment(
            &mut self,
            _: ForeignProcessorNode<'_>,
            _: usize,
            _: &mut [[f32; 2]],
            _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            panic!("keyed VST3 effect must dispatch via process_segment_with_sidechain");
        }
        fn process_segment_with_sidechain(
            &mut self,
            _: ForeignProcessorNode<'_>,
            _: usize,
            frames: &mut [[f32; 2]],
            sidechain: &[[f32; 2]],
            _: &[hex_lattice_contract::ForeignParameterPoint],
            _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            assert_eq!(frames.len(), sidechain.len());
            self.seen_main.extend_from_slice(frames);
            self.seen_key.extend_from_slice(sidechain);
            for (main, key) in frames.iter_mut().zip(sidechain) {
                let duck = if key[0].abs().max(key[1].abs()) > 0.5 {
                    self.ducked = true;
                    0.25
                } else {
                    1.0
                };
                main[0] *= duck;
                main[1] *= duck;
            }
            Ok(())
        }
        fn reject_callback(&mut self) {}
    }

    const FRAMES: usize = 64;
    const DELAY: usize = 7;
    const BRIDGE: usize = 16;
    let render = |key_late: bool| {
        let delay = [DELAY as u32];
        let mut f = if key_late {
            fixture(&[&[], &delay], FRAMES)
        } else {
            fixture(&[&delay, &[]], FRAMES)
        };
        let main = f.tracks[0];
        let key = f.tracks[1];
        for (track, samples) in [
            (main, vec![[0.4, -0.4]; FRAMES]),
            (key, vec![[0.0, 0.75]; FRAMES]),
        ] {
            let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
            f.media.insert(asset, Audio::new(48_000, samples).unwrap());
        }
        let Created::Device(vst3_device) = f
            .editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: main,
                before: None,
                state: Vst3SidechainDef.default_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("vst3 device");
        };
        f.editor
            .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
                device: vst3_device,
                source: Some(key),
            }))
            .unwrap();
        let definitions: [&dyn NativeDeviceDefinition; 2] = [&Definition, &Vst3SidechainDef];
        let effects = NativeDeviceRegistry::new(&definitions).unwrap();
        let instruments = hex_devices::native_instrument_registry().unwrap();
        let revision = Arc::new(
            PreparedRevision::prepare_with_registries(
                f.editor.project(),
                &f.media,
                Arc::new(SineTable::new()),
                None,
                &effects,
                &instruments,
            )
            .unwrap(),
        );
        assert_eq!(
            revision.arrangement().main_latency_frames(),
            (DELAY + BRIDGE) as u32
        );
        let mut playback = SessionPlayback::new(revision).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut probe = SidechainProbe {
            seen_main: Vec::new(),
            seen_key: Vec::new(),
            ducked: false,
        };
        let mut out = vec![[0.0_f32; 2]; FRAMES + DELAY + BRIDGE];
        playback
            .render_with_foreign_processors(&mut out, None, None, None, &mut probe)
            .unwrap();
        assert_eq!(probe.seen_key.len(), FRAMES + DELAY + BRIDGE);
        assert!(probe.ducked);
        // Both main and sidechain key arrive at the VST3 stage aligned at DELAY.
        assert_eq!(&probe.seen_main[..DELAY], &[[0.0_f32; 2]; DELAY]);
        assert_eq!(&probe.seen_key[..DELAY], &[[0.0_f32; 2]; DELAY]);
        assert_eq!(probe.seen_main[DELAY], [0.4, -0.4]);
        assert_eq!(probe.seen_key[DELAY], [0.0, 0.75]);
        (out, probe.seen_main, probe.seen_key)
    };

    let (key_late_out, key_late_main, key_late_key) = render(true);
    let (main_late_out, main_late_main, main_late_key) = render(false);
    // Delay alignment ensures both asymmetric paths deliver identical main/key
    // inputs to the VST3 stage and identical rendered output.
    assert_eq!(key_late_main, main_late_main);
    assert_eq!(key_late_key, main_late_key);
    assert_eq!(key_late_out, main_late_out);
    // Output before total compensated latency (DELAY + BRIDGE) is gated silent,
    // then aligned ducked main [0.1, -0.1] + key track [0.0, 0.75] = [0.1, 0.65].
    assert_eq!(
        &key_late_out[..DELAY + BRIDGE],
        &[[0.0_f32; 2]; DELAY + BRIDGE]
    );
    assert!((key_late_out[DELAY + BRIDGE][0] - 0.1_f32).abs() < 1e-5);
    assert!((key_late_out[DELAY + BRIDGE][1] - 0.65_f32).abs() < 1e-5);
}

#[test]
fn source_solo_passes_only_the_selected_input_through_chained_buses() {
    use hex_project::{RoutingCommand, TrackCommand, TrackOutputDestination};
    let mut f = fixture(&[&[], &[], &[], &[]], 64);
    let [source, other, bus, output] = f.tracks[..] else {
        panic!("four tracks")
    };
    for (track, target) in [(source, bus), (other, bus), (bus, output)] {
        f.editor
            .execute(
                RoutingCommand::SetTrackOutput {
                    track,
                    destination: TrackOutputDestination::Track(target),
                }
                .into(),
            )
            .unwrap();
    }
    f.editor
        .execute(
            TrackCommand::Gain {
                track: bus,
                gain: 0.5,
            }
            .into(),
        )
        .unwrap();
    let base = f.editor.project_arc();
    let revision = prepare(&f).unwrap();
    let toggle = TrackCommand::ToggleSolo {
        track: source,
        exclusive: true,
    };
    f.editor.execute(toggle.clone().into()).unwrap();
    let incremental =
        PreparedRevision::try_prepare_incremental(&base, f.editor.project(), &revision)
            .unwrap()
            .expect("solo is a mixer edit");
    let check = |revision: Arc<PreparedRevision>, gain: f32| {
        let expected = f
            .samples
            .iter()
            .map(|frame| frame.map(|v| v * gain))
            .collect::<Vec<_>>();
        let mut offline = vec![[0.0; 2]; 64];
        let mut renderer = Renderer::new(revision.arrangement());
        renderer.play();
        renderer.render(&mut offline).unwrap();
        assert_eq!(offline, expected);
        assert_eq!(session(revision, 64, 16), expected);
    };
    check(Arc::new(incremental), 0.5);
    check(prepare(&f).unwrap(), 0.5);
    for gain in [0.0, 0.5] {
        f.editor
            .execute(TrackCommand::ToggleMute(bus).into())
            .unwrap();
        check(prepare(&f).unwrap(), gain);
    }
    f.editor.execute(toggle.into()).unwrap();
    check(prepare(&f).unwrap(), 2.5);
}

#[test]
fn incremental_bus_solo_keeps_chained_inputs_and_excludes_unrelated_audio() {
    let mut f = fixture(&[&[], &[], &[], &[]], 64);
    for pair in f.tracks[..3].windows(2) {
        f.editor
            .execute(
                hex_project::RoutingCommand::SetTrackOutput {
                    track: pair[0],
                    destination: hex_project::TrackOutputDestination::Track(pair[1]),
                }
                .into(),
            )
            .unwrap();
    }
    let base = f.editor.project_arc();
    let revision = prepare(&f).unwrap();
    f.editor
        .execute(
            hex_project::TrackCommand::ToggleSolo {
                track: f.tracks[2],
                exclusive: true,
            }
            .into(),
        )
        .unwrap();
    let incremental =
        PreparedRevision::try_prepare_incremental(&base, f.editor.project(), &revision)
            .unwrap()
            .expect("solo is a mixer edit");
    // All four tracks have the same impulse. Only the first three feed the bus.
    let expected = f
        .samples
        .iter()
        .map(|frame| frame.map(|v| v * 3.0))
        .collect::<Vec<_>>();
    assert_eq!(session(Arc::new(incremental), 64, 16), expected);
    assert_eq!(session(prepare(&f).unwrap(), 64, 32), expected);
}

#[test]
fn track_exclusive_output_routing_no_doubled_dry_and_sends_only_pcm_oracle() {
    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "src.wav".into(),
            sample_rate: 48_000,
            frames: 256,
        }))
        .unwrap()
    else {
        panic!("asset");
    };
    let Created::Track(src) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "src".into(),
        }))
        .unwrap()
    else {
        panic!("src");
    };
    let Created::Track(bus) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("bus");
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret".into(),
        }))
        .unwrap()
    else {
        panic!("ret");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: src,
            asset,
            start: 0,
            duration: 256,
            source_offset: 0,
            source_length: 256,
            looping: false,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track: bus,
            gain: 0.5,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::ReturnGain {
            return_track: ret,
            gain: 0.25,
        }))
        .unwrap();
    let mut media = BTreeMap::new();
    media.insert(asset, Audio::new(48_000, vec![[0.4, -0.2]; 256]).unwrap());

    let render_both = |project: &hex_project::Project| {
        let revision = Arc::new(
            PreparedRevision::prepare(project, &media, Arc::new(SineTable::new()), None).unwrap(),
        );
        let live = session(Arc::clone(&revision), 64, 32);
        let mut offline = vec![[0.0; 2]; 64];
        let mut renderer = Renderer::new(revision.arrangement());
        renderer.play();
        renderer.render(&mut offline).unwrap();
        assert_eq!(live, offline, "offline and session playback must match");
        live
    };

    // 1. Exclusive Track(bus) output: A(0.4, -0.2) * bus(0.5) = (0.2, -0.1), NO doubled Main path.
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: src,
            destination: hex_project::TrackOutputDestination::Track(bus),
        }))
        .unwrap();
    let to_bus = render_both(editor.project());
    for frame in &to_bus {
        assert!((frame[0] - 0.2).abs() < 1e-5, "got {:?}", frame);
        assert!((frame[1] + 0.1).abs() < 1e-5, "got {:?}", frame);
    }

    let solo_bus = hex_project::TrackCommand::ToggleSolo {
        track: bus,
        exclusive: true,
    };
    editor.execute(solo_bus.clone().into()).unwrap();
    assert_eq!(render_both(editor.project()), to_bus, "solo lost bus input");
    editor
        .execute(hex_project::TrackCommand::ToggleMute(src).into())
        .unwrap();
    assert_eq!(render_both(editor.project()), vec![[0.0; 2]; 64]);
    editor
        .execute(hex_project::TrackCommand::ToggleMute(src).into())
        .unwrap();
    assert_eq!(render_both(editor.project()), to_bus);
    editor.execute(solo_bus.into()).unwrap();
    assert_eq!(render_both(editor.project()), to_bus);

    // 2. Exclusive Return(ret) output: A(0.4, -0.2) * ret(0.25) = (0.1, -0.05), NO Main dry path.
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: src,
            destination: hex_project::TrackOutputDestination::Return(ret),
        }))
        .unwrap();
    let to_ret = render_both(editor.project());
    for frame in &to_ret {
        assert!((frame[0] - 0.1).abs() < 1e-5, "got {:?}", frame);
        assert!((frame[1] + 0.05).abs() < 1e-5, "got {:?}", frame);
    }

    // 3. SendsOnly with no sends: completely silent at Main.
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: src,
            destination: hex_project::TrackOutputDestination::SendsOnly,
        }))
        .unwrap();
    let silent = render_both(editor.project());
    assert_eq!(silent, vec![[0.0; 2]; 64]);

    // 4. SendsOnly with send(0.5) -> ret(0.25): (0.05, -0.025) at Main.
    editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: src,
            return_track: ret,
            gain: 0.5,
        }))
        .unwrap();
    let sends_only = render_both(editor.project());
    for frame in &sends_only {
        assert!((frame[0] - 0.05).abs() < 1e-5, "got {:?}", frame);
        assert!((frame[1] + 0.025).abs() < 1e-5, "got {:?}", frame);
    }
}

#[test]
fn input_monitoring_in_auto_off_transition_matrix_pcm_oracle() {
    use hex_project::InputMonitoring;

    // Check all 12 combinations of monitoring mode, record arm and clip playback.
    for armed in [false, true] {
        for clip_playing in [false, true] {
            assert!(crate::monitoring_passes_input(
                InputMonitoring::In,
                armed,
                clip_playing
            ));
            assert!(!crate::monitoring_plays_clips(InputMonitoring::In));

            assert_eq!(
                crate::monitoring_passes_input(InputMonitoring::Auto, armed, clip_playing),
                armed && !clip_playing
            );
            assert!(crate::monitoring_plays_clips(InputMonitoring::Auto));

            assert!(!crate::monitoring_passes_input(
                InputMonitoring::Off,
                armed,
                clip_playing
            ));
            assert!(crate::monitoring_plays_clips(InputMonitoring::Off));
        }
    }

    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "clip.wav".into(),
            sample_rate: 48_000,
            frames: 64,
        }))
        .unwrap()
    else {
        panic!("asset");
    };
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "vox".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 64,
            duration: 64,
            source_offset: 0,
            source_length: 64,
            looping: false,
        }))
        .unwrap();
    let mut media = BTreeMap::new();
    media.insert(asset, Audio::new(48_000, vec![[0.3, -0.3]; 64]).unwrap());
    let live_in = [[0.5_f32, 0.5_f32]; 128];

    let render_mode = |editor: &mut Editor, mode: InputMonitoring| {
        editor
            .execute(Command::from(
                hex_project::RoutingCommand::SetTrackInputMonitoring { track, mode },
            ))
            .unwrap();
        let revision = Arc::new(
            PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
                .unwrap(),
        );
        let mut playback = SessionPlayback::new(revision).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut out = [[0.0_f32; 2]; 128];
        playback
            .render_with_live_track_audio(
                &mut out,
                crate::session_playback::LiveTrackAudio {
                    track,
                    frames: &live_in,
                },
                None,
                None,
                None,
                &mut hex_lattice::foreign::RefuseForeign,
            )
            .unwrap();
        out
    };

    // In: suppresses clip at 64..128 and passes live input everywhere.
    let mode_in = render_mode(&mut editor, InputMonitoring::In);
    assert!(
        crate::MixInspection::new(editor.project())
            .at(track, 64)
            .unwrap()
            .monitoring_suppresses_clips
    );
    for frame in &mode_in {
        assert!((frame[0] - 0.5).abs() < 1e-5 && (frame[1] - 0.5).abs() < 1e-5);
    }

    // Auto: passes live input in empty gap 0..64, inhibits live input while clip plays 64..128.
    let mode_auto = render_mode(&mut editor, InputMonitoring::Auto);
    assert!(
        !crate::MixInspection::new(editor.project())
            .at(track, 64)
            .unwrap()
            .monitoring_suppresses_clips
    );
    for frame in &mode_auto[..64] {
        assert!((frame[0] - 0.5).abs() < 1e-5 && (frame[1] - 0.5).abs() < 1e-5);
    }
    for frame in &mode_auto[64..128] {
        assert!((frame[0] - 0.3).abs() < 1e-5 && (frame[1] + 0.3).abs() < 1e-5);
    }

    // Off: silences live input in gap 0..64 while preserving clip playback 64..128.
    let mode_off = render_mode(&mut editor, InputMonitoring::Off);
    for frame in &mode_off[..64] {
        assert_eq!(*frame, [0.0, 0.0]);
    }
    for frame in &mode_off[64..128] {
        assert!((frame[0] - 0.3).abs() < 1e-5 && (frame[1] + 0.3).abs() < 1e-5);
    }
}

#[test]
fn input_monitoring_auto_passes_live_audio_when_arrangement_clip_is_muted() {
    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "clip.wav".into(),
            sample_rate: 48_000,
            frames: 64,
        }))
        .unwrap()
    else {
        panic!("asset");
    };
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "vox".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 64,
            duration: 64,
            source_offset: 0,
            source_length: 64,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("clip");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipActive {
            clip,
            active: false,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetTrackInputMonitoring {
                track,
                mode: hex_project::InputMonitoring::Auto,
            },
        ))
        .unwrap();
    let mut media = BTreeMap::new();
    media.insert(asset, Audio::new(48_000, vec![[0.3, -0.3]; 64]).unwrap());
    let live_in = [[0.5_f32, 0.5_f32]; 128];
    let revision = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap(),
    );
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut out = [[0.0_f32; 2]; 128];
    playback
        .render_with_live_track_audio(
            &mut out,
            crate::session_playback::LiveTrackAudio {
                track,
                frames: &live_in,
            },
            None,
            None,
            None,
            &mut hex_lattice::foreign::RefuseForeign,
        )
        .unwrap();
    for (frame_index, frame) in out.iter().enumerate() {
        assert!(
            (frame[0] - 0.5).abs() < 1e-5 && (frame[1] - 0.5).abs() < 1e-5,
            "muted clip must not inhibit Auto monitoring at frame {frame_index}: {frame:?}"
        );
    }
}

#[test]
fn frozen_track_retains_dormant_sidechain_until_unfrozen() {
    let mut f = fixture(&[&[], &[]], 128);
    let main = f.tracks[0];
    let key = f.tracks[1];
    let device = insert_test_compressor(&mut f, CompressorDestination::Track);
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device,
            source: Some(key),
        }))
        .unwrap();
    let asset = f.editor.project().track(main).unwrap().clips()[0].asset();
    f.editor
        .execute(Command::from(
            hex_project::TrackCommand::FreezeTrackWithAsset {
                track: main,
                asset,
                start: 0,
                duration: 128,
            },
        ))
        .unwrap();
    let frozen_revision = prepare_with_compressor(&f);
    assert!(
        frozen_revision
            .arrangement()
            .signal_graph
            .as_ref()
            .is_none_or(|graph| graph.key_stages.iter().all(Option::is_none)),
        "frozen track's dormant sidechain must not require a live device node"
    );
    f.editor
        .execute(Command::from(hex_project::TrackCommand::UnfreezeTrack {
            track: main,
        }))
        .unwrap();
    let unfrozen_revision = prepare_with_compressor(&f);
    assert!(
        unfrozen_revision
            .arrangement()
            .signal_graph
            .as_ref()
            .is_some_and(|graph| graph.key_stages.iter().any(Option::is_some)),
        "unfreezing must restore the active sidechain key stage"
    );
}

#[test]
fn solo_preserves_a_chain_of_inaudible_compressor_keys() {
    const FRAMES: usize = 1024;
    let mut f = fixture(&[&[], &[], &[]], FRAMES);
    for &track in &f.tracks {
        let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
        f.media
            .insert(asset, Audio::new(48_000, vec![[0.85; 2]; FRAMES]).unwrap());
    }
    for pair in f.tracks.windows(2) {
        let Created::Device(device) = f
            .editor
            .execute(
                hex_project::DeviceCommand::InsertDevice {
                    track: pair[1],
                    before: None,
                    state: hex_devices::compressor::COMPRESSOR_DEFINITION
                        .default_state()
                        .unwrap(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("compressor")
        };
        f.editor
            .execute(
                hex_project::RoutingCommand::SetSidechain {
                    device,
                    source: Some(pair[0]),
                }
                .into(),
            )
            .unwrap();
    }
    let render = |f: &Fixture| session(prepare_with_compressor(f), FRAMES, 64);
    // Both keys process normally but neither reaches Main.
    for &track in &f.tracks[..2] {
        f.editor
            .execute(
                hex_project::RoutingCommand::SetTrackOutput {
                    track,
                    destination: hex_project::TrackOutputDestination::SendsOnly,
                }
                .into(),
            )
            .unwrap();
    }
    let expected = render(&f);
    assert!(f.editor.undo());
    assert!(f.editor.undo());
    f.editor
        .execute(
            hex_project::TrackCommand::ToggleSolo {
                track: f.tracks[2],
                exclusive: true,
            }
            .into(),
        )
        .unwrap();
    assert_eq!(render(&f), expected);
    f.editor
        .execute(hex_project::TrackCommand::ToggleMute(f.tracks[0]).into())
        .unwrap();
    assert_ne!(
        render(&f)[900],
        expected[900],
        "the upstream key must affect the signal"
    );
}

#[test]
fn soloing_sidechained_track_keeps_compressor_triggered_without_leaking_source_audio() {
    const FRAMES: usize = 1_024;
    const DELAY: usize = 7;

    let mut f = fixture(&[&[], &[DELAY as u32]], FRAMES);
    let dest = f.tracks[0];
    let key = f.tracks[1];
    for (track, samples) in [
        (dest, vec![[0.2, -0.1]; FRAMES]),
        (key, vec![[0.85, 0.85]; FRAMES]),
    ] {
        let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
        f.media.insert(asset, Audio::new(48_000, samples).unwrap());
    }
    let comp = insert_test_compressor(&mut f, CompressorDestination::Track);
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: comp,
            source: Some(key),
        }))
        .unwrap();

    // Add a Return bus fed by `key` so we also verify soloing `dest` silences
    // `key`'s sends to Returns while keeping `key`'s sidechain detector active.
    let Created::ReturnTrack(ret) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "verb".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    f.editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: key,
            return_track: ret,
            gain: 0.5,
        }))
        .unwrap();

    let base_project = f.editor.project().clone();
    let base_revision = prepare_with_compressor(&f);

    // Exact oracle: `key` routed to `SendsOnly` with 0 send gain and no solo ->
    // `dest` receives full post-fader sidechain key from `key`, while `key`
    // contributes zero audible PCM to Main or Returns.
    let mut oracle_editor = Editor::new(base_project.clone(), 16).unwrap();
    oracle_editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: key,
            destination: hex_project::TrackOutputDestination::SendsOnly,
        }))
        .unwrap();
    oracle_editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: key,
            return_track: ret,
            gain: 0.0,
        }))
        .unwrap();
    let oracle_f = Fixture {
        editor: oracle_editor,
        media: f.media.clone(),
        tracks: f.tracks.clone(),
        samples: f.samples.clone(),
    };
    let oracle_revision = prepare_with_compressor(&oracle_f);
    let oracle = session(Arc::clone(&oracle_revision), FRAMES + DELAY, 64);

    // Unkeyed oracle: `dest` soloed with `key` explicitly muted -> no ducking.
    let mut muted_editor = Editor::new(base_project.clone(), 16).unwrap();
    muted_editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: dest,
            exclusive: false,
        }))
        .unwrap();
    muted_editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: key,
            muted: true,
        }))
        .unwrap();
    let muted_f = Fixture {
        editor: muted_editor,
        media: f.media.clone(),
        tracks: f.tracks.clone(),
        samples: f.samples.clone(),
    };
    let muted_revision = prepare_with_compressor(&muted_f);
    let muted_solo = session(Arc::clone(&muted_revision), FRAMES + DELAY, 64);
    assert!(
        oracle[900][0].abs() < muted_solo[900][0].abs() * 0.5,
        "sidechain key must meaningfully duck dest: oracle={:?} unkeyed={:?}",
        oracle[900],
        muted_solo[900]
    );

    // Now solo `dest` in the real project (leaving `key` un-soloed and unmuted).
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: dest,
            exclusive: false,
        }))
        .unwrap();
    let solo_revision = prepare_with_compressor(&f);
    let incremental_revision = Arc::new(
        PreparedRevision::try_prepare_incremental(
            &base_project,
            f.editor.project(),
            &base_revision,
        )
        .unwrap()
        .expect("solo toggle must stay on incremental mixer-only fast path"),
    );

    for (label, rev) in [
        ("full", Arc::clone(&solo_revision)),
        ("incremental", Arc::clone(&incremental_revision)),
    ] {
        // Scalar (block=1), block (block=256), and offline Renderer must all match
        // the exact SendsOnly oracle bit-for-bit.
        let scalar = session(Arc::clone(&rev), FRAMES + DELAY, 1);
        let batched = session(Arc::clone(&rev), FRAMES + DELAY, 256);
        let mut legacy = vec![[0.0; 2]; FRAMES + DELAY];
        let mut renderer = Renderer::new(rev.arrangement());
        renderer.play();
        renderer.render(&mut legacy).unwrap();
        assert_eq!(scalar, oracle, "{label}: scalar solo must match oracle");
        assert_eq!(batched, oracle, "{label}: block solo must match oracle");
        assert_eq!(legacy, oracle, "{label}: offline solo must match oracle");
    }

    // Verify track and return captures for `key` and `ret` stay silent while `dest` ducks.
    for block in [1usize, 64] {
        let mut playback = SessionPlayback::new(Arc::clone(&solo_revision)).unwrap();
        let ids = [
            crate::OutputCaptureId::Track(dest),
            crate::OutputCaptureId::Track(key),
            crate::OutputCaptureId::Return(ret),
        ];
        let plan = playback.output_capture_plan(&ids, block).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut main_out = vec![[0.0; 2]; FRAMES + DELAY];
        let mut key_cap = vec![[0.0; 2]; FRAMES + DELAY];
        let mut ret_cap = vec![[0.0; 2]; FRAMES + DELAY];
        let mut dest_cap = vec![[0.0; 2]; FRAMES + DELAY];
        for start in (0..FRAMES + DELAY).step_by(block) {
            let end = (start + block).min(FRAMES + DELAY);
            let mut buffers: [&mut [Frame]; 3] = [
                &mut dest_cap[start..end],
                &mut key_cap[start..end],
                &mut ret_cap[start..end],
            ];
            playback
                .render_with_capture(
                    &mut main_out[start..end],
                    &mut crate::OutputCapture::new(&plan, &mut buffers),
                )
                .unwrap();
        }
        assert_eq!(main_out, oracle, "block={block}: main must match oracle");
        assert_eq!(dest_cap, oracle, "block={block}: dest capture must match");
        assert!(
            key_cap.iter().all(|&s| s == [0.0; 2]),
            "block={block}: solo-muted sidechain source capture must stay silent"
        );
        assert!(
            ret_cap.iter().all(|&s| s == [0.0; 2]),
            "block={block}: solo-muted sidechain source sends must stay silent"
        );
    }

    // Explicitly muting `key` while `dest` is soloed must stop triggering the sidechain
    // across scalar, block, and offline renderers.
    let muted_scalar = session(Arc::clone(&muted_revision), FRAMES + DELAY, 1);
    let muted_block = session(Arc::clone(&muted_revision), FRAMES + DELAY, 256);
    let mut muted_legacy = vec![[0.0; 2]; FRAMES + DELAY];
    let mut renderer = Renderer::new(muted_revision.arrangement());
    renderer.play();
    renderer.render(&mut muted_legacy).unwrap();
    assert_eq!(muted_scalar, muted_solo);
    assert_eq!(muted_block, muted_solo);
    assert_eq!(muted_legacy, muted_solo);
}

#[test]
fn soloing_track_sidechained_to_group_bus_keeps_group_trigger_without_leaking_children() {
    const FRAMES: usize = 768;

    let mut f = fixture(&[&[], &[], &[]], FRAMES);
    let bass = f.tracks[0];
    let kick = f.tracks[1];
    let snare = f.tracks[2];
    for (track, samples) in [
        (bass, vec![[0.25, -0.25]; FRAMES]),
        (kick, vec![[0.6, 0.6]; FRAMES]),
        (snare, vec![[0.35, -0.35]; FRAMES]),
    ] {
        let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
        f.media.insert(asset, Audio::new(48_000, samples).unwrap());
    }
    let Created::Track(drums) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[kick, snare]).unwrap(),
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let comp = insert_test_compressor(&mut f, CompressorDestination::Track);
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: comp,
            source: Some(drums),
        }))
        .unwrap();

    // Oracle: `drums` routed to `SendsOnly` with nothing soloed.
    let mut oracle_editor = Editor::new(f.editor.project().clone(), 16).unwrap();
    oracle_editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: drums,
            destination: hex_project::TrackOutputDestination::SendsOnly,
        }))
        .unwrap();
    let oracle_f = Fixture {
        editor: oracle_editor,
        media: f.media.clone(),
        tracks: f.tracks.clone(),
        samples: f.samples.clone(),
    };
    let oracle = session(prepare_with_compressor(&oracle_f), FRAMES, 64);

    // Solo `bass`: both `kick` and `snare` feed `drums` to trigger `bass`'s
    // compressor, while `drums` stays silent on Main.
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: bass,
            exclusive: false,
        }))
        .unwrap();
    let solo_rev = prepare_with_compressor(&f);
    let scalar = session(Arc::clone(&solo_rev), FRAMES, 1);
    let batched = session(Arc::clone(&solo_rev), FRAMES, 128);
    let mut legacy = vec![[0.0; 2]; FRAMES];
    let mut renderer = Renderer::new(solo_rev.arrangement());
    renderer.play();
    renderer.render(&mut legacy).unwrap();
    assert_eq!(scalar, oracle);
    assert_eq!(batched, oracle);
    assert_eq!(legacy, oracle);

    // Now retarget `bass`'s sidechain directly to `kick` and solo BOTH `bass`
    // and `snare` (leaving `kick` un-soloed inside the now-audible `drums` group):
    // `kick` must trigger `bass`'s compressor WITHOUT leaking into `drums` or Main!
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: comp,
            source: Some(kick),
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: snare,
            exclusive: false,
        }))
        .unwrap();
    let mut direct_oracle_editor = Editor::new(f.editor.project().clone(), 16).unwrap();
    direct_oracle_editor
        .execute(Command::from(hex_project::TrackCommand::ClearAllSolos))
        .unwrap();
    direct_oracle_editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: kick,
            destination: hex_project::TrackOutputDestination::SendsOnly,
        }))
        .unwrap();
    let direct_oracle_f = Fixture {
        editor: direct_oracle_editor,
        media: f.media.clone(),
        tracks: f.tracks.clone(),
        samples: f.samples.clone(),
    };
    let direct_oracle = session(prepare_with_compressor(&direct_oracle_f), FRAMES, 64);
    let direct_rev = prepare_with_compressor(&f);
    assert_eq!(session(Arc::clone(&direct_rev), FRAMES, 1), direct_oracle);
    assert_eq!(session(Arc::clone(&direct_rev), FRAMES, 128), direct_oracle);
}

#[test]
fn soloing_track_preserves_main_and_return_sidechain_keys_without_source_leak() {
    const FRAMES: usize = 768;

    for destination in [CompressorDestination::Return, CompressorDestination::Main] {
        let mut f = fixture(&[&[], &[]], FRAMES);
        let dest = f.tracks[0];
        let key = f.tracks[1];
        for (track, samples) in [
            (dest, vec![[0.2, -0.15]; FRAMES]),
            (key, vec![[0.8, 0.8]; FRAMES]),
        ] {
            let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
            f.media.insert(asset, Audio::new(48_000, samples).unwrap());
        }
        let comp = insert_test_compressor(&mut f, destination);
        f.editor
            .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
                device: comp,
                source: Some(key),
            }))
            .unwrap();

        let mut oracle_editor = Editor::new(f.editor.project().clone(), 16).unwrap();
        oracle_editor
            .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
                track: key,
                destination: hex_project::TrackOutputDestination::SendsOnly,
            }))
            .unwrap();
        let oracle_f = Fixture {
            editor: oracle_editor,
            media: f.media.clone(),
            tracks: f.tracks.clone(),
            samples: f.samples.clone(),
        };
        let oracle = session(prepare_with_compressor(&oracle_f), FRAMES, 64);

        f.editor
            .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                track: dest,
                exclusive: false,
            }))
            .unwrap();
        let solo_rev = prepare_with_compressor(&f);
        assert_eq!(
            session(Arc::clone(&solo_rev), FRAMES, 1),
            oracle,
            "{destination:?}: scalar solo must match oracle"
        );
        assert_eq!(
            session(Arc::clone(&solo_rev), FRAMES, 128),
            oracle,
            "{destination:?}: block solo must match oracle"
        );
    }
}

#[test]
fn live_solo_and_unsolo_fade_source_smoothly_without_interrupting_sidechain_ducking() {
    const FRAMES: usize = 4_096;
    const BLOCK: usize = 64;
    const SIG_DEST: Frame = [0.25, -0.25];
    const SIG_KEY: Frame = [0.8, 0.8];

    let mut f = fixture(&[&[], &[]], FRAMES);
    let dest = f.tracks[0];
    let key = f.tracks[1];
    for (track, sample) in [(dest, SIG_DEST), (key, SIG_KEY)] {
        let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
        f.media
            .insert(asset, Audio::new(48_000, vec![sample; FRAMES]).unwrap());
    }
    let comp = insert_test_compressor(&mut f, CompressorDestination::Track);
    f.editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: comp,
            source: Some(key),
        }))
        .unwrap();

    let base_rev = prepare_with_compressor(&f);
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: dest,
            exclusive: false,
        }))
        .unwrap();
    let solo_rev = prepare_with_compressor(&f);
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: dest,
            exclusive: false,
        }))
        .unwrap();
    let unsolo_rev = prepare_with_compressor(&f);

    // Exact uninterrupted ducked reference curve of `dest` alone across the
    // entire timeline so we can verify bit-exact envelope continuity through
    // both live solo and live un-solo transitions.
    let ref_dest = session(Arc::clone(&solo_rev), FRAMES, BLOCK);
    assert!(
        ref_dest[1_023][0].abs() < SIG_DEST[0].abs() * 0.5,
        "dest must be strongly ducked: ref_dest={:?}",
        ref_dest[1_023]
    );

    // 1. Play un-soloed for 1024 frames.
    let mut active = SessionPlayback::new(Arc::clone(&base_rev)).unwrap();
    active.apply(SessionPlaybackCommand::Play).unwrap();
    let mut warmup = vec![[0.0; 2]; 1_024];
    for chunk in warmup.chunks_mut(BLOCK) {
        active.render(chunk).unwrap();
    }
    let expected_pre_solo = [
        ref_dest[1_023][0] + SIG_KEY[0],
        ref_dest[1_023][1] + SIG_KEY[1],
    ];
    assert!(
        (warmup[1_023][0] - expected_pre_solo[0]).abs() < 1e-6,
        "pre-solo sum mismatch: actual={:?} expected={:?}",
        warmup[1_023],
        expected_pre_solo
    );

    // 2. Live-solo `dest` with smooth pre-commit mute fade on `key`.
    let mut solo_cand = SessionPlayback::new(Arc::clone(&solo_rev)).unwrap();
    let mut fade_out_pcm = Vec::new();
    let mut dest_fade_cap = Vec::new();
    let dest_ids = [crate::OutputCaptureId::Track(dest)];
    let old_plan = active.output_capture_plan(&dest_ids, BLOCK).unwrap();
    loop {
        match solo_cand.advance_mute_fade_from(&mut active).unwrap() {
            crate::session_playback::NativeRemovalProgress::Ready => break,
            crate::session_playback::NativeRemovalProgress::Fading => {
                let mut main_block = [[0.0; 2]; BLOCK];
                let mut dest_block = [[0.0; 2]; BLOCK];
                let mut views: [&mut [Frame]; 1] = [&mut dest_block];
                active
                    .render_with_capture(
                        &mut main_block,
                        &mut crate::OutputCapture::new(&old_plan, &mut views),
                    )
                    .unwrap();
                fade_out_pcm.extend_from_slice(&main_block);
                dest_fade_cap.extend_from_slice(&dest_block);
                assert!(fade_out_pcm.len() <= 1_024, "solo fade did not finish");
            }
            crate::session_playback::NativeRemovalProgress::NotApplicable => {
                panic!("live solo must use smooth mute fade on un-soloed sidechain source");
            }
        }
    }
    solo_cand.try_inherit_state_from(&mut active).unwrap();

    // Render post-commit soloed audio and capture `dest`.
    let new_plan = solo_cand.output_capture_plan(&dest_ids, BLOCK).unwrap();
    let mut post_solo = vec![[0.0; 2]; 512];
    let mut post_dest = vec![[0.0; 2]; 512];
    for start in (0..512).step_by(BLOCK) {
        let mut views: [&mut [Frame]; 1] = [&mut post_dest[start..start + BLOCK]];
        solo_cand
            .render_with_capture(
                &mut post_solo[start..start + BLOCK],
                &mut crate::OutputCapture::new(&new_plan, &mut views),
            )
            .unwrap();
    }

    // Verify `dest` matched the uninterrupted ducked reference curve across
    // the entire fade-out AND commit cut with zero dip or jump!
    let solo_start = 1_024usize;
    for (i, &sample) in dest_fade_cap.iter().chain(&post_dest).enumerate() {
        let expected = ref_dest[solo_start + i];
        assert!(
            (sample[0] - expected[0]).abs() < 1e-6 && (sample[1] - expected[1]).abs() < 1e-6,
            "sidechain ducking glitched during live solo at frame {i}: actual={sample:?} expected={expected:?}"
        );
    }
    // Verify Main faded smoothly from `dest + key` to `dest` without clicks.
    let max_step = SIG_KEY[0] / 240.0 + 1e-3;
    let mut prev = warmup[1_023];
    for (i, &sample) in fade_out_pcm.iter().chain(&post_solo[..BLOCK]).enumerate() {
        assert!(
            (sample[0] - prev[0]).abs() <= max_step && (sample[1] - prev[1]).abs() <= max_step,
            "click during live solo fade at frame {i}: prev={prev:?} cur={sample:?}"
        );
        prev = sample;
    }
    let post_solo_end_frame = solo_start + fade_out_pcm.len() + 511;
    assert!(
        (post_solo[511][0] - ref_dest[post_solo_end_frame][0]).abs() < 1e-6,
        "post-solo must match ducked dest alone"
    );

    // 3. Live un-solo `dest`: `key` fades back in smoothly on Main while `dest`
    // continues matching the uninterrupted ducked reference curve with zero dip!
    let mut unsolo_cand = SessionPlayback::new(Arc::clone(&unsolo_rev)).unwrap();
    unsolo_cand.try_inherit_state_from(&mut solo_cand).unwrap();
    let unsolo_plan = unsolo_cand.output_capture_plan(&dest_ids, BLOCK).unwrap();
    let mut fade_in_pcm = vec![[0.0; 2]; 512];
    let mut unsolo_dest = vec![[0.0; 2]; 512];
    for start in (0..512).step_by(BLOCK) {
        let mut views: [&mut [Frame]; 1] = [&mut unsolo_dest[start..start + BLOCK]];
        unsolo_cand
            .render_with_capture(
                &mut fade_in_pcm[start..start + BLOCK],
                &mut crate::OutputCapture::new(&unsolo_plan, &mut views),
            )
            .unwrap();
    }
    let unsolo_start = post_solo_end_frame + 1;
    for (i, &sample) in unsolo_dest.iter().enumerate() {
        let expected = ref_dest[unsolo_start + i];
        assert!(
            (sample[0] - expected[0]).abs() < 1e-6 && (sample[1] - expected[1]).abs() < 1e-6,
            "sidechain ducking glitched during live un-solo at frame {i}: actual={sample:?} expected={expected:?}"
        );
    }
    let mut prev = post_solo[511];
    for (i, &sample) in fade_in_pcm.iter().enumerate() {
        assert!(
            (sample[0] - prev[0]).abs() <= max_step && (sample[1] - prev[1]).abs() <= max_step,
            "click during live un-solo fade at frame {i}: prev={prev:?} cur={sample:?}"
        );
        prev = sample;
    }
    let final_frame = unsolo_start + 511;
    let expected_unsolo_sum = [
        ref_dest[final_frame][0] + SIG_KEY[0],
        ref_dest[final_frame][1] + SIG_KEY[1],
    ];
    assert!((fade_in_pcm[511][0] - expected_unsolo_sum[0]).abs() < 1e-6);
}

#[test]
fn locked_solo_group_and_regular_solo_in_muted_group_renders_both_through_group_head_device() {
    const FRAMES: usize = 256;
    const SUB_VAL: f32 = 0.2;
    const KICK_VAL: f32 = 0.1;
    const MOTION_A_VAL: f32 = 0.4;
    const MOTION_B_VAL: f32 = 0.8;

    let mut f = fixture(&[&[], &[], &[], &[]], FRAMES);
    let [sub, kick, motion_a, motion_b] = [f.tracks[0], f.tracks[1], f.tracks[2], f.tracks[3]];
    for (track, val) in [
        (sub, SUB_VAL),
        (kick, KICK_VAL),
        (motion_a, MOTION_A_VAL),
        (motion_b, MOTION_B_VAL),
    ] {
        let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
        f.media
            .insert(asset, Audio::new(48_000, vec![[val, val]; FRAMES]).unwrap());
    }

    let Created::Track(foundation) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[sub, kick]).unwrap(),
            name: "foundation".into(),
        }))
        .unwrap()
    else {
        panic!("foundation");
    };
    let Created::Track(motion) = f
        .editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[motion_a, motion_b]).unwrap(),
            name: "motion".into(),
        }))
        .unwrap()
    else {
        panic!("motion");
    };

    // Place a polarity-inverting Utility device on the Motion group head so we can
    // prove Motion's group-head chain actually processes `motion_a`.
    let utility_type = DeviceTypeId::from_static("hex.utility");
    let mut utility_state = crate::default_native_device_state_for_class(
        crate::NativeDeviceClass::Effect,
        utility_type,
    )
    .unwrap();
    let effects = hex_devices::native_registry().unwrap();
    let utility_def = effects.definition(utility_type).unwrap();
    let descriptors = utility_def.descriptors_for_state(&utility_state).unwrap();
    for label in ["invert left", "invert right"] {
        let param = descriptors
            .iter()
            .find(|desc| desc.label.as_str() == label)
            .unwrap()
            .id;
        utility_state = utility_def
            .patch_parameter(&utility_state, param, ParameterValue::Bool(true))
            .unwrap();
    }
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: motion,
            before: None,
            state: utility_state,
        }))
        .unwrap();

    // Mute the Motion group head and lock-solo Foundation.
    f.editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: motion,
            muted: true,
        }))
        .unwrap();
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSoloLock {
            track: foundation,
        }))
        .unwrap();

    let prepare_fresh = |ed: &Editor| {
        PreparedRevision::prepare(ed.project(), &f.media, Arc::new(SineTable::new()), None)
            .map(Arc::new)
            .unwrap()
    };

    // Baseline: only Foundation (`sub + kick`) is audible.
    let locked_project = f.editor.project().clone();
    let locked_only = prepare_fresh(&f.editor);
    let locked_out = session(Arc::clone(&locked_only), FRAMES, 64);
    let foundation_sum = SUB_VAL + KICK_VAL;
    assert!(
        (locked_out[64][0] - foundation_sum).abs() < 1e-5,
        "expected foundation only ({foundation_sum}), got {:?}",
        locked_out[64]
    );

    // Regular-solo `motion_a` inside the muted Motion group:
    // Main must carry entire Foundation (`sub + kick`) PLUS polarity-inverted `motion_a`
    // (processed by Motion's group-head Utility), while `motion_b` remains silent!
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: motion_a,
            exclusive: false,
        }))
        .unwrap();
    let combined_project = f.editor.project().clone();
    let combined_fresh = prepare_fresh(&f.editor);
    let combined_incremental = Arc::new(
        PreparedRevision::try_prepare_incremental(
            &locked_project,
            &combined_project,
            locked_only.as_ref(),
        )
        .unwrap()
        .expect("solo toggle must hit incremental prepare path"),
    );
    let expected = foundation_sum - MOTION_A_VAL;
    for (label, rev) in [
        ("fresh", Arc::clone(&combined_fresh)),
        ("incremental", combined_incremental),
    ] {
        let scalar = session(Arc::clone(&rev), FRAMES, 1);
        let block = session(Arc::clone(&rev), FRAMES, 64);
        assert!(
            (scalar[64][0] - expected).abs() < 1e-5 && (scalar[64][1] - expected).abs() < 1e-5,
            "{label} scalar mismatch: got {:?}, expected {expected}",
            scalar[64]
        );
        assert!(
            (block[64][0] - expected).abs() < 1e-5 && (block[64][1] - expected).abs() < 1e-5,
            "{label} block mismatch: got {:?}, expected {expected}",
            block[64]
        );
    }

    // Clear regular solo: returns cleanly to Foundation only via incremental update.
    f.editor
        .execute(Command::from(hex_project::TrackCommand::ClearAllSolos))
        .unwrap();
    let restored = Arc::new(
        PreparedRevision::try_prepare_incremental(
            &combined_project,
            f.editor.project(),
            combined_fresh.as_ref(),
        )
        .unwrap()
        .expect("clearing solo must hit incremental prepare path"),
    );
    let restored_out = session(restored, FRAMES, 64);
    assert!(
        (restored_out[64][0] - foundation_sum).abs() < 1e-5,
        "expected restored foundation only ({foundation_sum}), got {:?}",
        restored_out[64]
    );
}

#[test]
fn retained_fader_input_keeps_the_mix_and_recording_aligned_until_stop() {
    for parallel in [&[][..], &[8][..]] {
        let f = fixture(&[&[3], parallel], 300);
        let revision = prepare(&f).unwrap();
        let normal = session(Arc::clone(&revision), 308, 256);
        let reference = prepare(&fixture(&[&[3, 5], parallel], 300)).unwrap();
        let expected = session(reference, 308, 256);
        for partition in [1, 63, 256] {
            let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
            playback
                .retain_recording_input_on_control(f.tracks[0], 5)
                .unwrap();
            playback
                .prime_recording_input(f.tracks[0], &[[0.0; 2]; 5], &[])
                .unwrap();
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            let ids = [crate::OutputCaptureId::Track(f.tracks[0])];
            let mut main = [[0.; 2]; 308];
            let mut recorded = [[0.; 2]; 308];
            for (output, tap) in main
                .chunks_mut(partition)
                .zip(recorded.chunks_mut(partition))
            {
                let plan = playback.output_capture_plan(&ids, output.len()).unwrap();
                let mut views = [tap];
                let mut capture = crate::OutputCapture::new(&plan, &mut views);
                playback.render_with_capture(output, &mut capture).unwrap();
            }
            assert_eq!(
                recorded.iter().position(|v| *v != [0.; 2]),
                Some(8),
                "the fader input lost its five retained frames"
            );
            assert_eq!(recorded[8..], f.samples);
            assert_eq!(main.as_slice(), expected);
            assert_eq!(playback.main_output_latency_frames(), 8);
            playback.apply(SessionPlaybackCommand::Stop).unwrap();
            assert_eq!(
                playback.main_output_latency_frames(),
                revision.arrangement().main_latency_frames()
            );
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            playback.render(&mut main).unwrap();
            assert_eq!(main.as_slice(), normal);
        }
    }
}

#[test]
fn retained_fader_input_accounts_for_both_plans_and_releases_only_once() {
    use crate::audio_storage::Owner;

    let f = fixture(&[&[3], &[]], 300);
    let revision = prepare(&f).unwrap();
    let (graph, declaration) =
        SignalGraph::prepare_owned(revision.arrangement(), &[], f.editor.project())
            .unwrap()
            .into_paired_parts_on_control();
    let mut runtime = SignalRuntime::new(Arc::clone(&graph)).unwrap();
    let normal_bytes = runtime.storage_bytes().unwrap();
    assert!(
        runtime
            .retain_input_on_control(f.tracks[0], MAX_COMPENSATION_FRAMES)
            .is_err()
    );
    assert!(Arc::ptr_eq(&runtime.graph, &graph));
    runtime.retain_input_on_control(f.tracks[0], 5).unwrap();
    assert!(runtime.retain_input_on_control(f.tracks[1], 5).is_err());
    assert!(
        runtime
            .prime_retained_input(f.tracks[1], &[[1.; 2]; 5], &[])
            .is_err()
    );
    assert!(
        runtime
            .prime_retained_input(f.tracks[0], &[[1.; 2]; 4], &[])
            .is_err()
    );
    assert_eq!(runtime.graph.track_output_arrival(0), Some(8));
    let bytes = runtime.storage_bytes().unwrap();
    assert!(bytes > normal_bytes);
    {
        let mut ledger = crate::AudioRootStorageLedger::try_new_on_control(
            crate::AudioStorageLedgerReservation {
                data_rows: 32,
                handle_rows: 32,
                root_rows: 1,
                max_retained_bytes: usize::MAX,
                max_construction_peak_bytes: usize::MAX,
            },
        )
        .unwrap();
        ledger
            .shared(
                &graph,
                declaration.parts(&graph),
                Owner::exclusive(&graph),
                crate::audio_only_inputs::handle().unwrap(),
                None,
            )
            .unwrap();
        runtime
            .visit_fresh_candidate_storage(&graph, &mut ledger)
            .unwrap();
        ledger.validate_closed_shared_handles().unwrap();
    }
    runtime.release_retained_input();
    runtime.release_retained_input();
    assert!(Arc::ptr_eq(&runtime.graph, &graph));
    assert_eq!(runtime.storage_bytes(), Some(bytes));
    assert!(
        runtime
            .prime_retained_input(f.tracks[0], &[[1.; 2]; 5], &[])
            .is_err()
    );
}

fn fader_runtime(f: &Fixture) -> SignalRuntime {
    let revision = prepare(f).unwrap();
    SignalRuntime::new(Arc::clone(
        revision.arrangement().signal_graph.as_ref().unwrap(),
    ))
    .unwrap()
}

fn remove_fader_device(f: &mut Fixture, position: usize) {
    let device = f.editor.project().track(f.tracks[0]).unwrap().devices()[position].id();
    f.editor
        .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
            device,
        )))
        .unwrap();
}

#[test]
fn retained_fader_removal_carries_the_wrapped_input_and_parallel_history() {
    let mut f = fixture(&[&[3, 5], &[2]], 300);
    let track = f.tracks[0];
    let mut old = fader_runtime(&f);
    let TrackOutput::Main { edge } = old.graph.tracks[1].output else {
        panic!("expected direct track")
    };
    let sibling = [
        [0.10; 2], [0.20; 2], [0.30; 2], [0.40; 2], [0.50; 2], [0.60; 2],
    ];
    old.delays
        .prime_edge_history(old.graph.pre_main_edges[edge], &sibling, &[])
        .unwrap();

    remove_fader_device(&mut f, 1);
    let mut candidate = fader_runtime(&f);
    candidate.retain_input_on_control(track, 5).unwrap();
    assert!(candidate.can_preview_fader_cut(&old));
    assert!(!candidate.can_copy_from(&old, None));
    assert!(candidate.copy_from(&old, None).is_err());
    let pcm = [[0.11; 2], [0.22; 2], [0.33; 2], [0.44; 2], [0.55; 2]];
    candidate
        .prime_retained_input(track, &pcm[..3], &pcm[3..])
        .unwrap();
    assert!(candidate.can_copy_from(&old, None));
    candidate.copy_from(&old, None).unwrap();

    // A later edit must take over the running delay, without another retired endpoint.
    let mut next = fader_runtime(&f);
    next.retain_input_on_control(track, 5).unwrap();
    next.copy_from(&candidate, None).unwrap();
    next.delays.begin_transaction().unwrap();
    let mut frames = [[0.0; 2]; 5];
    next.delay_fader_input(0, &mut frames).unwrap();
    assert_eq!(frames, pcm);
    for sample in sibling {
        assert_eq!(next.route_track_output(1, [0.0; 2]).unwrap(), sample);
    }
    next.delays.commit_transaction().unwrap();
}

#[test]
fn retained_fader_removal_rejects_another_stage_owner_or_duration() {
    for (position, owner, delay) in [(0, 0, 5), (1, 1, 5), (1, 0, 4)] {
        let mut f = fixture(&[&[5, 5], &[5], &[12]], 300);
        let old = fader_runtime(&f);
        remove_fader_device(&mut f, position);
        let mut candidate = fader_runtime(&f);
        let track = f.tracks[owner];
        candidate.retain_input_on_control(track, delay).unwrap();
        candidate
            .prime_retained_input(track, &[[0.25; 2]; 5][..delay as usize], &[])
            .unwrap();
        assert!(candidate.copy_from(&old, None).is_err());
    }
}
