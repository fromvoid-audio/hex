//! Shared post-effect track fader/send/group routing, Return bus processing
//! and finishing, and Main bus summation for compensated block rendering.
use super::*;

#[inline]
pub(super) fn apply_return_bus_mix(
    buf: &mut [Frame],
    bus: &crate::ReturnBus,
    return_fade_scratch: &mut Option<device_removal::ReturnFade>,
) {
    if let Some(matrix) = bus.matrix {
        for frame in buf.iter_mut() {
            *frame = matrix.apply(*frame);
        }
    }
    if let Some(fade) = return_fade_scratch
        .as_mut()
        .filter(|fade| fade.id == bus.id)
    {
        for frame in buf.iter_mut() {
            let gain = fade.fader.next();
            frame[0] *= gain[0];
            frame[1] *= gain[1];
        }
    }
    if bus.muted {
        buf.fill([0.0; 2]);
    } else {
        for frame in buf.iter_mut() {
            frame[0] *= bus.gain;
            frame[1] *= bus.gain;
        }
    }
}

impl SessionPlayback {
    /// Apply track fader and route sends directly from an in-place post-effect
    /// audio slice (without copying through `self.resident_source_scratch`) for
    /// pipelined Main-routed tracks with no sidechain keys or Group outputs.
    pub(super) fn finish_pipelined_main_track_audio(
        &mut self,
        index: usize,
        audio: &mut [Frame],
        ctx: &RouteBlockContext<'_>,
        send_scratch: &mut [Frame],
        mut return_accum: Option<&mut [Frame]>,
        return_written_mask: &mut u64,
    ) -> Result<(), SessionPlaybackError> {
        let count = ctx.count;
        let route = self.scratch.routes[index];
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let track = &self.revision.arrangement().tracks()[index];
        let fader = &mut self.scratch.track_faders[index];
        let ranges = &compensation.graph.tracks[index].group_output_mutes;
        let recording_track = self.revision.gain_recording_track() == Some(route.id);
        let mixer_recording_track = self.scratch.mixer_recording.affects_track(route.id);
        let override_gain = self
            .capture_gain
            .gain_recording_override
            .filter(|_| recording_track);
        let sample_rate = self.revision.arrangement().sample_rate();
        let return_buses = self.revision.arrangement().return_buses();
        if !recording_track
            && !mixer_recording_track
            && !track.has_gain_automation()
            && ranges.is_empty()
        {
            let base_mix = track.mix();
            if !fader.active() {
                base_mix
                    .with_channel_gain(fader.current())
                    .apply_block(audio);
            } else {
                for frame in audio.iter_mut() {
                    *frame = base_mix.with_channel_gain(fader.next()).apply_frame(*frame);
                }
            }
        } else {
            let fader_arrival = compensation.graph.plan.nodes()
                [compensation.graph.tracks[index].fader]
                .output_arrival_frames;
            let fader_origin = OriginWindow::from_incoming(
                &compensation.delays,
                ctx.stamps,
                fader_arrival,
                ctx.stamp_summary,
            );
            let automated = track.has_gain_automation() || override_gain.is_some();
            for (i, frame) in audio.iter_mut().enumerate() {
                let (arrangement_frame, transport_is_running) = fader_origin
                    .arrangement_frame_and_running(i)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let live_gain = if recording_track {
                    self.scratch.live_gain.next(
                        track,
                        arrangement_frame,
                        override_gain,
                        sample_rate,
                    )
                } else {
                    None
                };
                let live_mixer = if mixer_recording_track {
                    self.scratch.mixer_recording.next_mix_for_track(
                        track,
                        arrangement_frame,
                        sample_rate,
                    )
                } else {
                    Default::default()
                };
                let mut mix = if let Some(gain) = live_gain {
                    track.recording_mix(gain)
                } else if live_mixer.has_mix_override() {
                    track.mix_with_live_override(
                        arrangement_frame,
                        live_mixer.gain,
                        live_mixer.balance,
                    )
                } else {
                    track.mix_at(arrangement_frame)
                };
                if transport_is_running && !ranges.is_empty() {
                    let next = ranges.partition_point(|range| range.end() <= arrangement_frame);
                    if ranges
                        .get(next)
                        .is_some_and(|range| range.contains(arrangement_frame))
                    {
                        mix.muted = true;
                    }
                }
                let mix = if live_gain.is_some() || live_mixer.has_mix_override() {
                    fader.follow(mix.channel_gain());
                    if fader.mute_active() {
                        let scale = fader.next_mute_scale();
                        let gain = mix.channel_gain();
                        mix.with_channel_gain([gain[0] * scale, gain[1] * scale])
                    } else {
                        mix
                    }
                } else if automated {
                    mix.with_channel_gain(fader.next_automated(mix.channel_gain()))
                } else {
                    mix.with_channel_gain(fader.next())
                };
                *frame = mix.apply_frame(*frame);
            }
        }

        let sends = &compensation.graph.tracks[index].sends;
        let fader_arrival_send = compensation.graph.plan.nodes()
            [compensation.graph.tracks[index].fader]
            .output_arrival_frames;
        let send_automated = track.has_send_automation();
        for send_index in 0..sends.len() {
            let send = &compensation.graph.tracks[index].sends[send_index];
            let (target, static_gain, edge) = (send.target, send.gain, send.edge);
            let live_send_active = self.scratch.mixer_recording.affects_send(
                route.id,
                send_index,
                return_buses,
                track,
            );
            let target_unwritten = target < 64 && (*return_written_mask & (1_u64 << target)) == 0;
            let target_buf: &mut [Frame] = match return_accum.as_deref_mut() {
                Some(flat) => {
                    let start = target * count;
                    &mut flat[start..start + count]
                }
                None => &mut self.scratch.returns[target][..count],
            };
            if !send_automated && !live_send_active {
                if target_unwritten {
                    compensation
                        .edge_scaled_write_block(edge, audio, static_gain, target_buf)
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    *return_written_mask |= 1_u64 << target;
                } else {
                    compensation
                        .edge_scaled_add_block(edge, audio, static_gain, target_buf)
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                }
                continue;
            }
            if target_unwritten {
                target_buf.fill([0.0; 2]);
                *return_written_mask |= 1_u64 << target;
            }
            let buf = &mut send_scratch[..count];
            let send_origin = OriginWindow::from_incoming(
                &compensation.delays,
                ctx.stamps,
                fader_arrival_send,
                ctx.stamp_summary,
            );
            for (i, (dst, &src)) in buf.iter_mut().zip(audio.iter()).enumerate() {
                let gain = send_origin.arrangement_frame_and_running(i).map_or(
                    static_gain,
                    |(arr_frame, _)| {
                        if live_send_active {
                            self.scratch
                                .mixer_recording
                                .next_send_for_track(
                                    track,
                                    return_buses,
                                    send_index,
                                    arr_frame,
                                    sample_rate,
                                )
                                .unwrap_or_else(|| track.send_gain_at(send_index, arr_frame))
                        } else {
                            track.send_gain_at(send_index, arr_frame)
                        }
                    },
                );
                *dst = [src[0] * gain, src[1] * gain];
            }
            compensation
                .edge_block(edge, buf)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            add_main_track(target_buf, buf);
        }
        Ok(())
    }

    /// Apply track fader, store resident source scratch, route custom track
    /// outputs (`Group`, `Track`, `Return`, `SendsOnly`), and route track
    /// `audio_feeds` and Return `sends`.
    pub(super) fn finish_compensated_track_block(
        &mut self,
        index: usize,
        ctx: &RouteBlockContext<'_>,
        scratch: &mut RouteBlockScratch,
        in_place_resident: bool,
        capture: &mut Option<&mut dyn CaptureSink>,
        return_written_mask: &mut u64,
    ) -> Result<(), SessionPlaybackError> {
        let count = ctx.count;
        let route = self.scratch.routes[index];
        let audio = if in_place_resident {
            &mut self.scratch.resident_sources[index][..count]
        } else {
            &mut scratch.audio[..count]
        };
        let generator = &mut scratch.generator[..count];
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let track = &self.revision.arrangement().tracks()[index];
        let fader = &mut self.scratch.track_faders[index];
        let ranges = &compensation.graph.tracks[index].group_output_mutes;
        let recording_track = self.revision.gain_recording_track() == Some(route.id);
        let mixer_recording_track = self.scratch.mixer_recording.affects_track(route.id);
        let override_gain = self
            .capture_gain
            .gain_recording_override
            .filter(|_| recording_track);
        let sample_rate = self.revision.arrangement().sample_rate();
        let return_buses = self.revision.arrangement().return_buses();
        if !recording_track
            && !mixer_recording_track
            && !track.has_gain_automation()
            && ranges.is_empty()
        {
            let base_mix = track.mix();
            if !fader.active() {
                base_mix
                    .with_channel_gain(fader.current())
                    .apply_block(audio);
            } else {
                for frame in audio.iter_mut() {
                    *frame = base_mix.with_channel_gain(fader.next()).apply_frame(*frame);
                }
            }
        } else {
            let fader_arrival = compensation.graph.plan.nodes()
                [compensation.graph.tracks[index].fader]
                .output_arrival_frames;
            let fader_origin = OriginWindow::from_incoming(
                &compensation.delays,
                ctx.stamps,
                fader_arrival,
                ctx.stamp_summary,
            );
            let automated = track.has_gain_automation() || override_gain.is_some();
            for (i, frame) in audio.iter_mut().enumerate() {
                let (arrangement_frame, transport_is_running) = fader_origin
                    .arrangement_frame_and_running(i)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let live_gain = if recording_track {
                    self.scratch.live_gain.next(
                        track,
                        arrangement_frame,
                        override_gain,
                        sample_rate,
                    )
                } else {
                    None
                };
                let live_mixer = if mixer_recording_track {
                    self.scratch.mixer_recording.next_mix_for_track(
                        track,
                        arrangement_frame,
                        sample_rate,
                    )
                } else {
                    Default::default()
                };
                let mut mix = if let Some(gain) = live_gain {
                    track.recording_mix(gain)
                } else if live_mixer.has_mix_override() {
                    track.mix_with_live_override(
                        arrangement_frame,
                        live_mixer.gain,
                        live_mixer.balance,
                    )
                } else {
                    track.mix_at(arrangement_frame)
                };
                if transport_is_running && !ranges.is_empty() {
                    let next = ranges.partition_point(|range| range.end() <= arrangement_frame);
                    if ranges
                        .get(next)
                        .is_some_and(|range| range.contains(arrangement_frame))
                    {
                        mix.muted = true;
                    }
                }
                let mix = if live_gain.is_some() || live_mixer.has_mix_override() {
                    fader.follow(mix.channel_gain());
                    if fader.mute_active() {
                        let scale = fader.next_mute_scale();
                        let gain = mix.channel_gain();
                        mix.with_channel_gain([gain[0] * scale, gain[1] * scale])
                    } else {
                        mix
                    }
                } else if automated {
                    mix.with_channel_gain(fader.next_automated(mix.channel_gain()))
                } else {
                    mix.with_channel_gain(fader.next())
                };
                *frame = mix.apply_frame(*frame);
            }
        }
        if !in_place_resident {
            self.scratch.resident_sources[index][..count].copy_from_slice(&scratch.audio[..count]);
        }

        match compensation.graph.tracks[index].output {
            crate::signal_graph::TrackOutput::Main { .. } => {}
            crate::signal_graph::TrackOutput::Group { target, edge }
            | crate::signal_graph::TrackOutput::Track { target, edge }
            | crate::signal_graph::TrackOutput::Return { target, edge } => {
                let to_return = matches!(
                    compensation.graph.tracks[index].output,
                    crate::signal_graph::TrackOutput::Return { .. }
                );
                if !to_return && target == index {
                    return Err(SessionPlaybackError::DeviceRuntime);
                }
                let routed = &mut scratch.send[..count];
                routed.copy_from_slice(&self.scratch.resident_sources[index][..count]);
                if let Some(tails) = ctx.detached {
                    add_main_track(routed, &tails[index * count..(index + 1) * count]);
                }
                compensation
                    .edge_block(edge, routed)
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                if let Some(capture) = capture.as_mut() {
                    capture.add(OutputCaptureId::Track(route.id), ctx.frame_offset, routed)?;
                }
                if to_return {
                    if target < 64 && (*return_written_mask & (1_u64 << target)) == 0 {
                        self.scratch.returns[target][..count].copy_from_slice(routed);
                        *return_written_mask |= 1_u64 << target;
                    } else {
                        add_main_track(&mut self.scratch.returns[target][..count], routed);
                    }
                } else {
                    add_main_track(&mut self.scratch.resident_sources[target][..count], routed);
                }
            }
            crate::signal_graph::TrackOutput::SendsOnly => {
                if let Some(capture) = capture.as_mut() {
                    if let Some(tails) = ctx.detached {
                        let routed = &mut scratch.send[..count];
                        routed.copy_from_slice(&self.scratch.resident_sources[index][..count]);
                        add_main_track(routed, &tails[index * count..(index + 1) * count]);
                        capture.add(OutputCaptureId::Track(route.id), ctx.frame_offset, routed)?;
                    } else {
                        capture.add(
                            OutputCaptureId::Track(route.id),
                            ctx.frame_offset,
                            &self.scratch.resident_sources[index][..count],
                        )?;
                    }
                }
            }
        }

        let audio_feed_count = compensation.graph.tracks[index].audio_feeds.len();
        let send_count = compensation.graph.tracks[index].sends.len();
        let extra_return_target =
            self.scratch
                .mixer_recording
                .extra_return_send_index(route.id, return_buses, track);
        let use_generator_for_sends = if let Some(tails) = ctx.detached_sends
            && (audio_feed_count != 0 || send_count != 0 || extra_return_target.is_some())
        {
            generator.copy_from_slice(&self.scratch.resident_sources[index][..count]);
            add_main_track(generator, &tails[index * count..(index + 1) * count]);
            true
        } else {
            false
        };
        for feed_index in 0..audio_feed_count {
            let feed = &compensation.graph.tracks[index].audio_feeds[feed_index];
            let (target, gain, edge) = (feed.target, feed.gain, feed.edge);
            if target == index {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            if use_generator_for_sends {
                compensation
                    .edge_scaled_add_block(
                        edge,
                        generator,
                        gain,
                        &mut self.scratch.resident_sources[target][..count],
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            } else {
                let (src_buf, dst_buf): (&[Frame], &mut [Frame]) = if target < index {
                    let (lo, hi) = self.scratch.resident_sources.split_at_mut(index);
                    (&hi[0][..count], &mut lo[target][..count])
                } else {
                    let (lo, hi) = self.scratch.resident_sources.split_at_mut(target);
                    (&lo[index][..count], &mut hi[0][..count])
                };
                compensation
                    .edge_scaled_add_block(edge, src_buf, gain, dst_buf)
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            }
        }
        let send_audio: &[Frame] = if use_generator_for_sends {
            &*generator
        } else {
            &self.scratch.resident_sources[index][..count]
        };
        let fader_arrival_send = compensation.graph.plan.nodes()
            [compensation.graph.tracks[index].fader]
            .output_arrival_frames;
        let send_automated = track.has_send_automation();
        for send_index in 0..send_count {
            let send = &compensation.graph.tracks[index].sends[send_index];
            let (target, static_gain, edge) = (send.target, send.gain, send.edge);
            let live_send_active = self.scratch.mixer_recording.affects_send(
                route.id,
                send_index,
                return_buses,
                track,
            );
            let target_unwritten = target < 64 && (*return_written_mask & (1_u64 << target)) == 0;
            if !send_automated && !live_send_active {
                if target_unwritten {
                    compensation
                        .edge_scaled_write_block(
                            edge,
                            send_audio,
                            static_gain,
                            &mut self.scratch.returns[target][..count],
                        )
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    *return_written_mask |= 1_u64 << target;
                } else {
                    compensation
                        .edge_scaled_add_block(
                            edge,
                            send_audio,
                            static_gain,
                            &mut self.scratch.returns[target][..count],
                        )
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                }
                continue;
            }
            if target_unwritten {
                self.scratch.returns[target][..count].fill([0.0; 2]);
                *return_written_mask |= 1_u64 << target;
            }
            let buf = &mut scratch.send[..count];
            let send_origin = OriginWindow::from_incoming(
                &compensation.delays,
                ctx.stamps,
                fader_arrival_send,
                ctx.stamp_summary,
            );
            for (i, (dst, &src)) in buf.iter_mut().zip(send_audio).enumerate() {
                let gain = send_origin.arrangement_frame_and_running(i).map_or(
                    static_gain,
                    |(arr_frame, _)| {
                        if live_send_active {
                            self.scratch
                                .mixer_recording
                                .next_send_for_track(
                                    track,
                                    return_buses,
                                    send_index,
                                    arr_frame,
                                    sample_rate,
                                )
                                .unwrap_or_else(|| track.send_gain_at(send_index, arr_frame))
                        } else {
                            track.send_gain_at(send_index, arr_frame)
                        }
                    },
                );
                *dst = [src[0] * gain, src[1] * gain];
            }
            compensation
                .edge_block(edge, buf)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            add_main_track(&mut self.scratch.returns[target][..count], buf);
        }
        if let Some(target) = extra_return_target {
            if target < 64 && (*return_written_mask & (1_u64 << target)) == 0 {
                self.scratch.returns[target][..count].fill([0.0; 2]);
                *return_written_mask |= 1_u64 << target;
            }
            for (dst, &src) in self.scratch.returns[target][..count]
                .iter_mut()
                .zip(send_audio)
            {
                let gain = self.scratch.mixer_recording.next_extra_send(sample_rate);
                dst[0] += src[0] * gain;
                dst[1] += src[1] * gain;
            }
        }
        Ok(())
    }

    /// Finish a Return bus whose post-effect audio lives in `scratch.send[..count]`
    /// (used after parallel wave reclamation and for inline Returns with feeds).
    pub(super) fn finish_compensated_return_from_send_buf(
        &mut self,
        index: usize,
        ctx: &RouteBlockContext<'_>,
        scratch: &mut RouteBlockScratch,
        capture: &mut Option<&mut dyn CaptureSink>,
        return_written_mask: &mut u64,
    ) -> Result<(), SessionPlaybackError> {
        let count = ctx.count;
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let bus = &self.revision.arrangement().return_buses()[index];
        let buf = &mut scratch.send[..count];
        apply_return_bus_mix(buf, bus, &mut self.scratch.return_fade);
        for feed_index in 0..compensation.graph.returns[index].audio_feeds.len() {
            let feed = &compensation.graph.returns[index].audio_feeds[feed_index];
            let (target, gain, edge) = (feed.target, feed.gain, feed.edge);
            compensation
                .edge_scaled_add_block(
                    edge,
                    buf,
                    gain,
                    &mut self.scratch.resident_sources[target][..count],
                )
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        }
        for feed_index in 0..compensation.graph.returns[index].feeds.len() {
            let feed = &compensation.graph.returns[index].feeds[feed_index];
            let (target, gain, edge) = (feed.target, feed.gain, feed.edge);
            let target_unwritten = target < 64 && (*return_written_mask & (1_u64 << target)) == 0;
            if target_unwritten {
                self.scratch.returns[target][..count].fill([0.0; 2]);
                *return_written_mask |= 1_u64 << target;
            }
            let fed = &mut scratch.audio[..count];
            for (dst, &src) in fed.iter_mut().zip(buf.iter()) {
                *dst = [src[0] * gain, src[1] * gain];
            }
            compensation
                .edge_block(edge, fed)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            add_main_track(&mut self.scratch.returns[target][..count], fed);
        }
        let main_edge = compensation.graph.returns[index].main;
        compensation
            .edge_block(main_edge, buf)
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        self.scratch.returns[index][..count].copy_from_slice(buf);
        if let Some(capture) = capture.as_mut() {
            capture.add(OutputCaptureId::Return(bus.id), ctx.frame_offset, buf)?;
        }
        Ok(())
    }

    /// Finish a feed-free Return bus whose post-effect audio already lives in
    /// `self.return_scratch[index][..count]`, avoiding a scratch round-trip copy.
    pub(super) fn finish_compensated_return_in_place(
        &mut self,
        index: usize,
        ctx: &RouteBlockContext<'_>,
        capture: &mut Option<&mut dyn CaptureSink>,
    ) -> Result<(), SessionPlaybackError> {
        let count = ctx.count;
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let bus = &self.revision.arrangement().return_buses()[index];
        let buf = &mut self.scratch.returns[index][..count];
        apply_return_bus_mix(buf, bus, &mut self.scratch.return_fade);
        let main_edge = compensation.graph.returns[index].main;
        compensation
            .edge_block(main_edge, buf)
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        if let Some(capture) = capture.as_mut() {
            capture.add(OutputCaptureId::Return(bus.id), ctx.frame_offset, buf)?;
        }
        Ok(())
    }

    pub(super) fn render_compensated_return_inline(
        &mut self,
        index: usize,
        ctx: &RouteBlockContext<'_>,
        io: &mut RouteBlockWaveIo<'_, '_, '_, '_, '_>,
        stage: ForeignRenderStage<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let scratch = &mut *io.scratch;
        let observer = &mut *io.observer;
        let capture = &mut *io.capture;
        let return_written_mask = &mut *io.return_written_mask;
        let ForeignRenderStage { foreign, external } = stage;
        let count = ctx.count;
        if index < 64 && (*return_written_mask & (1_u64 << index)) == 0 {
            self.scratch.returns[index][..count].fill([0.0; 2]);
            *return_written_mask |= 1_u64 << index;
        }
        let work_start = self.telemetry.render_work.return_bus(index);
        let inline_res: Result<(), SessionPlaybackError> = (|| {
            let has_feeds = self
                .compensation
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)
                .map(|c| {
                    let ret = &c.graph.returns[index];
                    !ret.feeds.is_empty() || !ret.audio_feeds.is_empty()
                })?;
            if has_feeds {
                scratch.send[..count].copy_from_slice(&self.scratch.returns[index][..count]);
                let compensation = self
                    .compensation
                    .as_mut()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let device_count = compensation.graph.returns[index].devices.len();
                let mut stage_window = crate::signal_graph::BlockStageWindow {
                    offset: ctx.frame_offset,
                    stamps: ctx.stamps,
                    stamp_summary: ctx.stamp_summary,
                    key_taps: &self.scratch.resident_sources,
                    key_buf: &mut scratch.key,
                };
                for stage in 0..device_count {
                    let node = compensation.graph.returns[index].devices[stage];
                    compensation
                        .process_effect_stage_block(
                            node,
                            stage,
                            &mut self.return_chains[index],
                            &mut scratch.send[..count],
                            &mut stage_window,
                            crate::native_parameter_input::StageIo {
                                input: native_parameter_input::active_processing_mut(
                                    &mut self.native_input.native_parameter_state,
                                    &mut self.native_input.live_native_input,
                                ),
                                external,
                                foreign,
                                key: None,
                                observer,
                            },
                        )
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                }
                self.finish_compensated_return_from_send_buf(
                    index,
                    ctx,
                    scratch,
                    capture,
                    return_written_mask,
                )
            } else {
                let compensation = self
                    .compensation
                    .as_mut()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let bus = &self.revision.arrangement().return_buses()[index];
                let buf = &mut self.scratch.returns[index][..count];
                let device_count = compensation.graph.returns[index].devices.len();
                let mut stage_window = crate::signal_graph::BlockStageWindow {
                    offset: ctx.frame_offset,
                    stamps: ctx.stamps,
                    stamp_summary: ctx.stamp_summary,
                    key_taps: &self.scratch.resident_sources,
                    key_buf: &mut scratch.key,
                };
                for stage in 0..device_count {
                    let node = compensation.graph.returns[index].devices[stage];
                    compensation
                        .process_effect_stage_block(
                            node,
                            stage,
                            &mut self.return_chains[index],
                            buf,
                            &mut stage_window,
                            crate::native_parameter_input::StageIo {
                                input: native_parameter_input::active_processing_mut(
                                    &mut self.native_input.native_parameter_state,
                                    &mut self.native_input.live_native_input,
                                ),
                                external,
                                foreign,
                                key: None,
                                observer,
                            },
                        )
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                }
                apply_return_bus_mix(buf, bus, &mut self.scratch.return_fade);
                let main_edge = compensation.graph.returns[index].main;
                compensation
                    .edge_block(main_edge, buf)
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                if let Some(capture) = capture.as_mut() {
                    capture.add(OutputCaptureId::Return(bus.id), ctx.frame_offset, buf)?;
                }
                Ok(())
            }
        })();
        self.telemetry.render_work.finish(work_start);
        inline_res
    }

    /// Advance each Main-routed track's alignment edge and sum tracks and
    /// Returns into `output` in canonical index order, keeping
    /// `resident_source_scratch` intact when Main has any sidechain key tap.
    pub(super) fn sum_compensated_tracks_and_returns_to_main(
        &mut self,
        output: &mut [Frame],
        ctx: &RouteBlockContext<'_>,
        scratch: &mut RouteBlockScratch,
        capture: &mut Option<&mut dyn CaptureSink>,
    ) -> Result<(), SessionPlaybackError> {
        let count = ctx.count;
        let main_has_key = self.compensation.as_ref().is_some_and(|compensation| {
            compensation
                .graph
                .main_devices
                .iter()
                .any(|&node| compensation.graph.stage_has_key(node))
        });
        let track_count = self.scratch.routes.len();
        for index in 0..track_count {
            let edge = {
                let compensation = self
                    .compensation
                    .as_ref()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let crate::signal_graph::TrackOutput::Main { edge } =
                    compensation.graph.tracks[index].output
                else {
                    continue;
                };
                edge
            };
            let work_start = self.telemetry.render_work.track(index);
            let compensation = self
                .compensation
                .as_mut()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            if capture.is_none() && ctx.detached.is_none() {
                compensation
                    .edge_add_block(edge, &self.scratch.resident_sources[index][..count], output)
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            } else {
                let routed: &mut [Frame] = if main_has_key {
                    let routed = &mut scratch.audio[..count];
                    routed.copy_from_slice(&self.scratch.resident_sources[index][..count]);
                    routed
                } else {
                    &mut self.scratch.resident_sources[index][..count]
                };
                if let Some(tails) = ctx.detached {
                    add_main_track(routed, &tails[index * count..(index + 1) * count]);
                }
                compensation
                    .edge_block(edge, routed)
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                if let Some(capture) = capture.as_mut() {
                    capture.add(
                        OutputCaptureId::Track(self.scratch.routes[index].id),
                        ctx.frame_offset,
                        routed,
                    )?;
                }
                add_main_track(output, routed);
            }
            self.telemetry.render_work.finish(work_start);
        }
        for scratch in &self.scratch.returns {
            add_main_track(output, &scratch[..count]);
        }
        Ok(())
    }
}
