//! Detached mutable instrument release-tail owners and captured return sends.

use super::{MutableInstrumentTrackRuntime, output_trim};
use hex_project::TrackId;

/// A moved mutable instrument owner and its captured route identity. Tail
/// owners remain allocated in their graph until control-side retirement.
pub(crate) struct MutableInstrumentTail {
    pub(crate) track_id: TrackId,
    pub(crate) runtime: MutableInstrumentTrackRuntime,
    pub(crate) sends: DetachedSourceSends,
    power_off: Option<PowerOffFade>,
}

pub(crate) struct PowerOffFade {
    frames: u32,
    remaining: u32,
    scratch: u32,
    receiver_gain: Option<f32>,
}

impl MutableInstrumentTail {
    pub(crate) fn new(
        track_id: TrackId,
        mut runtime: MutableInstrumentTrackRuntime,
        sends: DetachedSourceSends,
        power_off_rate: Option<u32>,
    ) -> Self {
        let power_off = power_off_rate.map(|rate| {
            // Keep already-applied expression inside the kernel. This tail
            // no longer accepts new controller events.
            runtime.expression = None;
            let frames = rate.div_ceil(200).max(1);
            PowerOffFade {
                frames,
                remaining: frames,
                scratch: frames,
                receiver_gain: None,
            }
        });
        Self {
            track_id,
            runtime,
            sends,
            power_off,
        }
    }

    pub(crate) fn with_power_off_receiver(mut self, gain: f32) -> Self {
        if let Some(fade) = &mut self.power_off {
            fade.receiver_gain = Some(gain);
        }
        self
    }

    pub(crate) fn powers_off_through_receiver(&self) -> bool {
        self.power_off
            .as_ref()
            .is_some_and(|fade| fade.receiver_gain.is_some())
    }

    pub(crate) fn is_powering_off(&self) -> bool {
        self.power_off.is_some()
    }

    pub(crate) fn committed_is_quiescent(&self) -> bool {
        self.power_expired() || self.runtime.committed_is_quiescent()
    }

    pub(crate) fn speculative_is_quiescent(&self) -> bool {
        self.power_off
            .as_ref()
            .is_some_and(|fade| fade.scratch == 0)
            || self.runtime.speculative_is_quiescent()
    }

    fn power_expired(&self) -> bool {
        self.power_off
            .as_ref()
            .is_some_and(|fade| fade.remaining == 0)
    }

    pub(crate) fn begin_block(&mut self) {
        if self.power_expired() {
            return;
        }
        self.runtime.begin_block();
        if let Some(fade) = &mut self.power_off {
            fade.scratch = fade.remaining;
        }
    }

    pub(crate) fn commit_block(&mut self) {
        if self.power_expired() {
            return;
        }
        self.runtime.commit_block();
        if let Some(fade) = &mut self.power_off {
            fade.remaining = fade.scratch;
        }
    }

    pub(crate) fn rollback_block(&mut self) {
        if self.power_expired() {
            return;
        }
        self.runtime.rollback_block();
        if let Some(fade) = &mut self.power_off {
            fade.scratch = fade.remaining;
        }
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(fade) = &mut self.power_off {
            fade.remaining = 0;
            fade.scratch = 0;
        } else {
            self.runtime.reset();
        }
    }

    /// Render only the departing instrument's contribution. A block that
    /// straddles the deadline processes no samples beyond it.
    pub(crate) fn render_source<E>(
        &mut self,
        output: &mut [[f32; 2]],
        over_budget: E,
        render: impl FnOnce(&mut MutableInstrumentTrackRuntime, &mut [[f32; 2]]) -> Result<(), E>,
    ) -> Result<(), E> {
        let Some(fade) = &mut self.power_off else {
            return render(&mut self.runtime, output);
        };
        let width = output.len().min(fade.scratch as usize);
        if width == 0 {
            return Ok(());
        }
        output_trim::render_contribution(
            &mut output[..width],
            |offset| {
                let fade_gain = (fade.scratch - offset as u32) as f32 / fade.frames as f32;
                fade_gain * fade.receiver_gain.unwrap_or(1.0)
            },
            over_budget,
            |contribution| render(&mut self.runtime, contribution),
        )?;
        fade.scratch -= width as u32;
        Ok(())
    }
}

/// Post-fader Return destinations for one detached source release. Stable
/// Return IDs survive unrelated graph reordering. The fixed array carries no
/// callback resource or additional processor owner.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DetachedSourceSends(
    [Option<(hex_project::ReturnId, f32)>; hex_project::MAX_RETURN_TRACKS],
);

impl DetachedSourceSends {
    pub(crate) fn from_track(track: &crate::Track, returns: &[crate::ReturnBus]) -> Option<Self> {
        let mut result = Self::default();
        if track.sends().len() > result.0.len() {
            return None;
        }
        for (destination, send) in result.0.iter_mut().zip(track.sends()) {
            *destination = Some((returns.get(send.return_index)?.id, send.gain));
        }
        Some(result)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (hex_project::ReturnId, f32)> + '_ {
        self.0.iter().copied().map_while(std::convert::identity)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }
}
