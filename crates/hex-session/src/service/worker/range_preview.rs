//! One bounded pass on a private section runtime. Synchronous worker
//! ownership keeps borrowed device resources within the existing admission.
//! No audio-graph installation, project edits, playback commands or file writes.
use super::WorkerState;
use crate::service::{
    MetronomeScene, OfflineBounceSource, RequestCancellation, ScenePages, resident_audio,
};
use hex_engine::{Audio, SessionPlayback, native_device_resources::ControlSamplerSelection};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) fn render_scene(
    worker: &mut WorkerState<'_>,
    generation: u64,
    revision: u64,
    source: MetronomeScene,
    cancel: &AtomicBool,
) -> Result<hex_engine::playback::MetronomeLoop, String> {
    use hex_engine::playback::MetronomeLoop;
    use hex_project::BeatTime;

    if worker.doc.project_generation != generation || worker.doc.revision != revision {
        return Err("project changed · choose the scene again".into());
    }
    let project = worker.doc.session.project();
    let (start, end) = match source {
        MetronomeScene::Arrangement(id) => {
            let section = project
                .arrangement_section(id)
                .ok_or("scene no longer exists")?;
            (section.start(), section.end())
        }
        MetronomeScene::Console(id) => {
            let end = project
                .console_scene_copy_end(id, BeatTime::ZERO)
                .map_err(|e| e.to_string())?;
            (BeatTime::ZERO, end)
        }
    };
    let map = project.shared_tempo_map();
    let first = map.beat_to_frame(start).map_err(|e| e.to_string())?;
    let last = map.beat_to_frame(end).map_err(|e| e.to_string())?;
    let frames = last
        .checked_sub(first)
        .filter(|n| *n > 0)
        .ok_or("empty metronome scene")?;
    if frames > MetronomeLoop::MAX_FRAMES as u64 {
        return Err(format!(
            "scene too long · use up to {} seconds at this sample rate",
            MetronomeLoop::MAX_FRAMES / map.sample_rate() as usize
        ));
    }
    let pcm = render_pass(
        worker,
        revision,
        first,
        frames as usize,
        Some(source),
        cancel,
    )?;
    MetronomeLoop::new(pcm, &map, start, end).map_err(|e| e.to_string())
}

pub(super) fn render(
    worker: &mut WorkerState<'_>,
    generation: u64,
    revision: u64,
    start: u64,
    end: u64,
    cancel: &AtomicBool,
) -> Result<Audio, String> {
    let doc = &worker.doc;
    if doc.project_generation != generation || doc.revision != revision {
        return Err("project changed · reopen audition".into());
    }
    let rate = doc.session.project().sample_rate();
    let length = end
        .checked_sub(start)
        .filter(|n| *n > 0)
        .ok_or("invalid audition interval")?;
    let frames = usize::try_from(length)
        .ok()
        .filter(|n| *n <= rate as usize * 4 && *n <= 768_000)
        .ok_or("audition exceeds four seconds or 768000 frames")?;
    if doc.state.playback_requires_plugin_profile() {
        return Err("audition requires native devices · bounce hosted plug-ins first".into());
    }
    render_pass(worker, revision, start, frames, None, cancel)
}

fn render_pass(
    worker: &mut WorkerState<'_>,
    revision: u64,
    start: u64,
    frames: usize,
    scene: Option<MetronomeScene>,
    cancel: &AtomicBool,
) -> Result<Audio, String> {
    let console = match scene {
        Some(MetronomeScene::Console(id)) => Some(id),
        _ => None,
    };
    let doc = &worker.doc;
    let session = &doc.session;
    let rate = session.project().sample_rate();
    let pass = Section {
        start,
        frames,
        rate,
    };
    if cancel.load(Ordering::Acquire) {
        return Err("audition cancelled".into());
    }
    if session.audio_mode() != crate::DocumentAudioMode::Resident {
        return Err("audition requires resident audio".into());
    }
    let media = &worker.media;
    let (_, prepared) = media
        .compiled
        .as_ref()
        .filter(|(r, _)| *r == revision)
        .ok_or("audition requires a current audio graph")?;
    let requires_host = doc.state.playback_requires_plugin_profile();
    let (region, latency) = pass.region(prepared)?;
    let (resources, pages) = if worker.io.events.resident_publication_enabled() {
        let snapshot = media
            .resident_snapshot
            .as_ref()
            .filter(|s| Arc::ptr_eq(&s.prepared, prepared))
            .ok_or("audition source is changing")?;
        if scene.is_none() && snapshot.file_sources.is_some() {
            return Err("audition requires fully resident sources".into());
        }
        let sink = worker
            .io
            .events
            .resident_audio()
            .ok_or("audition output unavailable")?;
        let admission = worker.io.export_lane.admission_with_resident_owners(
            Some(ControlSamplerSelection {
                sources: media.current_sources.as_ref(),
                prepared: Some(prepared),
            }),
            media.resident_seek.as_ref(),
            media.resident_preview.as_ref(),
        );
        if requires_host {
            let control = hex_export::ExportControl::default();
            let cancellation = RequestCancellation::new(
                Arc::clone(&session.shutdown),
                Arc::clone(&doc.document_intent),
                doc.document_intent.load(Ordering::Acquire),
            )
            .with_bounce(&control);
            let context = hex_engine::AudioSourceContext {
                project_generation: doc.project_generation,
                editor_revision: revision,
            };
            let private = resident_audio::prepare_private_render(
                session,
                sink,
                admission,
                Some(snapshot),
                resident_audio::PrivateRender {
                    context,
                    cancellation: &cancellation,
                    control: &control,
                    scene: scene.map(|source| (source, frames, cancel)),
                },
            )?;
            let snapshot = private.snapshot;
            let (_, latency) = pass.region(&snapshot.prepared)?;
            let mut runtime =
                SessionPlayback::prepare_interactive_arrangement_preroll_with_device_resources(
                    Arc::clone(&snapshot.prepared),
                    &snapshot.resources,
                    start,
                    0,
                    false,
                    cancel,
                )
                .map_err(|e| format!("cannot prepare metronome scene · {e:?}").to_lowercase())?;
            let host = Hosted {
                owner: private.owner,
                control,
                cancellation,
            };
            return pass.print(
                &mut runtime,
                latency,
                console,
                Some(host),
                private.pages,
                cancel,
            );
        }
        let pages = match scene {
            Some(source) => snapshot.scene_pages(sink, source, cancel)?,
            None => None,
        };
        let page_bytes = pages
            .as_ref()
            .map_or(Ok(0), |reader| reader.storage_bytes())?;
        let bytes = SessionPlayback::section_runtime_allowance(prepared, region)
            .map_err(|e| e.to_string())?
            .checked_add(frames * std::mem::size_of::<hex_engine::Frame>() * 2)
            .and_then(|bytes| bytes.checked_add(page_bytes))
            .ok_or("audition storage overflow")?;
        session
            .admit_resident_seek(snapshot, sink, admission, bytes)
            .map_err(|e| e.to_string())?;
        (Some(&snapshot.resources), pages)
    } else if requires_host {
        return Err("scene capture requires a private plug-in host".into());
    } else {
        (None, None)
    };
    let mut runtime = SessionPlayback::prepare_section_arrangement_preroll(
        Arc::clone(prepared),
        resources,
        region,
        0,
        cancel,
    )
    .map_err(|e| format!("cannot prepare arrangement audition · {e:?}").to_lowercase())?;
    pass.print(&mut runtime, latency, console, None, pages, cancel)
}

struct Hosted {
    owner: Box<dyn OfflineBounceSource>,
    control: hex_export::ExportControl,
    cancellation: RequestCancellation,
}

struct Section {
    start: u64,
    frames: usize,
    rate: u32,
}

impl Section {
    fn region(
        &self,
        prepared: &hex_engine::PreparedRevision,
    ) -> Result<(hex_project::LoopRegion, usize), String> {
        // Use the latency of the graph we will actually render. Include the
        // pipeline fill in the region so the last sample cannot wrap early.
        let latency = prepared.arrangement().main_latency_frames() as usize;
        if latency > self.rate as usize || latency > 192_000 {
            return Err("audition latency exceeds one second or 192000 frames".into());
        }
        let tail = self
            .start
            .checked_add(self.frames as u64)
            .and_then(|end| end.checked_add(latency as u64))
            .ok_or("audition tail overflow")?;
        let region = hex_project::LoopRegion::new(self.start, tail, true)
            .map_err(|_| "invalid audition interval")?;
        Ok((region, latency))
    }

    fn print(
        &self,
        runtime: &mut SessionPlayback,
        mut latency: usize,
        console: Option<hex_project::SceneId>,
        mut hosted: Option<Hosted>,
        mut pages: Option<Box<dyn ScenePages>>,
        cancel: &AtomicBool,
    ) -> Result<Audio, String> {
        let frames = self.frames;
        let mut quantum = 256;
        if let Some(host) = &mut hosted {
            quantum = quantum.min(host.owner.max_block_frames());
            if quantum == 0 || host.owner.requires_realtime_fallback() {
                return Err("plug-in does not support offline scene capture".into());
            }
            host.owner
                .configure_playback(runtime)
                .map_err(|e| e.to_string())?;
            if console.is_none() {
                runtime
                    .apply(hex_engine::SessionPlaybackCommand::Play)
                    .map_err(|e| e.to_string())?;
            }
        }
        if let Some(scene) = console {
            use hex_engine::{LaunchQuantization, SessionPlaybackCommand as Command};
            // Only this fresh renderer changes routes. Empty slots must not inherit
            // Arrangement audio, and a follow action must not change the print.
            let quantization = LaunchQuantization::Immediate;
            for command in [
                // Configure routes while stopped, bypassing live launch lead-ins.
                Command::Stop,
                Command::StopAllClips { quantization },
                Command::LaunchScene {
                    scene,
                    quantization,
                },
                Command::CancelPending { track: None },
                Command::Play,
            ] {
                runtime
                    .apply(command)
                    .map_err(|e| format!("cannot render console scene · {e}"))?;
            }
        }
        let mut render = |block: &mut [hex_engine::Frame]| {
            render_block(
                runtime,
                block,
                hosted.as_mut(),
                pages.as_deref_mut(),
                cancel,
            )
        };
        let mut scratch = [[0.; 2]; 256];
        while latency > 0 {
            let n = latency.min(quantum);
            render(&mut scratch[..n])?;
            latency -= n;
        }
        let mut pcm = Vec::new();
        pcm.try_reserve_exact(frames)
            .map_err(|_| "not enough memory for audition")?;
        pcm.resize(frames, [0.; 2]);
        for block in pcm.chunks_mut(quantum) {
            render(block)?;
        }
        if let Some(mut host) = hosted {
            host.owner
                .finish(&host.control)
                .map_err(|e| e.to_string())?;
            if host.cancellation.is_cancelled() {
                return Err("scene capture cancelled".into());
            }
        }
        if let Some(pages) = pages {
            pages.finish(cancel)?;
        }
        if cancel.load(Ordering::Acquire) {
            return Err("audition cancelled".into());
        }
        Audio::new(self.rate, pcm).map_err(|e| e.to_string())
    }
}

fn scene_page_error(error: hex_engine::ArrangementPrerollError) -> String {
    use hex_engine::ArrangementPrerollError;
    match error {
        ArrangementPrerollError::Cancelled => "scene capture cancelled".into(),
        ArrangementPrerollError::MediaPreparation(message) => {
            format!("cannot read scene audio · {message}")
        }
        other => format!("cannot prepare scene audio · {other:?}").to_lowercase(),
    }
}

/// Page demand can split a block at a loop, launch or tempo boundary. Keep
/// the exact window pinned through DSP, including during latency compensation.
fn render_block(
    runtime: &mut SessionPlayback,
    mut output: &mut [hex_engine::Frame],
    mut hosted: Option<&mut Hosted>,
    mut pages: Option<&mut (dyn ScenePages + 'static)>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    while !output.is_empty() {
        if cancel.load(Ordering::Acquire) {
            return Err("audition cancelled".into());
        }
        let width = match pages.as_deref_mut() {
            Some(reader) => reader
                .prepare_chunk(runtime, output.len(), cancel)
                .map_err(scene_page_error)?,
            None => output.len(),
        };
        if width == 0 || width > output.len() {
            return Err("invalid scene audio window".into());
        }
        let (block, rest) = output.split_at_mut(width);
        if let Some(host) = &mut hosted {
            if host.cancellation.is_cancelled() {
                return Err("scene capture cancelled".into());
            }
            let media = pages
                .as_deref_mut()
                .map(|p| p as &mut dyn hex_engine::MediaPages);
            host.owner
                .render_block(runtime, block, media, &host.control)
                .map_err(|e| e.to_string())?;
        } else if let Some(reader) = pages.as_deref_mut() {
            runtime
                .render_with_pages_and_post_node_observer(block, reader, None)
                .map_err(|e| e.to_string())?;
        } else {
            runtime.render(block).map_err(|e| e.to_string())?;
        }
        if let Some(reader) = pages.as_deref_mut() {
            reader.complete_chunk().map_err(scene_page_error)?;
        }
        output = rest;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{Event, Request, Service};
    fn next(service: &Service) -> Event {
        let event = receive(service);
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    }
    fn receive(service: &Service) -> Event {
        let deadline = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
        loop {
            if let Ok(event) = service.try_event() {
                return event;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[test]
    fn scene_metronome_prints_only_the_chosen_scene_without_edits() {
        use crate::service::MetronomeScene;
        use hex_project::ClipCommand;
        let dir = crate::test_temp::TempDir::new("private-scene");
        let service = Service::new(48000, 8, 1_000_000).unwrap();
        next(&service);
        for (name, sample) in [("beat", [0.09, 0.]), ("other", [0., 0.08])] {
            let path = dir.path().join(format!("{name}.wav"));
            hex_export::write_float_wav_new(
                &path,
                48000,
                24000,
                &AtomicBool::new(false),
                |block| {
                    block.fill(sample);
                    Ok(())
                },
            )
            .unwrap();
            service.submit(Request::Import(path)).unwrap();
            next(&service);
        }
        service
            .submit(Request::Edit(
                ClipCommand::AddScene {
                    name: "beat".into(),
                }
                .into(),
            ))
            .unwrap();
        let state = next(&service).state;
        let scene = state.project.scenes().last().unwrap().id();
        let track = state.project.tracks()[0].id();
        let asset = state.project.assets().next().unwrap().id();
        service
            .submit(Request::Edit(
                ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "beat".into(),
                    asset,
                    source_start: 0,
                    source_end: 24000,
                }
                .into(),
            ))
            .unwrap();
        let before = next(&service).state;
        let section = before.project.arrangement_sections()[0].id();
        let render = |source, revision, cancelled| {
            let (reply, rx) = std::sync::mpsc::sync_channel(1);
            let request = Request::RenderMetronomeScene {
                project_generation: 0,
                revision,
                source,
                cancel: Arc::new(AtomicBool::new(cancelled)),
                reply,
            };
            assert!(request.is_read_only_observation());
            service.submit(request).unwrap();
            let result = rx.recv_timeout(crate::test_wait::HANG_BOUND).unwrap();
            let after = next(&service).state;
            assert_eq!(before.revision, after.revision);
            assert_eq!(before.project.snapshot(), after.project.snapshot());
            result
        };
        let arrangement =
            render(MetronomeScene::Arrangement(section), before.revision, false).unwrap();
        let row = MetronomeScene::Console(scene);
        let console = render(row, before.revision, false).unwrap();
        let beat = 1 << 31;
        assert!(arrangement.sample(beat)[0] > 0.02);
        assert!(arrangement.sample(beat)[1] > 0.02);
        assert!(console.sample(beat)[0] > 0.02);
        assert_eq!(console.sample(beat)[1], 0.);
        assert!(render(row, before.revision - 1, false).is_err());
        assert!(render(row, before.revision, true).is_err());
        // Installing the chosen print is a separate document preference. Undo
        // the source cell and reopen the saved song without re-rendering it.
        let saved =
            hex_project::SceneMetronome::new("beat", Arc::clone(console.print()), true).unwrap();
        let select = |scene| Request::SetSceneMetronome {
            project_generation: 0,
            scene,
        };
        service.submit(select(saved.clone())).unwrap();
        let selected = next(&service);
        assert!(selected.state.unsaved);
        assert_eq!(selected.state.revision, before.revision);
        assert_eq!(selected.state.project.scene_metronome(), Some(&saved));
        service.submit(Request::Undo).unwrap();
        let undone = next(&service);
        assert!(undone.state.project.session_cells().is_empty());
        assert_eq!(undone.state.project.scene_metronome(), Some(&saved));
        let path = dir.path().join("printed.hex");
        service.submit(Request::SaveNew(path.clone())).unwrap();
        assert!(!next(&service).state.unsaved);
        service.submit(Request::Open(path)).unwrap();
        let opened = next(&service);
        assert!(opened.project_replaced && opened.state.project.session_cells().is_empty());
        let restored = opened.state.project.scene_metronome().unwrap();
        assert_eq!(restored, &saved);
        let playback =
            hex_engine::playback::MetronomeLoop::from_print(Arc::clone(restored.print())).unwrap();
        for phase in [0, beat, beat + 1, 1 << 32, u64::MAX] {
            assert_eq!(playback.sample(phase), console.sample(phase));
        }
        service.submit(select(saved.with_selected(false))).unwrap();
        let stale = receive(&service);
        assert!(stale.error.is_some());
        assert_eq!(stale.state.project.scene_metronome(), Some(&saved));
    }

    #[test]
    fn scene_metronome_renders_a_console_instrument_for_one_cycle() {
        use hex_project::{
            BeatTime, ClipCommand, Created, MidiCommand, TrackCommand, TrackDeviceSlot,
        };
        let service = Service::new(48000, 8, 1_000_000).unwrap();
        next(&service);
        let edit = |command| {
            service.submit(Request::Edit(command)).unwrap();
            next(&service)
        };
        let Some(Created::Track(track)) = edit(
            TrackCommand::InsertTrackWithDevice {
                name: "beat".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
            .into(),
        )
        .created
        else {
            panic!("track")
        };
        let Some(Created::Scene(scene)) = edit(
            ClipCommand::AddScene {
                name: "pulse".into(),
            }
            .into(),
        )
        .created
        else {
            panic!("scene")
        };
        let Some(Created::SessionClip(clip)) = edit(
            ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "pulse".into(),
                source_length: BeatTime::ONE,
            }
            .into(),
        )
        .created
        else {
            panic!("clip")
        };
        let event = edit(
            MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_raw(1 << 31),
                pitch: 60,
                channel: 0,
                velocity: 110,
            }
            .into(),
        );
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        service
            .submit(Request::RenderMetronomeScene {
                project_generation: 0,
                revision: event.state.revision,
                source: crate::service::MetronomeScene::Console(scene),
                cancel: Default::default(),
                reply,
            })
            .unwrap();
        let audio = rx
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
            .unwrap();
        let at = (1..128)
            .map(|i| i << 22)
            .find(|&at| audio.sample(at)[0].abs() > 0.001)
            .unwrap();
        assert_eq!(audio.sample(at), audio.sample(BeatTime::ONE.raw() + at));
    }

    #[test]
    fn private_pass_observes_both_sides_without_authored_loop_or_history_changes() {
        let dir = crate::test_temp::TempDir::new("transition");
        let path = dir.path().join("join.wav");
        let mut frame = 0;
        hex_export::write_float_wav_new(&path, 48000, 8192, &AtomicBool::new(false), |block| {
            for p in block {
                *p = if frame < 4096 { [0.4; 2] } else { [-0.2; 2] };
                frame += 1;
            }
            Ok(())
        })
        .unwrap();
        let service = Service::new(48000, 8, 1_000_000).unwrap();
        next(&service);
        service.submit(Request::Import(path)).unwrap();
        next(&service);
        service
            .submit(Request::Edit(
                hex_project::TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 512,
                    enabled: true,
                }
                .into(),
            ))
            .unwrap();
        let before = next(&service).state;
        let run = |revision, end, cancelled| {
            let (reply, rx) = std::sync::mpsc::sync_channel(1);
            let request = Request::PreviewArrangementRange {
                project_generation: 0,
                revision,
                start: 2048,
                end,
                cancel: Arc::new(AtomicBool::new(cancelled)),
                reply,
            };
            assert!(request.is_read_only_observation());
            service.submit(request).unwrap();
            let result = rx.recv_timeout(crate::test_wait::HANG_BOUND).unwrap();
            let after = next(&service).state;
            assert_eq!(before.revision, after.revision);
            assert_eq!(before.project.snapshot(), after.project.snapshot());
            result
        };
        let pcm = run(before.revision, 6144, false).unwrap();
        assert_eq!(pcm.frames().len(), 4096);
        assert!(pcm.frames()[1024][0] > 0.1);
        assert!(pcm.frames()[3072][0] < -0.05);
        assert!(run(before.revision - 1, 6144, false).is_err());
        assert!(run(before.revision, 6144, true).is_err());
        assert!(run(before.revision, u64::MAX, false).is_err());
        service.submit(Request::Undo).unwrap();
        assert_eq!(next(&service).state.project.loop_region(), None);
    }

    #[test]
    fn private_pass_aligns_a_lookahead_impulse() {
        let dir = crate::test_temp::TempDir::new("matched-latency");
        let path = dir.path().join("click.wav");
        let mut frame = 0;
        hex_export::write_float_wav_new(&path, 48000, 8192, &AtomicBool::new(false), |block| {
            for pair in block {
                *pair = if frame == 3072 || frame == 6100 {
                    [0.125; 2]
                } else {
                    [0.; 2]
                };
                frame += 1;
            }
            Ok(())
        })
        .unwrap();
        let service = Service::new(48000, 8, 1_000_000).unwrap();
        next(&service);
        service.submit(Request::Import(path)).unwrap();
        let track = next(&service).state.project.tracks()[0].id();
        let state = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            hex_lattice_contract::DeviceTypeId::from_static("hex.limiter"),
        )
        .unwrap();
        service
            .submit(Request::Edit(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                }
                .into(),
            ))
            .unwrap();
        let event = next(&service);
        assert!(
            event
                .playback
                .as_ref()
                .and_then(crate::service::Playback::prepared_revision)
                .unwrap()
                .arrangement()
                .main_latency_frames()
                > 0
        );
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        service
            .submit(Request::PreviewArrangementRange {
                project_generation: 0,
                revision: event.state.revision,
                start: 2048,
                end: 6144,
                cancel: Arc::new(AtomicBool::new(false)),
                reply,
            })
            .unwrap();
        let audio = rx
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
            .unwrap();
        let hits: Vec<_> = audio
            .frames()
            .iter()
            .enumerate()
            .filter(|(_, pair)| pair[0].abs() > 0.05)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(hits, [1024, 4052]);
    }
}
