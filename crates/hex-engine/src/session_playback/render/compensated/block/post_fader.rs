//! Shared post-effect track fader/send/group routing, Return bus processing
//! and finishing, and Main bus summation for compensated block rendering.
use super::*;

#[inline]
pub(super) fn apply_return_bus_mix(
    buf: &mut [Frame],
    bus: &crate::ReturnBus,
    return_fade_scratch: &mut Option<device_removal::ReturnFade>,
    daw: Option<&crate::daw_modulation::DawModulationRuntime>,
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
    } else if let Some(daw) = daw.filter(|d| d.affects_return(bus.id)) {
        let gains = daw.mixer_values(hex_project::MixerModulationTarget::ReturnGain(bus.id));
        let pans = daw.mixer_values(hex_project::MixerModulationTarget::ReturnPan(bus.id));
        for (i, frame) in buf.iter_mut().enumerate() {
            let gain = gains
                .and_then(|values| values.get(i))
                .copied()
                .unwrap_or(bus.gain);
            let pan = pans
                .and_then(|values| values.get(i))
                .copied()
                .unwrap_or(0.0);
            *frame = crate::daw_modulation::apply_gain_and_pan(*frame, gain, pan);
        }
    } else {
        for frame in buf.iter_mut() {
            frame[0] *= bus.gain;
            frame[1] *= bus.gain;
        }
    }
}

struct TrackFaderEnv<'a> {
    index: usize,
    track: &'a crate::Track,
    sample_rate: u32,
    recording_track: bool,
    mixer_recording_track: bool,
    override_gain: Option<f32>,
    ctx: &'a RouteBlockContext<'a>,
    compensation: &'a mut crate::signal_graph::SignalRuntime,
    fader: &'a mut track_fader::TrackFader,
    live_gain: &'a mut gain_recording::LiveGain,
    mixer_recording: &'a mut gain_recording::LiveMixerState,
}

fn needs_pre_fader(
    track: &crate::Track,
    return_buses: &[crate::ReturnBus],
    mixer: &gain_recording::LiveMixerState,
    id: hex_project::TrackId,
) -> bool {
    track
        .sends()
        .iter()
        .any(|send| return_buses[send.return_index].pre_fader)
        || mixer.has_pre_fader_extra_return_send(id, return_buses, track)
}

fn apply_compensated_track_fader(
    audio: &mut [Frame],
    pre: Option<&mut [Frame]>,
    env: TrackFaderEnv<'_>,
) -> Result<TrackAudibleMode, SessionPlaybackError> {
    let TrackFaderEnv {
        index,
        track,
        sample_rate,
        recording_track,
        mixer_recording_track,
        override_gain,
        ctx,
        compensation,
        fader,
        live_gain,
        mixer_recording,
    } = env;
    compensation
        .delay_fader_input(index, audio)
        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
    let solo_key_only = track.solo_muted_key_source();
    let fader_arrival = compensation.graph.plan.nodes()[compensation.graph.tracks[index].fader]
        .output_arrival_frames;
    let missing = (fader_arrival as usize)
        .saturating_sub(compensation.delays.valid_stamp_len())
        .min(audio.len());
    if missing > 0 {
        audio[..missing].fill([0.0; 2]);
        if missing == audio.len() {
            return Ok(if solo_key_only {
                TrackAudibleMode::Silent
            } else {
                TrackAudibleMode::SameAsKey
            });
        }
    }
    let audio = &mut audio[missing..];
    // Missing origin stamps and solo-only sidechain keys never feed a return.
    let mut pre = pre.filter(|_| !solo_key_only).map(|p| &mut p[missing..]);
    let audible_mode = if solo_key_only {
        TrackAudibleMode::Silent
    } else if fader.mute_audible_only() {
        TrackAudibleMode::Fade {
            offset: missing,
            ramp: fader.mute_scale_ramp(),
        }
    } else {
        TrackAudibleMode::SameAsKey
    };
    let ranges = &compensation.graph.tracks[index].group_output_mutes;
    let (gains, pans) = if let Some((daw, id)) = ctx.daw.zip(track.canonical_track_id()) {
        (
            daw.mixer_values(hex_project::MixerModulationTarget::TrackGain(id)),
            daw.mixer_values(hex_project::MixerModulationTarget::TrackPan(id)),
        )
    } else {
        (None, None)
    };
    let modulated = gains.is_some() || pans.is_some();
    if !recording_track
        && !modulated
        && !mixer_recording_track
        && !track.has_gain_automation()
        && ranges.is_empty()
    {
        let base_mix = if solo_key_only {
            track.mix().with_muted(false)
        } else {
            track.mix()
        };
        if let Some(tap) = pre {
            let mut mute = fader.mute_scale_ramp();
            for (dst, &src) in tap.iter_mut().zip(audio.iter()) {
                *dst = base_mix
                    .with_channel_gain([mute.next(); 2])
                    .apply_frame(src);
            }
        }
        if !fader.active() {
            base_mix
                .with_channel_gain(fader.current())
                .apply_block(audio);
        } else {
            for frame in audio.iter_mut() {
                let (_, key_gain) = fader.next_split();
                *frame = base_mix.with_channel_gain(key_gain).apply_frame(*frame);
            }
        }
        return Ok(audible_mode);
    }
    let fader_origin = OriginWindow::from_incoming(
        &compensation.delays,
        ctx.stamps,
        fader_arrival,
        ctx.stamp_summary,
    );
    let automated = track.has_gain_automation() || override_gain.is_some();
    for (i, frame) in audio.iter_mut().enumerate() {
        let (arrangement_frame, transport_is_running) = fader_origin
            .arrangement_frame_and_running(missing + i)
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let live_gain_sample = if recording_track {
            live_gain.next(track, arrangement_frame, override_gain, sample_rate)
        } else {
            None
        };
        let live_mixer = if mixer_recording_track {
            mixer_recording.next_mix_for_track(track, arrangement_frame, sample_rate)
        } else {
            Default::default()
        };
        let mut mix = if live_mixer.has_mix_override() || modulated {
            let at = missing + i;
            track.mix_with_live_override(
                arrangement_frame,
                live_mixer
                    .gain
                    .or(live_gain_sample)
                    .or_else(|| gains?.get(at).copied()),
                live_mixer.balance.or_else(|| pans?.get(at).copied()),
                live_mixer.muted,
            )
        } else if let Some(gain) = live_gain_sample {
            track.recording_mix(arrangement_frame, gain)
        } else {
            track.mix_at(arrangement_frame)
        };
        let group_muted = transport_is_running && !ranges.is_empty() && {
            let next = ranges.partition_point(|range| range.end() <= arrangement_frame);
            ranges
                .get(next)
                .is_some_and(|range| range.contains(arrangement_frame))
        };
        if solo_key_only {
            mix.muted = group_muted || track.key_muted_at(arrangement_frame);
        } else if group_muted {
            mix.muted = true;
        }
        if let Some(tap) = pre.as_deref_mut() {
            tap[i] = fader.pre_fader(mix, *frame);
        }
        let mix = if live_gain_sample.is_some() || live_mixer.has_mix_override() || modulated {
            fader.follow(mix.channel_gain());
            if fader.mute_active() {
                let audible_only = fader.mute_audible_only();
                let scale = fader.next_mute_scale();
                if audible_only {
                    mix
                } else {
                    let gain = mix.channel_gain();
                    mix.with_channel_gain([gain[0] * scale, gain[1] * scale])
                }
            } else {
                mix
            }
        } else if automated {
            let (_, key_gain) = fader.next_automated_split(mix.channel_gain());
            mix.with_channel_gain(key_gain)
        } else {
            let (_, key_gain) = fader.next_split();
            mix.with_channel_gain(key_gain)
        };
        *frame = mix.apply_frame(*frame);
    }
    Ok(audible_mode)
}

enum ReturnAccumTarget<'a> {
    Flat(&'a mut [Frame]),
    Scratch(&'a mut [[Frame; 256]]),
}

impl ReturnAccumTarget<'_> {
    fn slice_mut(&mut self, target: usize, count: usize) -> &mut [Frame] {
        match self {
            Self::Flat(flat) => {
                let start = target * count;
                &mut flat[start..start + count]
            }
            Self::Scratch(returns) => &mut returns[target][..count],
        }
    }
}

struct TrackSendEnv<'a> {
    index: usize,
    track_id: hex_project::TrackId,
    track: &'a crate::Track,
    return_buses: &'a [crate::ReturnBus],
    sample_rate: u32,
    ctx: &'a RouteBlockContext<'a>,
    compensation: &'a mut crate::signal_graph::SignalRuntime,
    mixer_recording: &'a mut gain_recording::LiveMixerState,
}

fn route_compensated_track_sends(
    send_audio: &[Frame],
    pre: &[Frame],
    send_scratch: &mut [Frame],
    mut return_target: ReturnAccumTarget<'_>,
    return_written_mask: &mut u64,
    env: TrackSendEnv<'_>,
) -> Result<(), SessionPlaybackError> {
    let TrackSendEnv {
        index,
        track_id,
        track,
        return_buses,
        sample_rate,
        ctx,
        compensation,
        mixer_recording,
    } = env;
    let count = ctx.count;
    let send_count = compensation.graph.tracks[index].sends.len();
    let fader_arrival_send = compensation.graph.plan.nodes()
        [compensation.graph.tracks[index].fader]
        .output_arrival_frames;
    for send_index in 0..send_count {
        let send = &compensation.graph.tracks[index].sends[send_index];
        let (target, static_gain, edge) = (send.target, send.gain, send.edge);
        let send_audio = if return_buses[target].pre_fader {
            pre
        } else {
            send_audio
        };
        let send_automated = track.has_send_automation_for(send_index);
        let modulation = ctx.daw.and_then(|daw| {
            daw.mixer_values(hex_project::MixerModulationTarget::TrackSend {
                track: track_id,
                return_track: return_buses[target].id,
            })
        });
        let live_send_active =
            mixer_recording.affects_send(track_id, send_index, return_buses, track);
        let target_unwritten = target < 64 && (*return_written_mask & (1_u64 << target)) == 0;
        let target_buf = return_target.slice_mut(target, count);
        if !send_automated && !live_send_active && modulation.is_none() {
            if target_unwritten {
                compensation
                    .edge_scaled_write_block(edge, send_audio, static_gain, target_buf)
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                *return_written_mask |= 1_u64 << target;
            } else {
                compensation
                    .edge_scaled_add_block(edge, send_audio, static_gain, target_buf)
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
        for (i, (dst, &src)) in buf.iter_mut().zip(send_audio.iter()).enumerate() {
            let gain = send_origin.arrangement_frame_and_running(i).map_or(
                static_gain,
                |(arr_frame, _)| {
                    let live = if live_send_active {
                        mixer_recording.next_send_for_track(
                            track,
                            return_buses,
                            send_index,
                            arr_frame,
                            sample_rate,
                        )
                    } else {
                        None
                    };
                    live.or_else(|| modulation?.get(i).copied())
                        .unwrap_or_else(|| track.send_gain_at(send_index, arr_frame))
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

impl SessionPlayback {
    /// Apply track fader and route sends directly from an in-place post-effect
    /// audio slice (without copying through `self.resident_source_scratch`) for
    /// pipelined Main-routed tracks with no sidechain keys or Group outputs.
    pub(super) fn finish_pipelined_main_track_audio<const BLOCK_FRAMES: usize>(
        &mut self,
        index: usize,
        audio: &mut [Frame],
        ctx: &RouteBlockContext<'_>,
        send_scratch: &mut [Frame],
        return_accum: Option<&mut [Frame]>,
        return_written_mask: &mut u64,
    ) -> Result<(), SessionPlaybackError> {
        let route = self.scratch.routes[index];
        let compensation = self
            .compensation
            .as_mut()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let track = &self.revision.arrangement().tracks()[index];
        let recording_track = self.revision.gain_recording_track() == Some(route.id);
        let mixer_recording_track = self.scratch.mixer_recording.affects_track(route.id);
        let override_gain = self
            .capture_gain
            .gain_recording_override
            .filter(|_| recording_track);
        let sample_rate = self.revision.arrangement().sample_rate();
        let return_buses = self.revision.arrangement().return_buses();
        let mut tap = [[0.0; 2]; BLOCK_FRAMES];
        let pre = tap
            .get_mut(..ctx.count)
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let needs_pre =
            needs_pre_fader(track, return_buses, &self.scratch.mixer_recording, route.id);

        let _ = apply_compensated_track_fader(
            audio,
            needs_pre.then_some(&mut *pre),
            TrackFaderEnv {
                index,
                track,
                sample_rate,
                recording_track,
                mixer_recording_track,
                override_gain,
                ctx,
                compensation,
                fader: &mut self.scratch.track_faders[index],
                live_gain: &mut self.scratch.live_gain,
                mixer_recording: &mut self.scratch.mixer_recording,
            },
        )?;

        let return_target = match return_accum {
            Some(flat) => ReturnAccumTarget::Flat(flat),
            None => ReturnAccumTarget::Scratch(&mut self.scratch.returns),
        };
        route_compensated_track_sends(
            audio,
            pre,
            send_scratch,
            return_target,
            return_written_mask,
            TrackSendEnv {
                index,
                track_id: route.id,
                track,
                return_buses,
                sample_rate,
                ctx,
                compensation,
                mixer_recording: &mut self.scratch.mixer_recording,
            },
        )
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
        let tracks = self.revision.arrangement().tracks();
        let track = &tracks[index];
        let recording_track = self.revision.gain_recording_track() == Some(route.id);
        let mixer_recording_track = self.scratch.mixer_recording.affects_track(route.id);
        let override_gain = self
            .capture_gain
            .gain_recording_override
            .filter(|_| recording_track);
        let sample_rate = self.revision.arrangement().sample_rate();
        let return_buses = self.revision.arrangement().return_buses();
        let mut tap = [[0.0; 2]; 256];
        let pre = &mut tap[..ctx.count];
        let needs_pre =
            needs_pre_fader(track, return_buses, &self.scratch.mixer_recording, route.id);

        let audible_mode = apply_compensated_track_fader(
            audio,
            needs_pre.then_some(&mut *pre),
            TrackFaderEnv {
                index,
                track,
                sample_rate,
                recording_track,
                mixer_recording_track,
                override_gain,
                ctx,
                compensation,
                fader: &mut self.scratch.track_faders[index],
                live_gain: &mut self.scratch.live_gain,
                mixer_recording: &mut self.scratch.mixer_recording,
            },
        )?;
        if !in_place_resident {
            self.scratch.resident_sources[index][..count].copy_from_slice(&scratch.audio[..count]);
        }
        scratch.track_audible_mode[index] = audible_mode;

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
                let preserve_key = !to_return
                    && (tracks[target].solo_muted_key_source()
                        || self.scratch.track_faders[target].mute_audible_only());
                let routed = &mut scratch.send[..count];
                if preserve_key {
                    routed.copy_from_slice(&self.scratch.resident_sources[index][..count]);
                } else {
                    audible_mode
                        .write_audible(&self.scratch.resident_sources[index][..count], routed);
                }
                if let Some(tails) = ctx.detached {
                    add_main_track(routed, &tails[index * count..(index + 1) * count]);
                }
                compensation
                    .edge_block(edge, routed)
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                if let Some(capture) = capture.as_mut()
                    && !(matches!(audible_mode, TrackAudibleMode::Silent) && preserve_key)
                {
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
                    match audible_mode {
                        TrackAudibleMode::SameAsKey => {
                            if let Some(tails) = ctx.detached {
                                let routed = &mut scratch.send[..count];
                                routed.copy_from_slice(
                                    &self.scratch.resident_sources[index][..count],
                                );
                                add_main_track(routed, &tails[index * count..(index + 1) * count]);
                                capture.add(
                                    OutputCaptureId::Track(route.id),
                                    ctx.frame_offset,
                                    routed,
                                )?;
                            } else {
                                capture.add(
                                    OutputCaptureId::Track(route.id),
                                    ctx.frame_offset,
                                    &self.scratch.resident_sources[index][..count],
                                )?;
                            }
                        }
                        TrackAudibleMode::Silent => {
                            if let Some(tails) = ctx.detached {
                                capture.add(
                                    OutputCaptureId::Track(route.id),
                                    ctx.frame_offset,
                                    &tails[index * count..(index + 1) * count],
                                )?;
                            }
                        }
                        TrackAudibleMode::Fade { offset, ramp } => {
                            let routed = &mut scratch.send[..count];
                            ramp.apply_block(
                                &self.scratch.resident_sources[index][..count],
                                routed,
                                offset,
                            );
                            if let Some(tails) = ctx.detached {
                                add_main_track(routed, &tails[index * count..(index + 1) * count]);
                            }
                            capture.add(
                                OutputCaptureId::Track(route.id),
                                ctx.frame_offset,
                                routed,
                            )?;
                        }
                    }
                }
            }
        }

        let audio_feed_count = compensation.graph.tracks[index].audio_feeds.len();
        let send_count = compensation.graph.tracks[index].sends.len();
        let has_extra_return_sends =
            self.scratch
                .mixer_recording
                .has_extra_return_sends(route.id, return_buses, track);
        let split_audible = !matches!(audible_mode, TrackAudibleMode::SameAsKey);
        let use_generator_for_key_sends = if !split_audible
            && let Some(tails) = ctx.detached_sends
            && (audio_feed_count != 0 || send_count != 0 || has_extra_return_sends)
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
            let preserve_key = !split_audible
                || tracks[target].solo_muted_key_source()
                || self.scratch.track_faders[target].mute_audible_only();
            if !preserve_key {
                let routed = &mut scratch.send[..count];
                audible_mode.write_audible(&self.scratch.resident_sources[index][..count], routed);
                if let Some(tails) = ctx.detached_sends {
                    add_main_track(routed, &tails[index * count..(index + 1) * count]);
                }
                compensation
                    .edge_scaled_add_block(
                        edge,
                        routed,
                        gain,
                        &mut self.scratch.resident_sources[target][..count],
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            } else if use_generator_for_key_sends {
                compensation
                    .edge_scaled_add_block(
                        edge,
                        generator,
                        gain,
                        &mut self.scratch.resident_sources[target][..count],
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            } else if split_audible && let Some(tails) = ctx.detached_sends {
                let routed = &mut scratch.send[..count];
                routed.copy_from_slice(&self.scratch.resident_sources[index][..count]);
                add_main_track(routed, &tails[index * count..(index + 1) * count]);
                compensation
                    .edge_scaled_add_block(
                        edge,
                        routed,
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
        if let Some(tails) = ctx.detached_pre {
            add_main_track(pre, &tails[index * count..(index + 1) * count]);
        }
        let send_audio: &[Frame] = if split_audible && (send_count != 0 || has_extra_return_sends) {
            audible_mode.write_audible(&self.scratch.resident_sources[index][..count], generator);
            if let Some(tails) = ctx.detached_sends {
                add_main_track(generator, &tails[index * count..(index + 1) * count]);
            }
            &*generator
        } else if use_generator_for_key_sends {
            &*generator
        } else {
            &self.scratch.resident_sources[index][..count]
        };
        route_compensated_track_sends(
            send_audio,
            pre,
            &mut scratch.send,
            ReturnAccumTarget::Scratch(&mut self.scratch.returns),
            return_written_mask,
            TrackSendEnv {
                index,
                track_id: route.id,
                track,
                return_buses,
                sample_rate,
                ctx,
                compensation,
                mixer_recording: &mut self.scratch.mixer_recording,
            },
        )?;
        if has_extra_return_sends {
            for sample_idx in 0..count {
                let extra_sends = self.scratch.mixer_recording.next_extra_sends_for_track(
                    route.id,
                    return_buses,
                    track,
                    sample_rate,
                );
                for &(target, gain) in extra_sends.as_slice() {
                    if target < 64 && (*return_written_mask & (1_u64 << target)) == 0 {
                        self.scratch.returns[target][..count].fill([0.0; 2]);
                        *return_written_mask |= 1_u64 << target;
                    }
                    let src = if return_buses[target].pre_fader {
                        pre[sample_idx]
                    } else {
                        send_audio[sample_idx]
                    };
                    self.scratch.returns[target][sample_idx][0] += src[0] * gain;
                    self.scratch.returns[target][sample_idx][1] += src[1] * gain;
                }
            }
        }
        // After sends and feeds have read `send_audio` (`mixed + detached_sends`),
        // fold any grouped detached tail into `resident_sources[index]` so
        // downstream sidechain key taps (tracks, Returns, and Main) and Main
        // summation see the same `routed = mixed + detached` signal as scalar mode.
        if let Some(tails) = ctx.detached {
            add_main_track(
                &mut self.scratch.resident_sources[index][..count],
                &tails[index * count..(index + 1) * count],
            );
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
        apply_return_bus_mix(buf, bus, &mut self.scratch.return_fade, ctx.daw);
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
                *return_written_mask |= 1_u64 << target;
                compensation
                    .edge_scaled_write_block(
                        edge,
                        buf,
                        gain,
                        &mut self.scratch.returns[target][..count],
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            } else {
                compensation
                    .edge_scaled_add_block(
                        edge,
                        buf,
                        gain,
                        &mut self.scratch.returns[target][..count],
                    )
                    .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
            }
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
        apply_return_bus_mix(buf, bus, &mut self.scratch.return_fade, ctx.daw);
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
        let ForeignRenderStage {
            foreign,
            external,
            daw: _,
        } = stage;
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
            }
            {
                let compensation = self
                    .compensation
                    .as_mut()
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let buf = if has_feeds {
                    &mut scratch.send[..count]
                } else {
                    &mut self.scratch.returns[index][..count]
                };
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
            }
            if has_feeds {
                self.finish_compensated_return_from_send_buf(
                    index,
                    ctx,
                    scratch,
                    capture,
                    return_written_mask,
                )
            } else {
                self.finish_compensated_return_in_place(index, ctx, capture)
            }
        })();
        self.telemetry.render_work.finish(work_start);
        inline_res
    }
}
