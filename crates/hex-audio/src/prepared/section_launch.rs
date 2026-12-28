//! A scheduled seek or tempo edit uses the existing publication slot. The
//! callback renders the old prefix, rechecks the exact cut, then renders the
//! suffix. Stop and cancellation stay effective while either candidate waits.
use super::*;

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod midi_tests;

pub(super) enum ScheduledCutRender {
    NotHandled,
    Unchanged,
    Switched,
}

impl Callback {
    pub(super) fn scheduled_publication_due(&mut self) -> bool {
        let (deferred_slot, active_slot) = self.custody.deferred_and_active_mut();
        let Some(DeferredPublication::Ordinary(next)) = deferred_slot else {
            return true;
        };
        if let PublicationPolicy::InheritAtTempoCut(fence) = next.policy {
            return self.tempo_publication_due(fence);
        }
        let PublicationPolicy::InstallQuantizedSeekWhenReady {
            fence,
            quantization,
        } = next.policy
        else {
            return true;
        };
        let old = active_slot.and_then(ActivePublication::ordinary);
        let cancelled = next
            .fresh_runtime_cancellation
            .as_ref()
            .is_some_and(PublicationReceiptOwner::fenced_before_admission);
        let status = self.transport.status();
        let stale = old.is_none_or(|old| {
            old.revision != fence.expected_active_revision
                || old.playback.session_route_state_generation() != fence.route_state_generation
        }) || status.admitted_ticket.load(Acquire) != fence.admitted_command_ticket
            || status.last_output_fault_epoch.load(Acquire) != fence.output_fault_epoch
            || status.consumed_stop_generation.load(Acquire) != fence.consumed_stop_generation
            || status.render_fault.load(Acquire)
            || status.device_fault.load(Acquire)
            || status.pending_stop_marker.load(Acquire) != 0;
        let result = if cancelled {
            Err(PlaybackHandoffRejection::FreshRuntimeCancelled)
        } else if stale {
            Err(PlaybackHandoffRejection::RuntimeFenceChanged)
        } else if let Some(old) = old {
            let current = old.playback.performance_frame();
            if next.scheduled_cut_frame.is_none_or(|due| due < current) {
                match old.playback.quantized_seek_frame(quantization) {
                    Ok(due) => next.scheduled_cut_frame = Some(due),
                    Err(_) => {
                        return self.reject_scheduled_publication(
                            PlaybackHandoffRejection::SessionRuntime,
                        );
                    }
                }
            }
            Ok(next.scheduled_cut_frame == Some(current))
        } else {
            Err(PlaybackHandoffRejection::RuntimeFenceChanged)
        };
        match result {
            Ok(due) => due,
            Err(reason) => self.reject_scheduled_publication(reason),
        }
    }

    pub(super) fn reject_scheduled_publication(
        &mut self,
        reason: PlaybackHandoffRejection,
    ) -> bool {
        if let Some(mut next) = self.take_deferred_ordinary() {
            if let Some(streams) = next.streams.as_mut() {
                streams.cancel_install(self.custody.domain_pages_mut());
            }
            self.transport
                .status()
                .publish_rejected_revision(next.revision, reason);
            self.return_rejected_graph(next);
        }
        false
    }

    pub(super) fn prewarm_quantized_seek(&mut self, frames: usize) {
        let (deferred_slot, active_slot, domain_pages, _, _, stream_prefix) =
            self.custody.stream_install_parts_mut();
        let Some(DeferredPublication::Ordinary(next)) = deferred_slot else {
            return;
        };
        if !matches!(
            next.policy,
            PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
        ) || !next.playback.contains_streamed_sources()
        {
            return;
        }
        let Some(due) = next.scheduled_cut_frame else {
            return;
        };
        let Some(old) = active_slot.as_deref().and_then(ActivePublication::ordinary) else {
            return;
        };
        if !old.playback.playing() || old.playback.performance_frame() >= due {
            return;
        }
        let Some(streams) = next.streams.as_mut() else {
            return;
        };
        if streams
            .prepare_install(
                &mut next.playback,
                None,
                &mut crate::candidate_custody::StreamInstall {
                    domains: domain_pages,
                    pending_play: false,
                    command_prefix: stream_prefix,
                    frames,
                    fenced_restart: false,
                    foreign_continuation: false,
                    confirmed_fade: None,
                    tempo_cut: None,
                },
            )
            .is_err()
        {
            // Speculative readiness must yield cleanly; exact planning at the
            // cut re-evaluates page availability.
            streams.cancel_install(domain_pages);
        }
    }

    pub(super) fn render_scheduled_cut(
        &mut self,
        output: &mut [Frame],
        click: &mut [f32],
    ) -> Result<ScheduledCutRender, Invalid> {
        let Some((due, tempo, streamed)) =
            self.custody.deferred().and_then(|deferred| match deferred {
                DeferredPublication::Eligible(next) => next
                    .tempo_cut()
                    .map(|cut| (cut.performance_frame, true, next.streaming_enabled())),
                DeferredPublication::Ordinary(next) => match next.policy {
                    PublicationPolicy::InheritAtTempoCut(_) => next
                        .tempo_cut()
                        .map(|cut| (cut.performance_frame, true, next.streams.is_some())),
                    PublicationPolicy::InstallQuantizedSeekWhenReady { .. } => next
                        .scheduled_cut_frame
                        .map(|frame| (frame, false, next.streams.is_some())),
                    _ => None,
                },
            })
        else {
            return Ok(ScheduledCutRender::NotHandled);
        };
        let Some(old) = self.custody.active().and_then(ActivePublication::current) else {
            return Ok(ScheduledCutRender::NotHandled);
        };
        if !old.playback.playing() {
            return Ok(ScheduledCutRender::NotHandled);
        }
        let Some(distance) = due.checked_sub(old.playback.performance_frame()) else {
            return Ok(ScheduledCutRender::NotHandled);
        };
        let Ok(prefix) = usize::try_from(distance) else {
            return Ok(ScheduledCutRender::NotHandled);
        };
        // At a tempo cut or streamed quantized cut on a block boundary the
        // following block owns installation so stream promotion always checks
        // a full non-empty render window before switching.
        if prefix > output.len() || ((tempo || streamed) && prefix == output.len()) {
            return Ok(ScheduledCutRender::NotHandled);
        }
        let old_revision = old.revision;
        let (old_position, old_performance, old_loop) = (
            old.playback.position(),
            old.playback.performance_frame(),
            old.playback.audible_timing().1,
        );
        let (before, after) = output.split_at_mut(prefix);
        let (before_click, after_click) = click.split_at_mut(prefix.min(click.len()));
        self.render_project(before, 0, before_click)?;
        // Revalidate immediately before the swap, including a cancellation or
        // priority Stop racing the old prefix. Retired owners keep ordinary
        // fixed return-ring custody, including under backpressure.
        if self.deferred_eligible().is_some() {
            self.advance_eligible_publication(Some(after.len()));
        } else {
            self.advance_ordinary_publication(Some(after.len()));
        }
        let switched = self
            .custody
            .active()
            .and_then(ActivePublication::current)
            .is_some_and(|active| active.revision != old_revision);
        let suffix_start = self.scheduled_transport();
        self.render_project(after, prefix, after_click)?;
        if switched {
            if tempo || self.transport.last_install_kept_audible_clock() {
                self.transport.audible_clock_mut().push(
                    old_position,
                    old_performance,
                    prefix,
                    old_loop,
                );
            }
            let played = match (suffix_start, self.scheduled_transport()) {
                (Some((_, start, true)), Some((_, end, _))) => {
                    usize::try_from(end.saturating_sub(start))
                        .map_or(after.len(), |frames| frames.min(after.len()))
                }
                _ => 0,
            };
            self.record_audible_run(suffix_start, played);
            Ok(ScheduledCutRender::Switched)
        } else {
            Ok(ScheduledCutRender::Unchanged)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_devices::SineTable;
    use hex_engine::{Audio, LaunchQuantization, PreparedRevision, SessionPlayback};
    use hex_project::{Command, Created, Editor, LoopRegion, Project};
    use std::collections::BTreeMap;

    fn source() -> Arc<PreparedRevision> {
        source_with_latency(false)
    }

    fn source_with_latency(latency: bool) -> Arc<PreparedRevision> {
        let mut editor = Editor::new(Project::new(8_000).unwrap(), 8).unwrap();
        let Created::Imported { asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "original.wav".into(),
                sample_rate: 8_000,
                frames: 32_000,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        if latency {
            use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
            let definition = &hex_devices::limiter::DEFINITION;
            let limiter = definition
                .patch_parameter(
                    &definition.default_state().unwrap(),
                    hex_devices::limiter::parameter::LOOKAHEAD,
                    ParameterValue::Choice(2),
                )
                .unwrap();
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: limiter,
                    },
                ))
                .unwrap();
        }
        let audio = Audio::new(
            8_000,
            (0..32_000)
                .map(|frame| [((frame / 4_000) + 1) as f32 / 8.0; 2])
                .collect(),
        )
        .unwrap();
        Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::from([(asset, audio)]),
                Arc::new(SineTable::new()),
                None,
            )
            .unwrap(),
        )
    }

    fn candidate(source: &Arc<PreparedRevision>) -> Playback {
        candidate_in_region(source, LoopRegion::new(16_000, 24_000, true).unwrap())
    }

    fn candidate_in_region(source: &Arc<PreparedRevision>, region: LoopRegion) -> Playback {
        Playback::from_interactive_arrangement_preroll(
            SessionPlayback::prepare_section_arrangement_preroll(
                Arc::clone(source),
                None,
                region,
                16_000,
                &AtomicBool::new(false),
            )
            .unwrap(),
        )
        .unwrap()
    }

    fn active(source: &Arc<PreparedRevision>, frame: u64, playing: bool) -> (Control, Callback) {
        let mut playback = Playback::try_from_prepared_with_session(Arc::clone(source)).unwrap();
        playback.apply(PlaybackCommand::Seek(frame));
        if playing {
            playback.apply(PlaybackCommand::Play);
        }
        let (mut control, mut callback) = channel(source.arrangement().sample_rate()).unwrap();
        control.publish(playback).unwrap();
        callback.begin_block();
        callback.render(&mut []).unwrap();
        (control, callback)
    }

    fn fade_len(rate: u32) -> usize {
        ((u64::from(rate) * 128 + 24_000) / 48_000).max(1) as usize
    }

    fn expected_crossfade(old: f32, new: f32, fade: usize, count: usize) -> Vec<Frame> {
        (0..count)
            .map(|i| {
                let value = if i >= fade {
                    new
                } else {
                    let t = i as f32 / fade as f32;
                    old * (1.0 - t) + new * t
                };
                [value; 2]
            })
            .collect()
    }

    fn render_checked(callback: &mut Callback, output: &mut [Frame]) {
        #[cfg(feature = "allocation-probe")]
        {
            let measured = allocation_counter::measure(|| {
                callback.begin_block();
                callback.render(output).unwrap();
            });
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current
                ),
                (0, 0, 0, 0)
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        {
            callback.begin_block();
            callback.render(output).unwrap();
        }
    }

    #[test]
    fn fault_rejects_waiting_section_instead_of_waiting_on_stopped_clock() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source();
                let (mut control, mut callback) = active(&source, 3_997, true);
                let fence = control.capture_fresh_runtime_fence().unwrap();
                let revision = control
                    .publish_with_policy(
                        candidate(&source),
                        PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence,
                            quantization: LaunchQuantization::EightBars,
                        },
                    )
                    .unwrap();
                callback.report_render_fault(Some(&Invalid("injected failure")), 3_997);
                let mut output = [[1.0; 2]; 16];
                render_checked(&mut callback, &mut output);
                assert_eq!(output, [[0.0; 2]; 16]);
                assert_eq!(
                    control.status.rejected_revision(),
                    Some((revision, PlaybackHandoffRejection::RuntimeFenceChanged))
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn section_seek_captured_before_consumed_stop_is_refused() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source();
                let (mut control, mut callback) = active(&source, 0, true);
                let fence = control.capture_fresh_runtime_fence().unwrap();
                control.stop();
                render_checked(&mut callback, &mut []);
                assert!(!control.status.playing.load(Acquire));
                let revision = control
                    .publish_with_policy(
                        candidate(&source),
                        PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence,
                            quantization: LaunchQuantization::Quarter,
                        },
                    )
                    .unwrap();
                let mut output = [[1.0; 2]; 8];
                render_checked(&mut callback, &mut output);
                assert_eq!(output, [[0.0; 2]; 8]);
                assert_eq!(control.status.applied_revision.load(Acquire), 1);
                assert_eq!(
                    control.status.rejected_revision(),
                    Some((revision, PlaybackHandoffRejection::RuntimeFenceChanged))
                );
                assert_eq!(control.reclaim(), 1);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn sample_recording_keeps_both_parts_of_a_section_launch() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source();
                let (mut control, mut callback) = active(&source, 3_997, true);
                let generation = callback
                    .custody
                    .active()
                    .and_then(ActivePublication::current)
                    .unwrap()
                    .control_context_generation;
                let fence = control.capture_fresh_runtime_fence().unwrap();
                control
                    .publish_with_policy(
                        candidate(&source),
                        PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence,
                            quantization: LaunchQuantization::Quarter,
                        },
                    )
                    .unwrap();
                let mut take = control
                    .sample_recording
                    .start(generation, &[], true)
                    .unwrap();
                assert!(take.ready());
                let mut output = [[0.0; 2]; 17];
                render_checked(&mut callback, &mut output);
                callback.finish_sample_recording(true);
                let mut seen = false;
                assert_eq!(
                    take.drain(|frames, _, pcm| {
                        assert!(!seen);
                        assert_eq!(
                            crate::sample_recording::Reader::source_frames(pcm, frames, 0),
                            Some(&output[..])
                        );
                        seen = true;
                    }),
                    None
                );
                assert!(seen);
                assert_eq!(&output[..3], &[[0.125; 2]; 3]);
                assert_eq!(
                    &output[3..],
                    &expected_crossfade(0.125, 0.625, fade_len(8_000), 14)[..]
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn quantized_plain_section_launch_keeps_rendering_past_the_section_end() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source();
                let (mut control, mut callback) = active(&source, 3_997, true);
                let fence = control.capture_fresh_runtime_fence().unwrap();
                let candidate = Playback::from_interactive_arrangement_preroll(
                    SessionPlayback::prepare_interactive_arrangement_preroll_from_revision(
                        Arc::clone(&source),
                        12_000,
                        0,
                        true,
                        &AtomicBool::new(false),
                    )
                    .unwrap(),
                )
                .unwrap();
                let revision = control
                    .publish_with_policy(
                        candidate,
                        PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence,
                            quantization: LaunchQuantization::Quarter,
                        },
                    )
                    .unwrap();

                let mut output = [[0.0; 2]; 16];
                render_checked(&mut callback, &mut output);
                assert_eq!(&output[..3], &[[0.125; 2]; 3]);
                assert_eq!(
                    &output[3..],
                    &expected_crossfade(0.125, 0.5, fade_len(8_000), 13)[..]
                );
                assert_eq!(control.status.applied_revision.load(Acquire), revision);
                assert_eq!(control.status.position.load(Acquire), 12_013);
                assert!(control.status.playing.load(Acquire));
                let active = callback
                    .custody
                    .active()
                    .and_then(ActivePublication::ordinary)
                    .unwrap();
                assert_eq!(active.playback.section_loop(), None);
                assert_eq!(control.reclaim(), 1);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn section_cut_tracks_audible_position_with_latency() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source_with_latency(true);
                let latency = source.arrangement().main_latency_frames() as usize;
                assert!(latency > 14);
                for block in [1, 17, 257] {
                    let (mut control, mut callback) = active(&source, 3_997, true);
                    let fence = control.capture_fresh_runtime_fence().unwrap();
                    control
                        .publish_with_policy(
                            candidate_in_region(
                                &source,
                                LoopRegion::new(16_000, 16_064, true).unwrap(),
                            ),
                            PublicationPolicy::InstallQuantizedSeekWhenReady {
                                fence,
                                quantization: LaunchQuantization::Quarter,
                            },
                        )
                        .unwrap();
                    let mut before = [[0.0; 2]; 2];
                    for chunk in before.chunks_mut(block) {
                        render_checked(&mut callback, chunk);
                    }
                    assert_eq!(control.status.position.load(Relaxed), 3_999);
                    assert_eq!(control.status.audible_position.load(Relaxed), 3_997);
                    let mut first = [[0.0; 2]; 15];
                    for chunk in first.chunks_mut(block) {
                        render_checked(&mut callback, chunk);
                    }
                    assert_eq!(control.status.position.load(Relaxed), 16_014);
                    // Warm latency pipeline retains outgoing audible history until
                    // `latency` frames have drained after the cut.
                    assert_eq!(
                        control.status.audible_position.load(Relaxed),
                        3_997,
                        "block {block}"
                    );
                    let mut rest = vec![[0.0; 2]; latency + 80 - 14];
                    for chunk in rest.chunks_mut(block) {
                        render_checked(&mut callback, chunk);
                    }
                    assert_eq!(
                        control.status.position.load(Relaxed),
                        16_000 + ((latency + 80) % 64) as u64,
                        "block {block}"
                    );
                    assert_eq!(
                        control.status.audible_position.load(Relaxed),
                        16_016,
                        "block {block}"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn cancelled_section_cut_keeps_old_audible_history() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source_with_latency(true);
                assert!(source.arrangement().main_latency_frames() > 17);
                let (mut control, mut callback) = active(&source, 3_997, true);
                let fence = control.capture_fresh_runtime_fence().unwrap();
                let revision = control
                    .publish_with_policy(
                        candidate(&source),
                        PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence,
                            quantization: LaunchQuantization::Quarter,
                        },
                    )
                    .unwrap();
                assert_eq!(
                    control.cancel_fresh_runtime_publication(revision),
                    FreshRuntimeCancellationResult::Cancelled
                );
                render_checked(&mut callback, &mut [[0.0; 2]; 17]);
                assert_eq!(control.status.position.load(Relaxed), 4_014);
                assert_eq!(control.status.audible_position.load(Relaxed), 3_997);
                assert_eq!(
                    control.status.rejected_revision(),
                    Some((revision, PlaybackHandoffRejection::FreshRuntimeCancelled))
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn section_cut_preserves_warm_audible_history_when_performance_clock_matches() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source_with_latency(true);
                let latency = source.arrangement().main_latency_frames() as u64;
                assert!(latency > 17);
                for (prerender, expected_pos, expected_audible) in [
                    (97, 4_014, 3_900 + 97 + 17 - latency),
                    (100, 4_017, 3_900 + 100 + 17 - latency),
                ] {
                    let (mut control, mut callback) = active(&source, 3_900, true);
                    render_checked(&mut callback, &mut vec![[0.0; 2]; prerender]);
                    let fence = control.capture_fresh_runtime_fence().unwrap();
                    control
                        .publish_with_policy(
                            candidate_in_region(
                                &source,
                                LoopRegion::new(4_000, 4_064, true).unwrap(),
                            ),
                            PublicationPolicy::InstallQuantizedSeekWhenReady {
                                fence,
                                quantization: LaunchQuantization::Quarter,
                            },
                        )
                        .unwrap();
                    render_checked(&mut callback, &mut [[0.0; 2]; 17]);
                    assert_eq!(control.status.position.load(Relaxed), expected_pos);
                    assert_eq!(
                        control.status.audible_position.load(Relaxed),
                        expected_audible
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn monitor_click_uses_the_new_downbeat_at_the_exact_section_cut() {
        let source = source();
        let render = |enabled| {
            let (mut control, mut callback) = active(&source, 3_997, true);
            control
                .reference_player
                .set_monitor_band(crate::reference_player::MonitorBand::Sub)
                .unwrap();
            control
                .action_with_ticket(PlaybackAction::SetMetronome(enabled))
                .unwrap();
            callback.begin_block();
            let fence = control.capture_fresh_runtime_fence().unwrap();
            control
                .publish_with_policy(
                    candidate(&source),
                    PublicationPolicy::InstallQuantizedSeekWhenReady {
                        fence,
                        quantization: LaunchQuantization::Quarter,
                    },
                )
                .unwrap();
            let mut out = [[0.0; 2]; 128];
            render_checked(&mut callback, &mut out);
            assert_eq!(control.status.position.load(Relaxed), 16_125);
            out
        };
        let dry = render(false);
        let clicked = render(true);
        assert_eq!(dry[..3], clicked[..3]);
        assert!((clicked[3][0] - dry[3][0] - 0.16).abs() <= f32::EPSILON);
    }

    #[test]
    fn ready_section_seek_splits_the_actual_callback_at_the_next_boundary() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source();
                for (at, prefix) in [(3_997, 3_usize), (4_000, 0), (4_003, 3_997)] {
                    for block in [1, 17, 127, 257] {
                        let (mut control, mut callback) = active(&source, at, true);
                        let fence = control.capture_fresh_runtime_fence().unwrap();
                        let revision = control
                            .publish_with_policy(
                                candidate(&source),
                                PublicationPolicy::InstallQuantizedSeekWhenReady {
                                    fence,
                                    quantization: LaunchQuantization::Quarter,
                                },
                            )
                            .unwrap();
                        let mut output = vec![[0.0; 2]; prefix + 33];
                        for chunk in output.chunks_mut(block) {
                            render_checked(&mut callback, chunk);
                        }
                        let old_level = if at < 4_000 { 0.125 } else { 0.25 };
                        let outgoing_level = if prefix == 0 { 0.0 } else { old_level };
                        assert_eq!(
                            &output[..prefix],
                            vec![[old_level; 2]; prefix],
                            "old prefix at={at} block={block}"
                        );
                        assert_eq!(
                            &output[prefix..],
                            &expected_crossfade(outgoing_level, 0.625, fade_len(8_000), 33)[..],
                            "new suffix at={at} block={block}"
                        );
                        assert_eq!(control.status.applied_revision.load(Acquire), revision);
                        assert_eq!(control.status.position.load(Relaxed), 16_033);
                        assert_eq!(
                            control.status.performance_frame.load(Relaxed),
                            at + prefix as u64 + 33,
                            "warm quantized jump keeps performance clock monotonic"
                        );
                        assert_eq!(control.reclaim(), 1, "old graph retires on control");
                    }
                }
                let (mut control, mut callback) = active(&source, 3_997, false);
                let fence = control.capture_fresh_runtime_fence().unwrap();
                control
                    .publish_with_policy(
                        candidate(&source),
                        PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence,
                            quantization: LaunchQuantization::EightBars,
                        },
                    )
                    .unwrap();
                let mut output = [[0.0; 2]; 33];
                render_checked(&mut callback, &mut output);
                assert_eq!(
                    output, [[0.625; 2]; 33],
                    "stopped clock starts immediately when ready"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn rounded_section_midi_overlay_install_and_cancel_have_no_callback_allocations() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                use hex_project::{BeatTime, Tempo};
                let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
                editor
                    .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
                        beat: BeatTime::ZERO,
                        tempo: Tempo::new(123_000_000).unwrap(),
                    }))
                    .unwrap();
                let Created::Track(track) = editor
                    .execute(Command::from(
                        hex_project::TrackCommand::InsertTrackWithDevice {
                            name: "keys".into(),
                            before_track: None,
                            slot: hex_project::TrackDeviceSlot::Instrument,
                            state: hex_project::test_instrument_state().unwrap(),
                        },
                    ))
                    .unwrap()
                else {
                    panic!("track")
                };
                let Created::Scene(scene) = editor
                    .execute(Command::from(hex_project::ClipCommand::AddScene {
                        name: "scene".into(),
                    }))
                    .unwrap()
                else {
                    panic!("scene")
                };
                let Created::SessionClip(session_clip) = editor
                    .execute(Command::from(
                        hex_project::ClipCommand::CreateSessionMidiClip {
                            track,
                            scene,
                            name: "source".into(),
                            source_length: BeatTime::from_quarters(4).unwrap(),
                        },
                    ))
                    .unwrap()
                else {
                    panic!("clip")
                };
                let Created::Clip(arrangement_clip) = editor
                    .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                        track,
                        start: BeatTime::ZERO,
                        length: BeatTime::from_quarters(4).unwrap(),
                    }))
                    .unwrap()
                else {
                    panic!("clip")
                };
                for clip in [session_clip, arrangement_clip] {
                    editor
                        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                            clip,
                            start: BeatTime::ZERO,
                            duration: BeatTime::ONE,
                            pitch: 60,
                            channel: 0,
                            velocity: 100,
                        }))
                        .unwrap();
                }
                let source = Arc::new(
                    PreparedRevision::prepare(
                        editor.project(),
                        &BTreeMap::new(),
                        Arc::new(SineTable::new()),
                        None,
                    )
                    .unwrap(),
                );
                let region = LoopRegion::new(0, 23_415, true).unwrap();
                let make_candidate = || {
                    Playback::from_interactive_arrangement_preroll(
                        SessionPlayback::prepare_section_arrangement_preroll(
                            Arc::clone(&source),
                            None,
                            region,
                            0,
                            &AtomicBool::new(false),
                        )
                        .unwrap(),
                    )
                    .unwrap()
                };
                // At123bpm this frame loop requires123000001 micro-bpm admission,
                // so the candidate owns newly allocated source/span/index metadata.
                let mut expected = [[0.0; 2]; 17];
                let mut old =
                    Playback::try_from_prepared_with_session(Arc::clone(&source)).unwrap();
                old.apply(PlaybackCommand::PlayFrom(23_413));
                old.render(&mut expected[..2]).unwrap();
                make_candidate().render(&mut expected[2..]).unwrap();
                assert!(expected[2..].iter().flatten().any(|sample| *sample != 0.0));
                let (mut control, mut callback) = active(&source, 23_413, true);
                let fence = control.capture_fresh_runtime_fence().unwrap();
                let revision = control
                    .publish_with_policy(
                        make_candidate(),
                        PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence,
                            quantization: LaunchQuantization::Quarter,
                        },
                    )
                    .unwrap();
                let mut output = [[0.0; 2]; 17];
                render_checked(&mut callback, &mut output);
                assert_eq!(&output[..2], &expected[..2]);
                // Seam smoothly crossfades from outgoing analytic sample into
                // destination note without a step discontinuity.
                let fade = fade_len(48_000) as f32;
                let outgoing = expected[1][0];
                for (i, (&actual, &target)) in
                    output[2..].iter().zip(expected[2..].iter()).enumerate()
                {
                    let t = i as f32 / fade;
                    let blended = outgoing * (1.0 - t) + target[0] * t;
                    assert!(
                        (actual[0] - blended).abs() < 1e-6,
                        "frame {i}: actual={actual:?} blended={blended}"
                    );
                }
                assert_eq!(control.status.applied_revision.load(Acquire), revision);
                assert_eq!(control.status.performance_frame.load(Relaxed), 23_413 + 17);
                assert_eq!(control.reclaim(), 1);
                control.request_shutdown();
                render_checked(&mut callback, &mut output);
                assert_eq!(
                    control.reclaim(),
                    1,
                    "installed overlay is destroyed on control after callback return"
                );

                let (mut control, mut callback) = active(&source, 1, true);
                let fence = control.capture_fresh_runtime_fence().unwrap();
                let revision = control
                    .publish_with_policy(
                        make_candidate(),
                        PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence,
                            quantization: LaunchQuantization::Quarter,
                        },
                    )
                    .unwrap();
                render_checked(&mut callback, &mut output);
                assert_eq!(
                    control.cancel_fresh_runtime_publication(revision),
                    FreshRuntimeCancellationResult::Cancelled
                );
                render_checked(&mut callback, &mut output);
                assert_eq!(control.status.applied_revision.load(Acquire), 1);
                assert_eq!(
                    control.reclaim(),
                    1,
                    "cancelled overlay is destroyed on control"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn queued_section_seek_cancellation_and_priority_stop_keep_old_graph_custody() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source();
                for stop in [false, true] {
                    let (mut control, mut callback) = active(&source, 1, true);
                    let fence = control.capture_fresh_runtime_fence().unwrap();
                    let revision = control
                        .publish_with_policy(
                            candidate(&source),
                            PublicationPolicy::InstallQuantizedSeekWhenReady {
                                fence,
                                quantization: LaunchQuantization::Quarter,
                            },
                        )
                        .unwrap();
                    let mut prefix = [[0.0; 2]; 32];
                    render_checked(&mut callback, &mut prefix);
                    assert_eq!(control.status.applied_revision.load(Acquire), 1);
                    assert_eq!(prefix, [[0.125; 2]; 32]);
                    if stop {
                        control.stop();
                    } else {
                        assert_eq!(
                            control.cancel_fresh_runtime_publication(revision),
                            FreshRuntimeCancellationResult::Cancelled
                        );
                    }
                    let mut after = [[0.0; 2]; 32];
                    render_checked(&mut callback, &mut after);
                    assert_eq!(control.status.applied_revision.load(Acquire), 1);
                    assert_eq!(control.status.rejected_revision().unwrap().0, revision);
                    assert_eq!(after, [[if stop { 0.0 } else { 0.125 }; 2]; 32]);
                    assert_eq!(
                        control.reclaim(),
                        1,
                        "cancelled candidate returns on control"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn quantized_section_launch_crossfades_without_step_click_across_block_sizes() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source();
                let fade = ((8_000_u64 * 128 + 24_000) / 48_000) as usize;
                let total = 3 + fade + 16;
                let mut reference: Option<Vec<Frame>> = None;
                for block in [1, 17, 127, 257] {
                    let (mut control, mut callback) = active(&source, 3_997, true);
                    let fence = control.capture_fresh_runtime_fence().unwrap();
                    let revision = control
                        .publish_with_policy(
                            candidate(&source),
                            PublicationPolicy::InstallQuantizedSeekWhenReady {
                                fence,
                                quantization: LaunchQuantization::Quarter,
                            },
                        )
                        .unwrap();
                    let mut output = vec![[0.0; 2]; total];
                    for chunk in output.chunks_mut(block) {
                        render_checked(&mut callback, chunk);
                    }
                    assert_eq!(control.status.applied_revision.load(Acquire), revision);
                    assert_eq!(&output[..3], &[[0.125; 2]; 3]);
                    // Zero click: maximum adjacent sample step across the cut must be bounded by 0.5 / fade.
                    let max_allowed_step = (0.625_f32 - 0.125_f32) / fade as f32 + 1e-4;
                    for window in output[2..3 + fade + 1].windows(2) {
                        let step = (window[1][0] - window[0][0]).abs();
                        assert!(
                            step <= max_allowed_step,
                            "block={block}: click step {step} > {max_allowed_step} ({:?} -> {:?})",
                            window[0],
                            window[1]
                        );
                        // No dip to silence during crossfade.
                        assert!(
                            window[1][0] >= 0.125 - 1e-5 && window[1][0] <= 0.625 + 1e-5,
                            "block={block}: out-of-range crossfade sample {:?}",
                            window[1]
                        );
                    }
                    // After the crossfade finishes, Section B plays at full steady level.
                    assert_eq!(&output[3 + fade..], &vec![[0.625; 2]; 16][..]);
                    if let Some(expected) = &reference {
                        assert_eq!(&output, expected, "block={block} must match block=1");
                    } else {
                        reference = Some(output);
                    }
                    assert_eq!(control.reclaim(), 1);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn quantized_section_launch_with_main_latency_has_no_silence_cut_or_timing_gap() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source = source_with_latency(true);
                let latency = source.arrangement().main_latency_frames() as usize;
                assert!(latency > 14);
                let fade = ((8_000_u64 * 128 + 24_000) / 48_000) as usize;
                for block in [1, 17, 257] {
                    // Warm up the Main Limiter pipeline completely before the quantized cut.
                    let warmup = latency + 32;
                    let start = 4_000 - warmup as u64 - 3;
                    let (mut control, mut callback) = active(&source, start, true);
                    let mut warm = vec![[0.0; 2]; warmup];
                    for chunk in warm.chunks_mut(block) {
                        render_checked(&mut callback, chunk);
                    }
                    let steady_old = warm.last().unwrap()[0];
                    assert!(
                        steady_old > 0.1,
                        "warm limiter must emit steady Section A audio, got {steady_old}"
                    );
                    let fence = control.capture_fresh_runtime_fence().unwrap();
                    control
                        .publish_with_policy(
                            candidate_in_region(
                                &source,
                                LoopRegion::new(16_000, 24_000, true).unwrap(),
                            ),
                            PublicationPolicy::InstallQuantizedSeekWhenReady {
                                fence,
                                quantization: LaunchQuantization::Quarter,
                            },
                        )
                        .unwrap();
                    // Render across the cut (3 prefix frames) + full latency + crossfade + 16 frames.
                    let mut output = vec![[0.0; 2]; 3 + latency + fade + 16];
                    for chunk in output.chunks_mut(block) {
                        render_checked(&mut callback, chunk);
                    }
                    // No silence dropout anywhere across the cut or latency pipeline!
                    for (i, frame) in output.iter().enumerate() {
                        assert!(
                            frame[0] > 0.1,
                            "block={block}: audio cut/silence at frame {i}: {:?} (latency={latency})",
                            frame
                        );
                    }
                    // No step click anywhere in the rendered output!
                    let max_allowed_step = (0.625_f32 - 0.125_f32) / fade as f32 + 0.02;
                    for (i, window) in output.windows(2).enumerate() {
                        let step = (window[1][0] - window[0][0]).abs();
                        assert!(
                            step <= max_allowed_step,
                            "block={block}: click at frame {i}: {:?} -> {:?} (step={step})",
                            window[0],
                            window[1]
                        );
                    }
                    // Section A finishes cleanly through the warm pipeline up to 3 + latency,
                    // then Section B arrives seamlessly and reaches steady level after the crossfade.
                    assert!(
                        output[3 + latency + fade + 8][0] > 0.5,
                        "block={block}: Section B must arrive after latency+fade, got {:?}",
                        output[3 + latency + fade + 8]
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
