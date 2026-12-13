//! One short pass on a private transient section runtime. Synchronous worker
//! ownership keeps borrowed device resources within the existing admission.
//! No audio-graph installation, project edits, playback commands or file writes.
use super::WorkerState;
use hex_engine::{Audio, SessionPlayback, native_device_resources::ControlSamplerSelection};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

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
    if cancel.load(Ordering::Acquire) {
        return Err("audition cancelled".into());
    }
    let session = &doc.session;
    let rate = session.project().sample_rate();
    let length = end
        .checked_sub(start)
        .filter(|n| *n > 0)
        .ok_or("invalid audition interval")?;
    let frames = usize::try_from(length)
        .ok()
        .filter(|n| *n <= rate as usize * 4 && *n <= 768_000)
        .ok_or("audition exceeds four seconds or 768000 frames")?;
    if session.audio_mode() != crate::DocumentAudioMode::Resident {
        return Err("audition requires resident audio".into());
    }
    if doc.state.playback_requires_plugin_profile() {
        return Err("audition requires native devices · bounce hosted plug-ins first".into());
    }
    let media = &worker.media;
    let (_, prepared) = media
        .compiled
        .as_ref()
        .filter(|(r, _)| *r == revision)
        .ok_or("audition requires a current audio graph")?;
    // Keep the private section from wrapping before the last delayed sample
    // emerges. Discard only the pipeline fill, bounded to one second.
    let mut latency = prepared.arrangement().main_latency_frames() as usize;
    if latency > rate as usize || latency > 192_000 {
        return Err("audition latency exceeds one second or 192000 frames".into());
    }
    let tail = end
        .checked_add(latency as u64)
        .ok_or("audition tail overflow")?;
    let region =
        hex_project::LoopRegion::new(start, tail, true).map_err(|_| "invalid audition interval")?;
    let resources = if worker.io.events.resident_publication_enabled() {
        let snapshot = media
            .resident_snapshot
            .as_ref()
            .filter(|s| Arc::ptr_eq(&s.prepared, prepared))
            .ok_or("audition source is changing")?;
        if snapshot.file_sources.is_some() {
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
        let bytes = SessionPlayback::section_runtime_allowance(prepared, region)
            .map_err(|e| e.to_string())?
            .checked_add(frames * std::mem::size_of::<[f32; 2]>() * 2)
            .ok_or("audition storage overflow")?;
        session
            .admit_resident_seek(snapshot, sink, admission, bytes)
            .map_err(|e| e.to_string())?;
        Some(&snapshot.resources)
    } else {
        None
    };
    let mut runtime = SessionPlayback::prepare_section_arrangement_preroll(
        Arc::clone(prepared),
        resources,
        region,
        0,
        cancel,
    )
    .map_err(|e| format!("cannot prepare arrangement audition · {e:?}").to_lowercase())?;
    let mut scratch = [[0.; 2]; 256];
    while latency > 0 {
        if cancel.load(Ordering::Acquire) {
            return Err("audition cancelled".into());
        }
        let n = latency.min(scratch.len());
        runtime
            .render(&mut scratch[..n])
            .map_err(|e| e.to_string())?;
        latency -= n;
    }
    let mut pcm = vec![[0.; 2]; frames];
    for block in pcm.chunks_mut(256) {
        if cancel.load(Ordering::Acquire) {
            return Err("audition cancelled".into());
        }
        runtime.render(block).map_err(|e| e.to_string())?;
    }
    Audio::new(rate, pcm).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{Event, Request, Service};
    fn next(service: &Service) -> Event {
        let deadline = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                return event;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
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
