//! One resident browser-triggered clip. The immutable clip and its PCM stay
//! with the prepared revision. Only source timing moves onto the performance
//! clock, so an Arrangement loop or late publication cannot shorten the read.
use super::{SessionPlayback, TrackRoute};
use crate::{Clip, Frame, Invalid, MediaPages, Project, Track, playback::BrowserAuditionTiming};
use hex_project::TrackId;

struct Pending {
    track: TrackId,
    start: u64,
    timing: BrowserAuditionTiming,
}

#[derive(Clone, Copy)]
struct Voice {
    track: TrackId,
    start: u64,
    end: u64,
    launch: u64,
    finish: u64,
    pass: u64,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Voices {
    active: Option<Voice>,
    retired_start: Option<u64>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct VoiceState {
    active: Option<Voice>,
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
    pub(super) fn retained_bytes(&self) -> Option<usize> {
        self.pending
            .as_ref()
            .map_or(Some(0), |pending| pending.timing.grid.retained_bytes())
    }
}

impl SessionPlayback {
    pub(crate) fn browser_audition_retained_bytes(&self) -> Option<usize> {
        self.browser_audition.retained_bytes()
    }

    pub(crate) fn arm_browser_audition(
        &mut self,
        track: TrackId,
        start: u64,
        timing: BrowserAuditionTiming,
    ) {
        let project = self.revision.arrangement();
        if audition_clip(project, track, start).is_some_and(|clip| !clip.is_streamed()) {
            self.browser_audition.pending = Some(Pending {
                track,
                start,
                timing,
            });
        }
    }
    pub(crate) fn bind_browser_audition_transport(&mut self, output_identity: u64, epoch: u64) {
        self.browser_audition.output_identity = output_identity;
        self.browser_audition.output_epoch = epoch;
    }

    /// Called once after the exact successor inherits transport. The frozen
    /// grid stays with that successor until control-side graph reclamation.
    pub(crate) fn inherit_browser_audition(&mut self, previous: &Self) {
        if !self.playing {
            return;
        }
        let project = self.revision.arrangement();
        let old = previous.revision.arrangement();
        let prior = previous.browser_audition.voices;
        let mut voices = VoiceState {
            retired_pass: self.arrangement_loop_pass,
            ..Default::default()
        };
        if !prior.is_empty() || self.browser_audition.voices.retired_until != 0 {
            for route in &mut self.routes {
                route.retired_browser_start = None;
            }
        }
        if prior.retired_until > previous.arrangement_frame
            && prior.retired_pass == self.arrangement_loop_pass
        {
            for (route, old_track) in previous.routes.iter().zip(old.tracks()) {
                let Some(start) = route.retired_browser_start else {
                    continue;
                };
                let Some(original) = clip_at(old_track, start) else {
                    continue;
                };
                if !(start..original.end).contains(&previous.arrangement_frame) {
                    continue;
                }
                if let Some((index, clip)) = retained_clip(project, route.id, start, original)
                    && let Some(target) = self.routes.get_mut(index)
                {
                    voices.retire(target, start, clip.end, self.arrangement_frame);
                }
            }
        }
        voices.active = prior.active.and_then(|mut voice| {
            let original = audition_clip(old, voice.track, voice.start)?;
            let (_, clip) = retained_clip(project, voice.track, voice.start, original)?;
            voice.end = clip.end;
            // Editing a sounding gate cannot restart an already finished audition.
            if self.performance_frame < voice.finish {
                voice.finish = voice.launch.checked_add(voice.end - voice.start)?;
            }
            Some(voice)
        });
        if let Some(pending) = &self.browser_audition.pending
            && pending.timing.matches_transport(
                self.browser_audition.output_identity,
                self.browser_audition.output_epoch,
            )
            && let Some(clip) = audition_clip(project, pending.track, pending.start)
        {
            let delay = if let Some(tempo) = &project.tempo_map {
                pending
                    .timing
                    .grid
                    .next_frame(tempo, self.arrangement_frame)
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
                            (region.end() - self.arrangement_frame)
                                .checked_add(wrapped - region.start())
                        } else {
                            next.checked_sub(self.arrangement_frame)
                        }
                    })
            } else {
                Some(0)
            };
            if let Some(launch) = delay.and_then(|delay| self.performance_frame.checked_add(delay))
                && let Some(finish) = launch.checked_add(clip.end - clip.start)
            {
                if let Some(old) = voices.active
                    && (old.track, old.start) != (pending.track, pending.start)
                    && let Some(index) = track_index(project, old.track)
                    && let Some(route) = self.routes.get_mut(index)
                    && old.pass == self.arrangement_loop_pass
                {
                    voices.retire(route, old.start, old.end, self.arrangement_frame);
                }
                voices.active = Some(Voice {
                    track: pending.track,
                    start: clip.start,
                    end: clip.end,
                    launch,
                    finish,
                    pass: self.arrangement_loop_pass,
                });
            }
        }
        self.browser_audition.voices = voices;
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
        if let Some(voice) = &mut self.active {
            if performance >= voice.finish
                && (pass != voice.pass || !(voice.start..voice.end).contains(&arrangement))
            {
                self.active = None;
            } else {
                voice.pass = pass;
            }
        }
        if pass != self.retired_pass || arrangement >= self.retired_until {
            self.retired_until = 0;
        }
    }

    /// Re-evaluate authored-clip suppression as soon as a voice finishes.
    /// The caller already ends each block at the next Arrangement loop wrap.
    pub(super) fn block_span(self, performance: u64, frames: usize) -> usize {
        if let Some(voice) = self.active
            && voice.finish > performance
        {
            frames.min(usize::try_from(voice.finish - performance).unwrap_or(usize::MAX))
        } else {
            frames
        }
    }

    pub(super) fn for_track(self, route: &TrackRoute) -> Voices {
        Voices {
            active: self.active.filter(|voice| voice.track == route.id),
            retired_start: if self.retired_until != 0 {
                route.retired_browser_start
            } else {
                None
            },
        }
    }

    pub(super) fn is_empty(self) -> bool {
        self.active.is_none() && self.retired_until == 0
    }
}

impl Voices {
    pub(super) fn is_empty(self) -> bool {
        self.active.is_none() && self.retired_start.is_none()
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
            [self.active.map(|voice| voice.start), self.retired_start],
        )?;
        if let Some(fade) = fade {
            fade.apply(arrangement, output);
        }
        self.add(track, performance, output);
        Ok(())
    }

    pub(super) fn add(self, track: &Track, performance: u64, output: &mut [Frame]) {
        let Some(voice) = self.active else { return };
        let offset =
            usize::try_from(voice.launch.saturating_sub(performance)).unwrap_or(usize::MAX);
        let end = usize::try_from(voice.finish.saturating_sub(performance))
            .unwrap_or(usize::MAX)
            .min(output.len());
        if offset >= end {
            return;
        }
        let Some(clip) = clip_at(track, voice.start) else {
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

fn audition_clip(project: &Project, track: TrackId, start: u64) -> Option<&Clip> {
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
) -> Option<(usize, &'a Clip)> {
    let index = track_index(project, track)?;
    let clip = clip_at(project.tracks().get(index)?, start)?;
    (clip.source_offset == original.source_offset
        && clip
            .audio
            .as_ref()?
            .shares_pcm_with(original.audio.as_ref()?))
    .then_some((index, clip))
}

fn clip_at(track: &Track, start: u64) -> Option<&Clip> {
    let index = track
        .clips
        .binary_search_by_key(&start, |clip| clip.start)
        .ok()?;
    track.clips.get(index)
}

#[cfg(test)]
mod tests;
