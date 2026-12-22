//! Resident browser and V-paste auditions. The immutable clip and its PCM stay
//! with the prepared revision. Only source timing moves onto the performance
//! clock for audio. MIDI uses a temporary clip offset until a transport
//! discontinuity, leaving the canonical notes and subsequent passes intact.
use super::{SessionPlayback, TrackRoute};
use crate::playback::LivePaste;
use crate::{Clip, Frame, Invalid, MediaPages, Project, Track, playback::BrowserAuditionTiming};
use hex_project::TrackId;

struct Pending {
    midi_clip: Option<hex_project::ClipId>,
    track: TrackId,
    start: u64,
    timing: BrowserAuditionTiming,
}

#[derive(Clone, Copy)]
struct Early {
    tap: LivePaste,
    source_index: usize,
    clip_index: usize,
    launch: u64,
    finish: u64,
}

#[derive(Clone, Copy)]
struct Voice {
    // Valid only in this prepared revision. Rebind active and pending voices on handoff.
    clip_index: usize,
    track: TrackId,
    start: u64,
    end: u64,
    launch: u64,
    finish: u64,
    pass: u64,
}

#[derive(Clone, Copy)]
struct PromotedRetired {
    track: TrackId,
    start: u64,
    end: u64,
    pass: u64,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Voices {
    early: Option<Early>,
    active: Option<Voice>,
    pending_start: Option<u64>,
    retired_start: Option<u64>,
    promoted_retired_start: Option<u64>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct VoiceState {
    early: Option<Early>,
    // A short hit can finish before its canonical graph arrives. Keep its
    // launch for handoff without forcing the audition render path afterward.
    completed: Option<Early>,
    active: Option<Voice>,
    /// Future-quantized audition waiting for its launch frame while `active`
    /// keeps sounding uninterrupted until that exact sample.
    pending: Option<Voice>,
    /// Occurrence replaced when `pending` promotes to `active` mid-block.
    /// Kept inside `VoiceState` so render-transaction rollback restores it
    /// without mutating `self.routes`.
    promoted_retired: Option<PromotedRetired>,
    // Retired occurrences belong to their track routes. They all expire on
    // loop wrap; this limit restores the ordinary render path on a linear pass.
    retired_until: u64,
    retired_pass: u64,
}

#[derive(Default)]
pub(super) struct BrowserAudition {
    pending: Option<Pending>,
    output_identity: u64,
    output_epoch: u64,
    pub(super) voices: VoiceState,
}

impl BrowserAudition {
    fn matching_pending(&self) -> Option<&Pending> {
        self.pending.as_ref().filter(|pending| {
            pending
                .timing
                .matches_transport(self.output_identity, self.output_epoch)
        })
    }

    pub(super) fn pending_track(&self) -> Option<TrackId> {
        self.matching_pending().map(|pending| pending.track)
    }

    pub(super) fn retained_bytes(&self) -> Option<usize> {
        self.pending
            .as_ref()
            .map_or(Some(0), |pending| pending.timing.grid.retained_bytes())
    }
}

impl SessionPlayback {
    pub(crate) fn trigger_live_paste(&mut self, tap: LivePaste) -> bool {
        if !self.clocks.playing
            || self.active_loop_region().is_some_and(|region| {
                tap.launch_frame >= region.end() || tap.launch_frame < region.start()
            })
        {
            return false;
        }
        let project = self.revision.arrangement();
        let Some(index) = track_index(project, tap.track) else {
            return false;
        };
        if !self
            .route_state
            .routes
            .get(index)
            .is_some_and(|route| matches!(route.owner, super::RouteOwner::Arrangement))
        {
            return false;
        }
        let Some(source_index) = track_index(project, tap.source_track) else {
            return false;
        };
        let Some((clip_index, audio)) = project
            .tracks()
            .get(source_index)
            .and_then(|track| clip_at(track, tap.source_start))
            .and_then(|(index, clip)| Some((index, clip.audio.as_ref()?)))
            .filter(|(_, audio)| audio.frames().as_ptr().addr() == tap.pcm_identity)
        else {
            return false;
        };
        let delay = tap
            .launch_frame
            .saturating_sub(self.clocks.arrangement_frame);
        let Some(launch) = self.clocks.performance_frame.checked_add(delay) else {
            return false;
        };
        let Some(finish) = launch.checked_add(audio.frames().len() as u64) else {
            return false;
        };
        self.aux_routers.browser_audition.voices.completed = None;
        self.aux_routers.browser_audition.voices.early = Some(Early {
            tap,
            source_index,
            clip_index,
            launch,
            finish,
        });
        true
    }

    pub(crate) fn browser_audition_retained_bytes(&self) -> Option<usize> {
        self.aux_routers.browser_audition.retained_bytes()
    }

    pub(crate) fn arm_midi_paste(
        &mut self,
        track: TrackId,
        clip: hex_project::ClipId,
        start: u64,
        timing: &BrowserAuditionTiming,
    ) {
        self.aux_routers.browser_audition.pending = Some(Pending {
            track,
            midi_clip: Some(clip),
            start,
            timing: timing.clone(),
        });
    }

    pub(crate) fn arm_browser_audition(
        &mut self,
        track: TrackId,
        start: u64,
        timing: BrowserAuditionTiming,
    ) {
        let project = self.revision.arrangement();
        if audition_clip(project, track, start).is_some_and(|(_, clip)| !clip.is_streamed()) {
            self.aux_routers.browser_audition.pending = Some(Pending {
                track,
                midi_clip: None,
                start,
                timing,
            });
        }
    }
    pub(crate) fn bind_browser_audition_transport(&mut self, output_identity: u64, epoch: u64) {
        self.aux_routers.browser_audition.output_identity = output_identity;
        self.aux_routers.browser_audition.output_epoch = epoch;
    }

    /// Called once after the exact successor inherits transport. The frozen
    /// grid stays with that successor until control-side graph reclamation.
    pub(crate) fn inherit_browser_audition(&mut self, previous: &Self) {
        if !self.clocks.playing {
            return;
        }
        let project = self.revision.arrangement();
        let audition = &self.aux_routers.browser_audition;
        let pending = audition.matching_pending();
        if let Some(midi) = pending
            && let Some(clip) = midi.midi_clip
            && self.clocks.arrangement_frame > midi.start
            && let Some(route) = self
                .route_state
                .routes
                .iter_mut()
                .find(|route| route.id == midi.track)
        {
            // The handoff suppresses pre-cut occurrences, including mutable
            // release tails. This newly created clip had no previous owner.
            // Its translated onsets must be admitted exactly once.
            self.route_state
                .suppressions
                .retain(|entry| entry.clip != clip);
            route.midi_paste = Some(crate::track::MidiPaste {
                clip,
                delay: self.clocks.arrangement_frame - midi.start,
                arrangement: self.clocks.arrangement_frame,
                performance: self.clocks.performance_frame,
            });
        }
        let old = previous.revision.arrangement();
        let prior = previous.aux_routers.browser_audition.voices;
        let mut voices = VoiceState {
            retired_pass: self.clocks.arrangement_loop_pass,
            ..Default::default()
        };
        if !prior.is_empty() || self.aux_routers.browser_audition.voices.retired_until != 0 {
            for route in &mut self.route_state.routes {
                route.retired_browser_start = None;
            }
        }
        if prior.retired_until > previous.clocks.arrangement_frame
            && prior.retired_pass == self.clocks.arrangement_loop_pass
        {
            for (route, old_track) in previous.route_state.routes.iter().zip(old.tracks()) {
                let Some(start) = route.retired_browser_start else {
                    continue;
                };
                let Some((_, original)) = clip_at(old_track, start) else {
                    continue;
                };
                if !(start..original.end).contains(&previous.clocks.arrangement_frame) {
                    continue;
                }
                if let Some((index, _, clip)) = retained_clip(project, route.id, start, original)
                    && let Some(target) = self.route_state.routes.get_mut(index)
                {
                    voices.retire(target, start, clip.end, self.clocks.arrangement_frame);
                }
            }
        }
        if let Some(promoted) = prior.promoted_retired
            && promoted.pass == self.clocks.arrangement_loop_pass
            && (promoted.start..promoted.end).contains(&previous.clocks.arrangement_frame)
            && let Some((_, original)) = audition_clip(old, promoted.track, promoted.start)
            && let Some((index, _, clip)) =
                retained_clip(project, promoted.track, promoted.start, original)
            && let Some(target) = self.route_state.routes.get_mut(index)
        {
            voices.retire(
                target,
                promoted.start,
                clip.end,
                self.clocks.arrangement_frame,
            );
        }
        let carry_voice = |mut voice: Voice| {
            let original = old
                .tracks()
                .get(track_index(old, voice.track)?)?
                .clips
                .get(voice.clip_index)?;
            let (_, clip_index, clip) = retained_clip(project, voice.track, voice.start, original)?;
            voice.clip_index = clip_index;
            voice.end = clip.end;
            // Editing a sounding gate cannot restart an already finished audition.
            if self.clocks.performance_frame < voice.finish {
                voice.finish = voice.launch.checked_add(voice.end - voice.start)?;
            }
            Some(voice)
        };
        voices.active = prior.active.and_then(carry_voice);
        voices.pending = prior.pending.and_then(carry_voice);
        if let Some(pending) = pending.filter(|p| p.midi_clip.is_none())
            && let Some((clip_index, clip)) = audition_clip(project, pending.track, pending.start)
        {
            let delay = if let Some(tempo) = &project.tempo_map {
                pending
                    .timing
                    .grid
                    .next_frame(tempo, self.clocks.arrangement_frame)
                    .ok()
                    .and_then(|next| {
                        if let Some(region) = self.active_loop_region()
                            && next >= region.end()
                        {
                            let wrapped = pending
                                .timing
                                .grid
                                .next_frame(tempo, region.start())
                                .ok()
                                .filter(|frame| *frame < region.end())
                                .unwrap_or(region.start());
                            (region.end() - self.clocks.arrangement_frame)
                                .checked_add(wrapped - region.start())
                        } else {
                            next.checked_sub(self.clocks.arrangement_frame)
                        }
                    })
            } else {
                Some(0)
            };
            // The edit can arrive after the entire sample has played. Keep
            // the original performance clock even then to avoid a second hit.
            let started = prior.early.or(prior.completed).filter(|early| {
                early.tap.track == pending.track
                    && early.tap.start == pending.start
                    && clip.audio.as_ref().is_some_and(|audio| {
                        audio.frames().as_ptr().addr() == early.tap.pcm_identity
                    })
            });
            if let Some(launch) = started.map(|early| early.launch).or_else(|| {
                delay.and_then(|delay| self.clocks.performance_frame.checked_add(delay))
            }) && let Some(finish) = launch.checked_add(clip.end - clip.start)
            {
                let next_voice = Voice {
                    clip_index,
                    track: pending.track,
                    start: clip.start,
                    end: clip.end,
                    launch,
                    finish,
                    pass: self.clocks.arrangement_loop_pass,
                };
                let defer_behind_sounding_active = launch > self.clocks.performance_frame
                    && voices.active.is_some_and(|old| {
                        // A retrigger of the same occurrence can replace a waiting
                        // launch, but its sounding PCM continues to the new onset.
                        self.clocks.performance_frame < old.finish
                            && (old.launch <= self.clocks.performance_frame
                                || (old.track, old.start) != (pending.track, pending.start))
                    });
                if defer_behind_sounding_active {
                    if let Some(old_pending) = voices.pending.take()
                        && (old_pending.track, old_pending.start) != (pending.track, pending.start)
                        && let Some(index) = track_index(project, old_pending.track)
                        && let Some(route) = self.route_state.routes.get_mut(index)
                        && old_pending.pass == self.clocks.arrangement_loop_pass
                    {
                        voices.retire(
                            route,
                            old_pending.start,
                            old_pending.end,
                            self.clocks.arrangement_frame,
                        );
                    }
                    voices.pending = Some(next_voice);
                } else {
                    for old in [voices.active, voices.pending.take()].into_iter().flatten() {
                        if (old.track, old.start) != (pending.track, pending.start)
                            && let Some(index) = track_index(project, old.track)
                            && let Some(route) = self.route_state.routes.get_mut(index)
                            && old.pass == self.clocks.arrangement_loop_pass
                        {
                            voices.retire(route, old.start, old.end, self.clocks.arrangement_frame);
                        }
                    }
                    voices.active = Some(next_voice);
                }
            }
        }
        self.aux_routers.browser_audition.voices = voices;
    }
}

impl VoiceState {
    fn retire(&mut self, route: &mut TrackRoute, start: u64, end: u64, arrangement: u64) {
        // Arrangement clips cannot overlap on one track, so one slot per
        // route covers every replaced occurrence still crossing the playhead.
        if (start..end).contains(&arrangement) {
            route.retired_browser_start = Some(start);
            self.retired_until = self.retired_until.max(end);
        }
    }

    pub(super) fn settle(&mut self, performance: u64, arrangement: u64, pass: u64) {
        if self.early.is_some_and(|early| performance >= early.finish) {
            self.completed = self.early.take();
        }
        if let Some(next) = self.pending
            && performance >= next.launch
        {
            if let Some(old) = self.active
                && (old.track, old.start) != (next.track, next.start)
                && old.pass == pass
                && (old.start..old.end).contains(&arrangement)
            {
                self.promoted_retired = Some(PromotedRetired {
                    track: old.track,
                    start: old.start,
                    end: old.end,
                    pass,
                });
            }
            self.active = Some(next);
            self.pending = None;
        }
        if let Some(voice) = &mut self.active {
            if performance >= voice.finish
                && (pass != voice.pass || !(voice.start..voice.end).contains(&arrangement))
            {
                self.active = None;
            } else {
                voice.pass = pass;
            }
        }
        if let Some(promoted) = self.promoted_retired
            && (pass != promoted.pass || arrangement >= promoted.end)
        {
            self.promoted_retired = None;
        }
        if pass != self.retired_pass || arrangement >= self.retired_until {
            self.retired_until = 0;
        }
    }

    /// Re-evaluate authored-clip suppression as soon as a voice finishes or a
    /// future-quantized pending voice reaches its exact launch sample.
    /// The caller already ends each block at the next Arrangement loop wrap.
    pub(super) fn block_span(self, performance: u64, frames: usize) -> usize {
        let mut span = frames;
        if let Some(voice) = self.active
            && voice.finish > performance
        {
            span = span.min(usize::try_from(voice.finish - performance).unwrap_or(usize::MAX));
        }
        if let Some(next) = self.pending
            && next.launch > performance
        {
            span = span.min(usize::try_from(next.launch - performance).unwrap_or(usize::MAX));
        }
        span
    }

    pub(super) fn for_track(self, route: &TrackRoute) -> Voices {
        Voices {
            early: self.early.filter(|early| early.tap.track == route.id),
            active: self.active.filter(|voice| voice.track == route.id),
            pending_start: self
                .pending
                .filter(|voice| voice.track == route.id)
                .map(|voice| voice.start),
            retired_start: if self.retired_until != 0 {
                route.retired_browser_start
            } else {
                None
            },
            promoted_retired_start: self
                .promoted_retired
                .filter(|retired| retired.track == route.id)
                .map(|retired| retired.start),
        }
    }

    pub(super) fn is_empty(self) -> bool {
        self.early.is_none()
            && self.active.is_none()
            && self.pending.is_none()
            && self.promoted_retired.is_none()
            && self.retired_until == 0
    }
}

impl Voices {
    pub(super) fn is_empty(self) -> bool {
        self.early.is_none()
            && self.active.is_none()
            && self.pending_start.is_none()
            && self.retired_start.is_none()
            && self.promoted_retired_start.is_none()
    }

    /// Replace the authored occurrence only in the live render. The caller
    /// continues to process the raw audio through the ordinary track graph.
    pub(super) fn arrangement<P: MediaPages + ?Sized>(
        self,
        track: &Track,
        arrangement: u64,
        performance: u64,
        output: &mut [Frame],
        pages: Option<&mut P>,
        fade: Option<crate::loop_seam::LoopEndFade>,
    ) -> Result<(), Invalid> {
        track.render_raw_audio_excluding(
            arrangement,
            output,
            pages,
            &[
                self.active.map(|voice| voice.start),
                self.pending_start,
                self.retired_start,
                self.promoted_retired_start,
            ],
        )?;
        if let Some(fade) = fade {
            fade.apply(arrangement, output);
        }
        self.add_committed(track, performance, output);
        Ok(())
    }

    pub(super) fn add_early(self, project: &Project, performance: u64, output: &mut [Frame]) {
        if let Some(early) = self.early
            && performance < early.finish
            && let Some(track) = project.tracks().get(early.source_index)
            && let Some(audio) = track
                .clips
                .get(early.clip_index)
                .and_then(|c| c.audio.as_ref())
        {
            let from = early
                .launch
                .saturating_sub(performance)
                .min(output.len() as u64) as usize;
            let source = performance.saturating_sub(early.launch) as usize;
            let len = (output.len() - from).min(audio.frames().len() - source);
            output[from..from + len].copy_from_slice(&audio.frames()[source..source + len]);
        }
    }

    pub(super) fn add_committed(self, track: &Track, performance: u64, output: &mut [Frame]) {
        let Some(voice) = self.active else { return };
        let offset =
            usize::try_from(voice.launch.saturating_sub(performance)).unwrap_or(usize::MAX);
        let end = usize::try_from(voice.finish.saturating_sub(performance))
            .unwrap_or(usize::MAX)
            .min(output.len());
        if offset >= end {
            return;
        }
        let Some(clip) = track.clips.get(voice.clip_index) else {
            return;
        };
        let output = &mut output[offset..end];
        let source_start = clip
            .start
            .saturating_add(performance.saturating_sub(voice.launch));
        let source_end = source_start.saturating_add(output.len() as u64);
        track.render_resident_clip(
            clip,
            source_start,
            source_end,
            output,
            None,
            crate::PreparedTrackMix::identity(),
        );
    }
}

fn audition_clip(project: &Project, track: TrackId, start: u64) -> Option<(usize, &Clip)> {
    clip_at(project.tracks().get(track_index(project, track)?)?, start)
}

fn track_index(project: &Project, track: TrackId) -> Option<usize> {
    match &project.signal_graph {
        Some(graph) => graph.track_index(track),
        None => project
            .tracks()
            .iter()
            .position(|row| row.canonical_track_id() == Some(track)),
    }
}

fn retained_clip<'a>(
    project: &'a Project,
    track: TrackId,
    start: u64,
    original: &Clip,
) -> Option<(usize, usize, &'a Clip)> {
    let index = track_index(project, track)?;
    let (slot, clip) = clip_at(project.tracks().get(index)?, start)?;
    (clip.source_offset == original.source_offset
        && clip
            .audio
            .as_ref()?
            .shares_pcm_with(original.audio.as_ref()?))
    .then_some((index, slot, clip))
}

#[cfg(test)]
thread_local! {
    static ONSET_SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn clip_at(track: &Track, start: u64) -> Option<(usize, &Clip)> {
    #[cfg(test)]
    ONSET_SEARCHES.set(ONSET_SEARCHES.get() + 1);
    // Overwrite can append the replacement after both retained fragments.
    // Only the prepared overlap clusters are ordered by time.
    let mut onset = None;
    crate::clip_index::visit_indexed(
        &track.clip_index,
        &track.clips,
        start,
        start.checked_add(1)?,
        |index, clip| {
            if clip.start == start {
                onset = Some((index, clip));
            }
        },
    );
    onset
}

#[cfg(test)]
mod tests;
