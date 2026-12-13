//! Return-bus routing, raw track/source helpers, and public `Renderer` transport facade.

use super::*;

impl RendererRuntime {
    pub(crate) fn render_return_routes<P: MediaPages + ?Sized>(
        &mut self,
        project: &Project,
        block_start: u64,
        output: &mut [Frame],
        mut pages: Option<&mut P>,
    ) -> Result<(), Invalid> {
        let volume_clock = project.midi_volume_timing();
        let volume_timing = volume_clock
            .as_ref()
            .map(|clock| clock as &dyn prepared_tempo::MidiTempoBreaks);
        for offset in (0..output.len()).step_by(256) {
            let count = (output.len() - offset).min(256);
            let start = block_start
                .checked_add(offset as u64)
                .ok_or(Invalid("render range overflow"))?;
            let end = start
                .checked_add(count as u64)
                .ok_or(Invalid("render range overflow"))?;
            let output_chunk = &mut output[offset..offset + count];
            let effect_clock = crate::effect_clock::ArrangementEffectClock::canonical(
                project.tempo_map.as_ref(),
                start,
            );
            for scratch in &mut self.return_scratch {
                scratch[..count].fill([0.0; 2]);
            }
            for (track_index, track) in project.tracks.iter().enumerate() {
                let stateful = track.has_device_chain();
                let ordered = track.requires_ordered_processing();
                let mut scratch = [[0.0; 2]; 256];
                let rendered = &mut scratch[..count];
                if track.audio_content_enabled() {
                    render_track_audio_raw(track, start, end, rendered, pages.as_deref_mut());
                }
                if ordered {
                    if stateful {
                        self.device_chains
                            .get_mut(track_index)
                            .ok_or(Invalid("native device runtime is unavailable"))?
                            .process_range_with_clock(
                                0..track.instrument_position,
                                rendered,
                                Some(&effect_clock),
                                Some(&effect_clock),
                            )
                            .map_err(|_| Invalid("prepared effect segment is invalid"))?;
                    } else {
                        track.apply_ordered_prefix(rendered);
                    }
                    track.apply_instrument_input_gain(rendered);
                    self.source_effects.add_generator(
                        project,
                        track_index,
                        start..end,
                        rendered,
                        volume_timing,
                    )?;
                    track.apply_instrument_output_gain(rendered);
                    if stateful {
                        let chain = self
                            .device_chains
                            .get_mut(track_index)
                            .ok_or(Invalid("native device runtime is unavailable"))?;
                        let effect_count = chain.len();
                        chain
                            .process_range_with_clock(
                                track.instrument_position..effect_count,
                                rendered,
                                Some(&effect_clock),
                                Some(&effect_clock),
                            )
                            .map_err(|_| Invalid("prepared effect segment is invalid"))?;
                    } else {
                        track.apply_ordered_suffix(rendered);
                    }
                } else if stateful {
                    let chain = self
                        .device_chains
                        .get_mut(track_index)
                        .ok_or(Invalid("native device runtime is unavailable"))?;
                    chain
                        .process_range_with_clock(
                            0..chain.len(),
                            rendered,
                            Some(&effect_clock),
                            Some(&effect_clock),
                        )
                        .map_err(|_| Invalid("prepared effect segment is invalid"))?;
                }
                if !ordered {
                    self.source_effects.add_generator(
                        project,
                        track_index,
                        start..end,
                        rendered,
                        volume_timing,
                    )?;
                }
                for (frame_index, source) in rendered.iter().copied().enumerate() {
                    let mix = track.mix_at(start + frame_index as u64);
                    let mixed = mix.apply_frame(source);
                    output_chunk[frame_index][0] += mixed[0];
                    output_chunk[frame_index][1] += mixed[1];
                    for (send_index, send) in track.sends.iter().enumerate() {
                        let mixed = if project.return_buses[send.return_index].pre_fader {
                            mix.with_channel_gain([1.0; 2]).apply_frame(source)
                        } else {
                            mixed
                        };
                        let send_gain = track.send_gain_at(send_index, start + frame_index as u64);
                        let target = self
                            .return_scratch
                            .get_mut(send.return_index)
                            .ok_or(Invalid("compiled return send target is missing"))?;
                        target[frame_index][0] += mixed[0] * send_gain;
                        target[frame_index][1] += mixed[1] * send_gain;
                    }
                }
            }
            if !project.return_feed_plan.is_empty() {
                for &index in project.return_feed_plan.order() {
                    let bus = &project.return_buses[index];
                    let frames = &mut self.return_scratch[index][..count];
                    let chain = self
                        .return_chains
                        .get_mut(index)
                        .ok_or(Invalid("return runtime is unavailable"))?;
                    chain
                        .process_range_with_clock(
                            0..chain.len(),
                            frames,
                            Some(&effect_clock),
                            Some(&effect_clock),
                        )
                        .map_err(|_| Invalid("prepared return segment is invalid"))?;
                    if let Some(matrix) = bus.matrix {
                        matrix.apply_block(frames);
                    }
                    if bus.muted {
                        frames.fill([0.0; 2]);
                    } else {
                        for frame in frames {
                            frame[0] *= bus.gain;
                            frame[1] *= bus.gain;
                        }
                    }
                    project
                        .return_feed_plan
                        .propagate(index, &mut self.return_scratch, count);
                }
                // Main always sums in pinned bus order, not dependency order.
                for frames in &self.return_scratch {
                    for (destination, source) in output_chunk.iter_mut().zip(&frames[..count]) {
                        destination[0] += source[0];
                        destination[1] += source[1];
                    }
                }
                continue;
            }
            for (index, bus) in project.return_buses.iter().enumerate() {
                let bus_frames = self
                    .return_scratch
                    .get_mut(index)
                    .ok_or(Invalid("return scratch is unavailable"))?;
                let frames = &mut bus_frames[..count];
                if let Some(chain) = self.return_chains.get_mut(index) {
                    chain
                        .process_range_with_clock(
                            0..chain.len(),
                            frames,
                            Some(&effect_clock),
                            Some(&effect_clock),
                        )
                        .map_err(|_| Invalid("prepared return segment is invalid"))?;
                } else {
                    return Err(Invalid("return runtime is unavailable"));
                }
                if let Some(matrix) = bus.matrix {
                    matrix.apply_block(frames);
                }
                if !bus.muted {
                    for (destination, source) in output_chunk.iter_mut().zip(frames.iter()) {
                        destination[0] += source[0] * bus.gain;
                        destination[1] += source[1] * bus.gain;
                    }
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn render_track_audio_raw<P: MediaPages + ?Sized>(
    track: &Track,
    start_frame: u64,
    end_frame: u64,
    output: &mut [Frame],
    pages: Option<&mut P>,
) {
    track.render_audio_range_captured_with_mix(
        crate::track::AudioRangeMix {
            start_frame,
            end_frame,
            source_mix: PreparedTrackMix::identity(),
            excluded: &[],
        },
        output,
        pages,
        None,
    );
}

/// Add every enabled contributor's generated signal to the chosen receiver's
/// source slot. The caller places this between local prefix and suffix stages.
pub(crate) fn render_source_generators(
    project: &Project,
    receiver_index: usize,
    start_frame: u64,
    end_frame: u64,
    output: &mut [Frame],
    timing: Option<&dyn prepared_tempo::MidiTempoBreaks>,
) -> Result<(), Invalid> {
    let receiver = project
        .tracks
        .get(receiver_index)
        .ok_or(Invalid("source receiver track is missing"))?;
    if !receiver.receives_source_audio() {
        return Ok(());
    }
    for (contributor_index, contributor) in project.tracks.iter().enumerate() {
        let contributes_to_receiver = match receiver.source_id() {
            Some(source) => {
                contributor.source_id() == Some(source)
                    && contributor.source_receiver_index() == Some(receiver_index)
            }
            None => contributor_index == receiver_index && contributor.source_id().is_none(),
        };
        if !contributes_to_receiver || !contributor.source_input_enabled() {
            continue;
        }
        contributor.render_instrument_range_with_mix(
            (start_frame, end_frame),
            output,
            None,
            None,
            PreparedTrackMix::identity(),
            crate::track::TrackInstrumentContext {
                timing,
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

pub struct Renderer<'a> {
    pub(crate) project: &'a Project,
    pub(crate) position: u64,
    pub(crate) playing: bool,
    pub(crate) runtime: RendererRuntime,
}
impl<'a> Renderer<'a> {
    pub fn new(project: &'a Project) -> Self {
        Self {
            project,
            position: 0,
            playing: false,
            runtime: RendererRuntime::new(project),
        }
    }

    /// Enable effect telemetry explicitly for headless diagnostics. Offline
    /// exports leave this disabled; native instrument telemetry uses Playback.
    pub fn set_effect_metering(&mut self, enabled: bool) {
        for chain in self
            .runtime
            .device_chains
            .iter_mut()
            .chain(self.runtime.source_effects.chains_mut())
            .chain(self.runtime.return_chains.iter_mut())
            .chain(std::iter::once(&mut self.runtime.main_chain))
        {
            chain.set_metering(enabled);
        }
    }

    pub fn play(&mut self) {
        self.playing = true;
    }

    pub fn pause(&mut self) {
        self.playing = false;
    }

    pub fn seek(&mut self, position: u64) {
        if self.position != position {
            self.runtime.reset();
        }
        self.position = position;
    }

    pub fn position(&self) -> u64 {
        self.position
    }

    /// Overwrites the output. Pausing emits silence without advancing.
    /// Runtime storage is prepared by `new`; rendering does not allocate.
    /// On position overflow returns an error without changing output or transport.
    pub fn render(&mut self, output: &mut [Frame]) -> Result<(), Invalid> {
        self.runtime
            .render_without_pages(self.project, &mut self.position, self.playing, output)
    }

    /// Observe the same completed render once, without another source pass.
    /// No observation occurs on error; observer failure/panic has no rollback
    /// guarantee because the existing render has already completed.
    pub fn render_with_main_observer(
        &mut self,
        output: &mut [Frame],
        observer: Option<&mut MainOutputObserver<'_>>,
    ) -> Result<(), Invalid> {
        self.render(output)?;
        if let Some(observer) = observer {
            observer(output);
        }
        Ok(())
    }

    /// Streamed counterpart; retains the existing source-local miss policy.
    /// The sample borrow is never retained and no telemetry storage is added.
    pub fn render_with_pages_and_main_observer<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
        observer: Option<&mut MainOutputObserver<'_>>,
    ) -> Result<(), Invalid> {
        self.render_with_pages(output, pages)?;
        if let Some(observer) = observer {
            observer(output);
        }
        Ok(())
    }

    /// Render with a borrowed page view. Missing streamed pages contribute
    /// silence while transport and other source contributions continue.
    pub fn render_with_pages<P: MediaPages + ?Sized>(
        &mut self,
        output: &mut [Frame],
        pages: &mut P,
    ) -> Result<(), Invalid> {
        self.runtime.render_with_pages(
            self.project,
            &mut self.position,
            self.playing,
            output,
            Some(pages),
        )
    }
}
