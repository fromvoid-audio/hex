//! Seamless warm state adoption and click-free pre-FX seam crossfade for
//! quantized Arrangement section/locator jumps.
//!
//! When a quantized jump installs a compatible Arrangement candidate while
//! playback is running, adopting the live graph's warm DSP chains, PDC delay
//! rings, and monotonic performance clock eliminates the `main_latency_frames`
//! silence dropout and timing shift of a cold graph swap. Simultaneously, a
//! short rate-scaled linear crossfade (`transport_fade::fade_frames(rate)`) on
//! each track's pre-FX Arrangement source eliminates 1-sample waveform step
//! clicks without softening clean zero-crossing drum/synth attacks or causing
//! overshoot.
//!
//! All operations are O(tracks + devices), strictly allocation-free, and
//! transactional via `scratch.routes`.

use super::*;

/// Raw IEEE-754 bit representation of one stereo source frame so [`TrackRoute`]
/// retains `Copy + Eq` without heap allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::session_playback) struct SourceFrameBits([u32; 2]);

impl SourceFrameBits {
    #[inline]
    pub(in crate::session_playback) fn from_frame(frame: Frame) -> Self {
        Self([frame[0].to_bits(), frame[1].to_bits()])
    }

    #[inline]
    pub(in crate::session_playback) fn to_frame(self) -> Frame {
        [f32::from_bits(self.0[0]), f32::from_bits(self.0[1])]
    }
}

/// Active quantized-jump seam crossfade window addressed on the monotonic
/// performance clock so output is bit-for-bit invariant across block sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::session_playback) struct ArrangementJumpCrossfade {
    pub(in crate::session_playback) start_frame: u64,
    pub(in crate::session_playback) frames: u32,
}

impl ArrangementJumpCrossfade {
    #[inline]
    pub(in crate::session_playback) fn active_at(self, performance_frame: u64) -> bool {
        performance_frame < self.start_frame.saturating_add(u64::from(self.frames))
    }
}

/// Threshold below which an incoming sample matches the outgoing seam closely
/// enough (e.g. a clean zero-crossing kick/synth attack from silence) that no
/// crossfade attenuation is needed.
const SEAM_STEP_THRESHOLD: f32 = 1e-4;

/// Apply any active quantized-jump crossfade in place on one track's isolated
/// pre-FX Arrangement source buffer, then record the final sample for a future
/// jump.
#[inline]
pub(in crate::session_playback) fn apply_or_record_track_source(
    route: &mut TrackRoute,
    crossfade: Option<ArrangementJumpCrossfade>,
    performance_frame: u64,
    buf: &mut [Frame],
) {
    if buf.is_empty() {
        return;
    }
    if let Some(fade) = crossfade
        && fade.active_at(performance_frame)
        && let Some(outgoing_bits) = route.jump_crossfade_outgoing
    {
        let outgoing = outgoing_bits.to_frame();
        let fade_len = u64::from(fade.frames.max(1));
        let fade_den = fade_len as f32;
        let mut finished = false;
        for (offset, sample) in buf.iter_mut().enumerate() {
            let at = performance_frame.saturating_add(offset as u64);
            if at < fade.start_frame {
                continue;
            }
            let elapsed = at - fade.start_frame;
            if elapsed >= fade_len {
                finished = true;
                break;
            }
            if elapsed == 0 {
                let step = (outgoing[0] - sample[0])
                    .abs()
                    .max((outgoing[1] - sample[1]).abs());
                if step <= SEAM_STEP_THRESHOLD {
                    finished = true;
                    break;
                }
            }
            let gain_in = elapsed as f32 / fade_den;
            let gain_out = 1.0 - gain_in;
            sample[0] = outgoing[0] * gain_out + sample[0] * gain_in;
            sample[1] = outgoing[1] * gain_out + sample[1] * gain_in;
        }
        if finished
            || performance_frame.saturating_add(buf.len() as u64)
                >= fade.start_frame.saturating_add(fade_len)
        {
            route.jump_crossfade_outgoing = None;
        }
    }
    if let Some(&last) = buf.last() {
        route.last_source_frame = SourceFrameBits::from_frame(last);
    }
}

/// Record the final pre-FX source sample on a normal fast-path block when no
/// quantized-jump crossfade is active.
#[inline]
pub(in crate::session_playback) fn record_track_source_frame(
    route: &mut TrackRoute,
    sample: Frame,
) {
    route.last_source_frame = SourceFrameBits::from_frame(sample);
}

impl SessionPlayback {
    #[inline]
    pub(in crate::session_playback) fn jump_crossfade_active(
        &self,
        performance_frame: u64,
    ) -> bool {
        self.device_transitions
            .jump_crossfade
            .is_some_and(|fade| fade.active_at(performance_frame))
    }

    /// True when `self` (a freshly prepared Arrangement section/locator jump
    /// candidate) shares the exact DSP/PDC topology of a playing `previous`
    /// runtime and can adopt its warm chains, compensation delays, and
    /// monotonic performance clock without allocation.
    fn can_adopt_warm_state_for_quantized_jump(&self, previous: &Self) -> bool {
        if !previous.clocks.playing
            || !self.clocks.playing
            || previous.handoff_policy.stopped_input.is_some()
            || self.handoff_policy.stopped_input.is_some()
            || previous.handoff_policy.linear_arrangement_export
            || self.handoff_policy.linear_arrangement_export
            || previous.handoff_policy.current_sampler_console
            || self.handoff_policy.current_sampler_console
            || self.revision.arrangement().sample_rate()
                != previous.revision.arrangement().sample_rate()
            || self.route_state.routes.iter().any(|route| {
                !matches!(route.owner, RouteOwner::Arrangement) || route.pending.is_some()
            })
        {
            return false;
        }
        match (&self.compensation, &previous.compensation) {
            (None, None) => {}
            (Some(_), Some(old)) => {
                let Some(graph) = self.revision.arrangement().signal_graph.as_ref() else {
                    return false;
                };
                if !old.can_rebind_graph(graph) {
                    return false;
                }
            }
            _ => return false,
        }
        if !self.main_chain.can_inherit_from(&previous.main_chain) {
            return false;
        }
        let new_returns = self.revision.arrangement().return_buses();
        let old_returns = previous.revision.arrangement().return_buses();
        if new_returns.len() != old_returns.len()
            || self.return_chains.len() != previous.return_chains.len()
            || new_returns
                .iter()
                .zip(old_returns.iter())
                .any(|(a, b)| a.id != b.id)
            || self
                .return_chains
                .iter()
                .zip(previous.return_chains.iter())
                .any(|(a, b)| !a.can_inherit_from(b))
        {
            return false;
        }
        let new_tracks = self.revision.arrangement().tracks();
        let old_tracks = previous.revision.arrangement().tracks();
        if new_tracks.len() != old_tracks.len()
            || self.route_state.routes.len() != previous.route_state.routes.len()
            || self.device_chains.len() != previous.device_chains.len()
            || self.mutable_instruments.len() != previous.mutable_instruments.len()
        {
            return false;
        }
        for i in 0..new_tracks.len() {
            if self.route_state.routes[i].id != previous.route_state.routes[i].id
                || !self.device_chains[i].can_inherit_from(&previous.device_chains[i])
            {
                return false;
            }
            match (
                &self.mutable_instruments[i],
                &previous.mutable_instruments[i],
            ) {
                (None, None) => {}
                (Some(new_rt), Some(old_rt)) if new_rt.can_inherit_from(old_rt) => {}
                _ => return false,
            }
        }
        let mut new_src = self.source_effects.chains();
        let mut old_src = previous.source_effects.chains();
        loop {
            match (new_src.next(), old_src.next()) {
                (Some(a), Some(b)) => {
                    if !a.can_inherit_from(b) {
                        return false;
                    }
                }
                (None, None) => break,
                _ => return false,
            }
        }
        true
    }

    /// Adopt `previous`'s warm DSP chains, PDC delay rings, live synth release
    /// tails, and monotonic performance clock at a quantized Arrangement jump,
    /// seeding a per-track seam crossfade so the cut has zero silence gap, zero
    /// timing shift, and zero click. Returns `false` (leaving both runtimes
    /// untouched) when `previous` is stopped or has an incompatible topology.
    pub(crate) fn adopt_warm_state_for_quantized_jump(&mut self, previous: &mut Self) -> bool {
        if !self.can_adopt_warm_state_for_quantized_jump(previous) {
            return false;
        }
        if self.compensation.is_some() && self.swap_compensation_owner(previous).is_err() {
            return false;
        }
        let due = previous.clocks.performance_frame;
        // A pending first-block chase follows the performance clock across
        // the cut. The note admission floor stays in arrangement time.
        if self.clocks.interactive_start_frame == Some(self.clocks.performance_frame) {
            self.clocks.interactive_start_frame = Some(due);
        }
        self.clocks.performance_frame = due;
        self.clocks.run = previous.clocks.run;
        self.clocks.anchor = previous.clocks.anchor;
        self.clocks.authored_epoch = previous.clocks.authored_epoch;

        self.main_chain
            .transfer_history_from(&mut previous.main_chain);
        for (dst, src) in self
            .return_chains
            .iter_mut()
            .zip(previous.return_chains.iter_mut())
        {
            dst.transfer_history_from(src);
        }
        for (dst, src) in self
            .device_chains
            .iter_mut()
            .zip(previous.device_chains.iter_mut())
        {
            dst.transfer_history_from(src);
        }
        for (dst, src) in self
            .source_effects
            .chains_mut()
            .zip(previous.source_effects.chains_mut())
        {
            dst.transfer_history_from(src);
        }
        for (dst, src) in self
            .mutable_instruments
            .iter_mut()
            .zip(previous.mutable_instruments.iter())
        {
            if let (Some(dst), Some(src)) = (dst.as_mut(), src.as_ref()) {
                let _ = dst.inherit_from(src);
                dst.release_for_arrangement_jump(due);
            }
        }

        let fade_len =
            crate::playback::transport_fade::fade_frames(self.revision.arrangement().sample_rate());
        for (dst_route, src_route) in self
            .route_state
            .routes
            .iter_mut()
            .zip(previous.route_state.routes.iter())
        {
            dst_route.jump_crossfade_outgoing = Some(src_route.last_source_frame);
            dst_route.last_source_frame = src_route.last_source_frame;
        }
        self.device_transitions.jump_crossfade = Some(ArrangementJumpCrossfade {
            start_frame: due,
            frames: fade_len,
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_route(outgoing: Frame) -> TrackRoute {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
        let hex_project::Created::Track(id) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "t".into() },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        TrackRoute {
            id,
            owner: RouteOwner::Arrangement,
            pending: None,
            current_incarnation: 0,
            current_first_frame: false,
            retired_browser_start: None,
            midi_paste: None,
            audio_release: None,
            clip_fade: None,
            last_source_frame: SourceFrameBits::from_frame(outgoing),
            jump_crossfade_outgoing: Some(SourceFrameBits::from_frame(outgoing)),
        }
    }

    #[test]
    fn seam_crossfade_eliminates_step_is_block_size_invariant_and_leaves_zero_crossings_untouched()
    {
        let fade = ArrangementJumpCrossfade {
            start_frame: 1_000,
            frames: 16,
        };
        let full_in: Vec<Frame> = (0..24).map(|_| [-0.75, 0.5]).collect();
        let mut ref_out = full_in.clone();
        let mut ref_route = dummy_route([0.75, -0.5]);
        apply_or_record_track_source(&mut ref_route, Some(fade), 1_000, &mut ref_out);
        assert_eq!(
            ref_out[0],
            [0.75, -0.5],
            "sample 0 must match outgoing seam"
        );
        assert_eq!(
            ref_out[16],
            [-0.75, 0.5],
            "post-fade sample must reach full target"
        );
        for w in ref_out[..17].windows(2) {
            assert!((w[1][0] - w[0][0]).abs() <= 1.5 / 16.0 + 1e-5);
            assert!((w[1][1] - w[0][1]).abs() <= 1.0 / 16.0 + 1e-5);
        }
        assert!(ref_route.jump_crossfade_outgoing.is_none());

        // Block-size invariance across chunks of 1 and 5 samples.
        for block in [1, 5, 11] {
            let mut chunked = full_in.clone();
            let mut route = dummy_route([0.75, -0.5]);
            let mut pos = 1_000_u64;
            for chunk in chunked.chunks_mut(block) {
                apply_or_record_track_source(&mut route, Some(fade), pos, chunk);
                pos += chunk.len() as u64;
            }
            assert_eq!(
                chunked, ref_out,
                "block={block} must be bit-for-bit identical"
            );
        }

        // Clean zero-crossing transient from silence is untouched.
        let mut kick = vec![[0.0, 0.0], [0.4, 0.4], [0.9, 0.9], [0.2, 0.2]];
        let expected_kick = kick.clone();
        let mut silent_route = dummy_route([0.0, 0.0]);
        apply_or_record_track_source(&mut silent_route, Some(fade), 1_000, &mut kick);
        assert_eq!(kick, expected_kick);
        assert!(silent_route.jump_crossfade_outgoing.is_none());
    }
}
