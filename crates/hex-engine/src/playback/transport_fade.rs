//! Declicked transport stops and resumes for `Playback`.
//!
//! A declicked Pause or Stop does not cut the output at its command frame.
//! The transport keeps rendering for `F = max(1, round(rate * 128 / 48000))`
//! frames (about 2.7 ms) under a linear ramp to zero, and the command applies
//! only at that boundary. The reported pause position is therefore the
//! command frame plus `F`, the audible end. Stop keeps its reset to frame
//! zero; its audible end is reported only by the completed fade outcome
//! (`TransportFadeCompletion`), never as the transport position. The paused
//! or stopped output that follows (release tails, monitoring) ramps back in
//! over `F` frames. Starting or resuming inside an Arrangement audio clip
//! uses a separate 1 ms ramp and preserves clip and loop onsets.
//!
//! A declicked Seek (transport or Session) or PlayFrom while playing fades out
//! at the old position, applies the original action at the fade end and ramps
//! in over `F` frames at the target. The reported position runs on from the command frame through
//! the fade and is the seek target from the fade end onward; the completion
//! reports the old position's audible end.
//!
//! The owner splits a render block at the fade end so the result does not
//! depend on block size. Any other action, including a direct immediate one,
//! completes a pending fade first. `apply_priority_stop` cuts the graph immediately.
//!
//! Gain is applied to the project mix before monitor-only metronome and tuning
//! audition audio. Device and project-output taps observe the pre-fade signal.
//! The state is a few integers: no allocation, locking or ownership transfer.

use crate::{Frame, PlaybackAction, PlaybackActionRejection, PlaybackCommand, PlaybackStartFade};

/// Reference ramp length at 48 kHz.
const REFERENCE_FADE_FRAMES: u64 = 128;
const REFERENCE_RATE: u64 = 48_000;

/// Rate-scaled declick length: `round(rate * 128 / 48000)`, at least one frame.
pub(crate) fn fade_frames(rate: u32) -> u32 {
    let scaled = (u64::from(rate) * REFERENCE_FADE_FRAMES + REFERENCE_RATE / 2) / REFERENCE_RATE;
    u32::try_from(scaled.max(1)).unwrap_or(u32::MAX)
}

/// One millisecond, rounded to the closest frame.
pub(crate) fn audition_frames(rate: u32) -> u32 {
    ((rate.saturating_add(500)) / 1000).max(1)
}

/// Pause/Stop actions whose audible cut is replaced by a fade.
pub(crate) fn fades_out(action: PlaybackAction) -> bool {
    matches!(
        action,
        PlaybackAction::Transport(PlaybackCommand::Pause | PlaybackCommand::Stop)
            | PlaybackAction::Session(
                crate::SessionPlaybackCommand::Pause | crate::SessionPlaybackCommand::Stop
            )
    )
}

/// Discontinuities that fade out, jump and ramp back in while playing.
pub(crate) fn seeks(action: PlaybackAction) -> bool {
    matches!(
        action,
        PlaybackAction::Transport(
            PlaybackCommand::Seek(_)
                | PlaybackCommand::PlayFrom(_)
                | PlaybackCommand::PlayFromWithNoteChase { .. }
        ) | PlaybackAction::Session(crate::SessionPlaybackCommand::Seek(_))
    )
}

/// Pause actions, whose paused output ramps back in after the fade.
pub(crate) fn pauses(action: PlaybackAction) -> bool {
    matches!(
        action,
        PlaybackAction::Transport(PlaybackCommand::Pause)
            | PlaybackAction::Session(crate::SessionPlaybackCommand::Pause)
    )
}

/// Fade policy for a Play action starting from rest.
pub(crate) fn start_fade(action: PlaybackAction) -> Option<PlaybackStartFade> {
    match action {
        PlaybackAction::Transport(PlaybackCommand::Play | PlaybackCommand::PlayFrom(_))
        | PlaybackAction::Session(crate::SessionPlaybackCommand::Play) => {
            Some(PlaybackStartFade::Audition)
        }
        PlaybackAction::Transport(PlaybackCommand::PlayFromWithNoteChase { fade, .. }) => {
            Some(fade)
        }
        _ => None,
    }
}

/// Compact deferred action; `Playback` is moved by value through publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Pause,
    Stop,
    SessionPause,
    SessionStop,
    Seek(u64),
    SessionSeek(u64),
    PlayFrom(u64),
    PlayFromWithNoteChase {
        frame: u64,
        note_chase: super::NoteChase,
        fade: PlaybackStartFade,
    },
}

impl Pending {
    const fn from_action(action: PlaybackAction) -> Option<Self> {
        match action {
            PlaybackAction::Transport(PlaybackCommand::Pause) => Some(Self::Pause),
            PlaybackAction::Transport(PlaybackCommand::Stop) => Some(Self::Stop),
            PlaybackAction::Session(crate::SessionPlaybackCommand::Pause) => {
                Some(Self::SessionPause)
            }
            PlaybackAction::Session(crate::SessionPlaybackCommand::Stop) => Some(Self::SessionStop),
            PlaybackAction::Transport(PlaybackCommand::Seek(frame)) => Some(Self::Seek(frame)),
            PlaybackAction::Session(crate::SessionPlaybackCommand::Seek(frame)) => {
                Some(Self::SessionSeek(frame))
            }
            PlaybackAction::Transport(PlaybackCommand::PlayFrom(frame)) => {
                Some(Self::PlayFrom(frame))
            }
            PlaybackAction::Transport(PlaybackCommand::PlayFromWithNoteChase {
                frame,
                note_chase,
                fade,
            }) => Some(Self::PlayFromWithNoteChase {
                frame,
                note_chase,
                fade,
            }),
            _ => None,
        }
    }

    const fn action(self) -> PlaybackAction {
        match self {
            Self::Pause => PlaybackAction::Transport(PlaybackCommand::Pause),
            Self::Stop => PlaybackAction::Transport(PlaybackCommand::Stop),
            Self::SessionPause => PlaybackAction::Session(crate::SessionPlaybackCommand::Pause),
            Self::SessionStop => PlaybackAction::Session(crate::SessionPlaybackCommand::Stop),
            Self::Seek(frame) => PlaybackAction::Transport(PlaybackCommand::Seek(frame)),
            Self::SessionSeek(frame) => {
                PlaybackAction::Session(crate::SessionPlaybackCommand::Seek(frame))
            }
            Self::PlayFrom(frame) => PlaybackAction::Transport(PlaybackCommand::PlayFrom(frame)),
            Self::PlayFromWithNoteChase {
                frame,
                note_chase,
                fade,
            } => PlaybackAction::Transport(PlaybackCommand::PlayFromWithNoteChase {
                frame,
                note_chase,
                fade,
            }),
        }
    }
}

/// Outcome of a deferred Pause/Stop applied at its fade end, or completed
/// early by a later action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransportFadeCompletion {
    /// The deferred Pause/Stop that was applied.
    pub action: PlaybackAction,
    /// Transport frame at which the fade ended: the command frame plus `F`,
    /// or earlier when another action completed the fade first. After Stop
    /// this differs from the reset transport position.
    pub audible_end_frame: u64,
    /// False when the action was refused at the fade end and Playback fell
    /// back to Stop (see `take_transport_fade_failure`).
    pub applied: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceInsertCut {
    FadingOut(u32),
    Held,
    FadingIn(u32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TransportFade {
    /// The deferred Pause/Stop, applied once `out_elapsed` reaches `F`.
    pending: Option<Pending>,
    out_elapsed: u32,
    /// Frames left in the ramp up from silence.
    in_left: u32,
    audition_in_total: Option<u32>,
    /// A deferred action that could not apply at its fade end.
    failure: Option<PlaybackActionRejection>,
    /// The latest completed deferred action, until taken.
    completion: Option<TransportFadeCompletion>,
    device_insert_cut: Option<DeviceInsertCut>,
    last_mix: Option<Frame>,
    bridge: Option<EditBridge>,
    joins: [Option<TailJoin>; crate::session_playback::TailCuts::CAPACITY],
}

/// Smooths the step where a cut effect tail stops being heard. The offset at
/// that frame fades out on top of the untouched new mix.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TailJoin {
    delay: u32,
    offset: Option<Frame>,
    left: u32,
    total: u32,
}

impl TailJoin {
    /// Returns false once the join is complete.
    fn apply(&mut self, mut previous: Frame, output: &mut [Frame]) -> bool {
        let skipped = output.len().min(self.delay as usize);
        self.delay -= skipped as u32;
        if skipped != 0 {
            previous = output[skipped - 1];
        }
        for frame in output[skipped..].iter_mut().take(self.left as usize) {
            let offset = *self
                .offset
                .get_or_insert([previous[0] - frame[0], previous[1] - frame[1]]);
            let weight = self.left as f32 / self.total as f32;
            self.left -= 1;
            frame[0] += offset[0] * weight;
            frame[1] += offset[1] * weight;
        }
        self.left != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct EditBridge {
    from: Frame,
    left: u32,
    total: u32,
}

impl TransportFade {
    /// An edited gate can require a new oscillator at the current cursor.
    /// Bridge the old endpoint for one millisecond without delaying the new
    /// graph or rendering the retired one. Work before transport gain so a
    /// concurrent stop still fades to zero and monitor sounds stay separate.
    pub(crate) fn begin_bridge(&mut self, frames: u32) {
        self.bridge = self.last_mix.map(|from| EditBridge {
            from,
            left: frames,
            total: frames,
        });
    }

    /// Keep the last heard sample and unfinished joins across a publication
    /// that leaves the transport ramps with the predecessor.
    pub(crate) fn continue_mix_from(&mut self, previous: &Self) {
        self.last_mix = previous.last_mix;
        self.joins = previous.joins;
    }

    /// Fade the step left by each cut tail when it reaches the output.
    pub(crate) fn join_cut_tails(&mut self, cuts: crate::session_playback::TailCuts, frames: u32) {
        for delay in cuts.delays() {
            if let Some(free) = self.joins.iter_mut().find(|slot| slot.is_none()) {
                *free = Some(TailJoin {
                    delay,
                    offset: None,
                    left: frames,
                    total: frames,
                });
            }
        }
    }

    fn smooth_bridge(&mut self, output: &mut [Frame]) {
        if let Some(bridge) = &mut self.bridge {
            for frame in output.iter_mut().take(bridge.left as usize) {
                bridge.left -= 1;
                let weight = bridge.left as f32 / bridge.total as f32;
                for (sample, from) in frame.iter_mut().zip(bridge.from) {
                    *sample = from * weight + *sample * (1.0 - weight);
                }
            }
            if bridge.left == 0 {
                self.bridge = None;
            }
        }
        for slot in &mut self.joins {
            if let Some(join) = slot
                && !join.apply(self.last_mix.unwrap_or_default(), output)
            {
                *slot = None;
            }
        }
        if let Some(&last) = output.last() {
            self.last_mix = Some(last);
        }
    }

    pub(crate) fn pending(&self) -> Option<PlaybackAction> {
        self.pending.map(Pending::action)
    }

    /// Defer a Pause/Stop (`fades_out`) or Seek (`seeks`); any other action
    /// defers nothing.
    pub(crate) fn begin_out(&mut self, action: PlaybackAction) {
        self.pending = Pending::from_action(action);
        self.out_elapsed = 0;
    }

    pub(crate) fn begin_in(&mut self, frames: u32) {
        self.in_left = frames;
        self.audition_in_total = None;
    }

    pub(crate) fn begin_audition_in(&mut self, frames: u32) {
        self.in_left = frames;
        self.audition_in_total = Some(frames);
    }

    pub(crate) fn begin_device_insert_cut(&mut self) -> bool {
        if self.pending.is_some() || self.in_left != 0 || self.device_insert_cut.is_some() {
            return false;
        }
        self.device_insert_cut = Some(DeviceInsertCut::FadingOut(0));
        true
    }

    pub(crate) fn device_insert_held(&self) -> bool {
        self.device_insert_cut == Some(DeviceInsertCut::Held)
    }

    pub(crate) fn device_insert_cut_pending(&self) -> bool {
        matches!(
            self.device_insert_cut,
            Some(DeviceInsertCut::FadingOut(_) | DeviceInsertCut::Held)
        )
    }

    /// Release the hold, or reverse an incomplete fade from its current gain.
    pub(crate) fn release_device_insert_cut(&mut self, frames: u32) -> bool {
        let (remaining, held) = match self.device_insert_cut {
            Some(DeviceInsertCut::FadingOut(elapsed)) => (elapsed, false),
            Some(DeviceInsertCut::Held) => (frames, true),
            _ => return false,
        };
        self.device_insert_cut = (remaining != 0).then_some(DeviceInsertCut::FadingIn(remaining));
        held
    }

    /// Attenuate the complete output, including anything mixed after the
    /// project signal. Returns true when the owner must freeze playback.
    pub(crate) fn apply_device_insert_cut(
        &mut self,
        output: &mut [Frame],
        frames: u32,
        click: &mut [f32],
    ) -> bool {
        match self.device_insert_cut {
            Some(DeviceInsertCut::FadingOut(mut elapsed)) => {
                for (i, [left, right]) in output.iter_mut().enumerate() {
                    elapsed = (elapsed + 1).min(frames);
                    let gain = (frames - elapsed) as f32 / frames as f32;
                    if let Some(sample) = click.get_mut(i) {
                        *sample *= gain;
                    }
                    *left *= gain;
                    *right *= gain;
                }
                if elapsed == frames {
                    self.device_insert_cut = Some(DeviceInsertCut::Held);
                    true
                } else {
                    self.device_insert_cut = Some(DeviceInsertCut::FadingOut(elapsed));
                    false
                }
            }
            Some(DeviceInsertCut::FadingIn(mut remaining)) => {
                for (i, [left, right]) in output.iter_mut().take(remaining as usize).enumerate() {
                    remaining -= 1;
                    let gain = (frames - remaining) as f32 / frames as f32;
                    if let Some(sample) = click.get_mut(i) {
                        *sample *= gain;
                    }
                    *left *= gain;
                    *right *= gain;
                }
                self.device_insert_cut =
                    (remaining != 0).then_some(DeviceInsertCut::FadingIn(remaining));
                false
            }
            _ => false,
        }
    }

    /// Remove the pending action; the caller applies it immediately.
    pub(crate) fn take_pending(&mut self) -> Option<PlaybackAction> {
        self.out_elapsed = 0;
        self.pending.take().map(Pending::action)
    }

    pub(crate) fn clear(&mut self) {
        *self = Self {
            failure: self.failure,
            completion: self.completion,
            ..Self::default()
        };
    }

    pub(crate) fn record_completion(&mut self, completion: TransportFadeCompletion) {
        self.completion = Some(completion);
    }

    pub(crate) fn take_completion(&mut self) -> Option<TransportFadeCompletion> {
        self.completion.take()
    }

    pub(crate) fn record_failure(&mut self, rejection: PlaybackActionRejection) {
        self.failure = Some(rejection);
    }

    pub(crate) fn take_failure(&mut self) -> Option<PlaybackActionRejection> {
        self.failure.take()
    }

    /// Frames to render before the next boundary at which state changes.
    pub(crate) fn part_len(&self, remaining: usize, frames: u32) -> usize {
        let elapsed = match self.device_insert_cut {
            Some(DeviceInsertCut::FadingOut(elapsed)) => Some(elapsed),
            _ => self.pending.map(|_| self.out_elapsed),
        };
        if let Some(elapsed) = elapsed {
            let left = frames.saturating_sub(elapsed).max(1);
            remaining.min(usize::try_from(left).unwrap_or(usize::MAX))
        } else {
            remaining
        }
    }

    /// Apply this part's gain and advance both ramps. Returns true when the
    /// pending action's fade has completed and it must now be applied.
    pub(crate) fn apply(&mut self, output: &mut [Frame], frames: u32) -> bool {
        self.smooth_bridge(output);
        if self.pending.is_none() && self.in_left == 0 {
            return false;
        }
        let total = frames.max(1);
        let scale = 1.0 / total as f32;
        let in_total = self.audition_in_total.unwrap_or(total).max(1);
        let in_scale = 1.0 / in_total as f32;
        for frame in output.iter_mut() {
            let mut gain = 1.0;
            if self.pending.is_some() {
                // The owner splits at the fade end; a longer part stays silent.
                self.out_elapsed = self.out_elapsed.saturating_add(1).min(total);
                gain *= (total - self.out_elapsed) as f32 * scale;
            }
            if self.in_left > 0 {
                gain *= (in_total.saturating_sub(self.in_left) + 1).min(in_total) as f32 * in_scale;
                self.in_left -= 1;
            }
            frame[0] *= gain;
            frame[1] *= gain;
        }
        self.pending.is_some() && self.out_elapsed >= total
    }
}

#[cfg(test)]
mod tests;
