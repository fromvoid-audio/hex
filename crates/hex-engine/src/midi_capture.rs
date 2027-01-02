//! Accepted monitor-note observations, not output-delivery or project-edit authority.
//!
//! Control prepares bounded storage with the keyboard root. Callback Arm binds its
//! exact scalar input/output identities and a nonlooping Arrangement interval. The
//! runtime stages actual accepted transitions across every render subspan; only the
//! successful whole Session transaction exposes them. The audio owner must still
//! validate transport/source identity and successful host delivery before recording.
pub mod replay;

use crate::{
    Invalid,
    live_keyboard_runtime::{LiveNoteActivation, MidiKeyActivation},
};
use hex_project::{ClipId, DeviceId, TrackId};

/// At most 256 accepted onsets, their 256 releases, and 64 preexisting releases.
pub const MAX_ACCEPTED_MIDI_NOTES_PER_RENDER: usize = 576;

/// Sentinel upper bound for open-ended auto-created or extending MIDI captures.
/// Leaves ample headroom for latency addition without overflowing `u64`.
pub const OPEN_ENDED_CAPTURE_END_FRAME: u64 = u64::MAX / 2;

/// Advance `(content_frame, loop_pass)` forward by `delta` frames under an optional
/// enabled Arrangement loop region `(loop_start, loop_end)`.
pub fn advance_midi_capture_clock(
    content_frame: u64,
    loop_pass: u64,
    delta: u64,
    loop_region: Option<(u64, u64)>,
) -> Option<(u64, u64)> {
    let Some((loop_start, loop_end)) = loop_region else {
        return Some((content_frame.checked_add(delta)?, loop_pass));
    };
    if loop_start >= loop_end || content_frame >= loop_end {
        return None;
    }
    let initial = loop_end - content_frame;
    if delta < initial {
        return Some((content_frame + delta, loop_pass));
    }
    let remaining = delta - initial;
    let width = loop_end - loop_start;
    let next_pass = loop_pass.checked_add(1)?.checked_add(remaining / width)?;
    Some((loop_start + remaining % width, next_pass))
}

/// Subtract fixed output latency from a delivered `(raw_frame, raw_loop_pass)` under
/// an optional enabled Arrangement loop region. Pre-roll before `first_frame` on the
/// initial pass clamps to `first_frame`; wrapped passes step cleanly backward across
/// prior loop passes.
pub fn compensate_midi_capture_frame(
    raw_frame: u64,
    raw_loop_pass: u64,
    latency_frames: u64,
    first_frame: u64,
    loop_region: Option<(u64, u64)>,
) -> Option<(u64, u64)> {
    if loop_region.is_some_and(|(_, end)| raw_frame >= end) {
        return None;
    }
    compensate_delivered_frame(
        raw_frame,
        raw_loop_pass,
        latency_frames,
        first_frame,
        loop_region,
    )
}

// Unlike the active-loop entry point, a verified delivery can have run on
// past the last enabled loop end. Its earlier wraps still count for latency.
fn compensate_delivered_frame(
    raw_frame: u64,
    raw_loop_pass: u64,
    latency_frames: u64,
    first_frame: u64,
    loop_region: Option<(u64, u64)>,
) -> Option<(u64, u64)> {
    let Some((loop_start, loop_end)) = loop_region else {
        return Some((
            raw_frame.saturating_sub(latency_frames).max(first_frame),
            raw_loop_pass,
        ));
    };
    if loop_start >= loop_end {
        return None;
    }
    if raw_loop_pass == 0 || raw_frame < loop_start {
        return Some((raw_frame.saturating_sub(latency_frames).max(first_frame), 0));
    }
    let into_pass = raw_frame - loop_start;
    if latency_frames <= into_pass {
        return Some((raw_frame - latency_frames, raw_loop_pass));
    }
    let back = latency_frames - into_pass;
    let width = loop_end - loop_start;
    let wraps = (back - 1) / width + 1;
    if wraps <= raw_loop_pass {
        let audible_pass = raw_loop_pass - wraps;
        let rem = back % width;
        let audible_frame = if rem == 0 { loop_start } else { loop_end - rem };
        let clamped = if audible_pass == 0 {
            audible_frame.max(first_frame)
        } else {
            audible_frame
        };
        Some((clamped, audible_pass))
    } else {
        let consumed = raw_loop_pass.checked_mul(width)?;
        let before_loop_start = back.saturating_sub(consumed);
        Some((
            loop_start
                .saturating_sub(before_loop_start)
                .max(first_frame),
            0,
        ))
    }
}

/// Linear takes use a u16 author-order index and stream delivered events to
/// the editor. They do not occupy a fixed-size Console playback bank.
pub const MAX_ARRANGEMENT_NOTES: usize = u16::MAX as usize;

/// Which playback route owns the armed MIDI take.
///
/// Arrangement capture uses the Arrangement content-frame clock. Console
/// capture binds to one active Session MIDI clip incarnation (`clip`,
/// `origin`, and `clock_anchor`) and uses the monotonic performance-frame
/// clock rather than Arrangement frame coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiCaptureRoute {
    Arrangement,
    SessionMidi {
        clip: ClipId,
        origin: crate::SessionMidiOrigin,
        clock_anchor: Option<crate::SessionClockAnchor>,
    },
    /// An open-ended take for an empty Console cell. It owns no clip yet, so
    /// neither the track's playback nor the Arrangement loop can end it.
    SessionCell {
        clock_anchor: Option<crate::SessionClockAnchor>,
    },
}

impl MidiCaptureRoute {
    pub const fn note_limit(self) -> usize {
        match self {
            Self::Arrangement => MAX_ARRANGEMENT_NOTES,
            Self::SessionMidi { .. } | Self::SessionCell { .. } => replay::MAX_GATES,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiCaptureBinding {
    pub take_id: u64,
    pub track: TrackId,
    pub device: DeviceId,
    pub sample_rate: u32,
    pub output_epoch: u64,
    pub keys: MidiKeyActivation,
    pub hardware: Option<LiveNoteActivation>,
    pub first_frame: u64,
    pub end_frame: u64,
    /// Enabled Arrangement loop interval `(start_frame, end_frame)`, if any.
    /// Must be `None` for both Console routes.
    pub loop_region: Option<(u64, u64)>,
    pub route: MidiCaptureRoute,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiCaptureClock {
    pub content_frame: u64,
    pub performance_frame: u64,
    pub loop_pass: u64,
}
/// Delivery for a take that can toggle one fixed Arrangement loop. A disabled
/// pass runs linearly. Once it crosses the end, re-enabling cannot seek back,
/// so the most recent confirmed boundary and the one wrap range suffice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiCaptureTimeline {
    anchor: MidiCaptureClock,
    region: Option<(u64, u64)>,
    enabled: bool,
}

impl MidiCaptureTimeline {
    pub fn new(anchor: MidiCaptureClock, region: Option<(u64, u64)>) -> Option<Self> {
        if region.is_some_and(|(start, end)| start >= end || anchor.content_frame >= end) {
            return None;
        }
        Some(Self {
            anchor,
            region,
            enabled: region.is_some(),
        })
    }

    pub fn anchor(self) -> MidiCaptureClock {
        self.anchor
    }

    /// Retained even after loop-off for releases belonging to previous passes.
    pub fn wrap_range(self) -> Option<(u64, u64)> {
        self.region
    }

    pub fn active_region(self) -> Option<(u64, u64)> {
        self.region
            .filter(|&(_, end)| self.enabled && self.anchor.content_frame < end)
    }

    /// An open-ended track take can wrap before its original punch-in.
    /// Explicit clip takes always keep the bounds they were armed with.
    pub fn capture_start(self, first: u64, end: u64) -> u64 {
        if end == OPEN_ENDED_CAPTURE_END_FRAME {
            self.wrap_range()
                .map_or(first, |(start, _)| first.min(start))
        } else {
            first
        }
    }

    pub fn clock_at(self, performance_frame: u64) -> Option<MidiCaptureClock> {
        let (content_frame, loop_pass) = advance_midi_capture_clock(
            self.anchor.content_frame,
            self.anchor.loop_pass,
            performance_frame.checked_sub(self.anchor.performance_frame)?,
            self.active_region(),
        )?;
        Some(MidiCaptureClock {
            content_frame,
            performance_frame,
            loop_pass,
        })
    }

    pub fn audible_at(
        self,
        performance_frame: u64,
        latency_frames: u64,
        first_frame: u64,
    ) -> Option<(u64, u64)> {
        let raw = self.clock_at(performance_frame)?;
        compensate_delivered_frame(
            raw.content_frame,
            raw.loop_pass,
            latency_frames,
            first_frame,
            self.region,
        )
    }

    /// Only a switch at the boundary predicted by the previous setting is valid.
    pub fn with_loop_at(self, clock: MidiCaptureClock, region: Option<(u64, u64)>) -> Option<Self> {
        if self.clock_at(clock.performance_frame)? != clock
            || region.is_some_and(|(start, end)| {
                start >= end || self.region.is_some_and(|old| old != (start, end))
            })
        {
            return None;
        }
        Some(Self {
            anchor: clock,
            region: region.or(self.region),
            enabled: region.is_some(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiCaptureSource {
    Computer {
        activation: MidiKeyActivation,
        key: u8,
        press_token: u64,
    },
    Hardware {
        activation: LiveNoteActivation,
        channel: u8,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiCaptureEvent {
    On {
        pitch: u8,
        velocity: u8,
    },
    Off,
    /// Per-note pitch offset in cents (`-4800..=4800`) bound to an active note occurrence.
    PitchBend {
        cents: i16,
    },
    /// Per-note timbre / slide (`0..=127`) bound to an active note occurrence.
    Timbre {
        value: u8,
    },
    /// Per-note polyphonic pressure (`0..=127`) bound to an active note occurrence.
    Pressure {
        value: u8,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcceptedMidiNote {
    pub source: MidiCaptureSource,
    pub occurrence_id: u64,
    pub performance_frame: u64,
    pub event: MidiCaptureEvent,
}
/// Why an armed observation stream ended. It does not describe host delivery,
/// whose source/transport/output checks remain owned by hex-audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiCaptureFault {
    InputChanged,
    RouteChanged,
    RenderFailed,
    Capacity,
    Clock,
}
/// Borrowed committed render evidence. It expires at the next render attempt,
/// including an empty or failed attempt, and says nothing about physical output.
#[derive(Clone, Copy, Debug)]
pub struct MidiCaptureRender<'a> {
    pub binding: MidiCaptureBinding,
    pub clock: MidiCaptureClock,
    pub frames: usize,
    pub events: &'a [AcceptedMidiNote],
}
pub(crate) struct CaptureStorage {
    pub(crate) replay: crate::live_keyboard_runtime::ReplayFrame,
    pub(crate) key_batch: Option<crate::live_keyboard_runtime::ordered_keys::KeyBatch>,
    pub(crate) keys_consumed: usize,
    pub(crate) next_keys: bool,
    pub(crate) scratch_next_keys: bool,
    pub(crate) binding: Option<MidiCaptureBinding>,
    // The device receipt must still match the original target after a loop
    // switch. Only route validation follows the new graph's clock anchor.
    pub(crate) route_anchor: Option<crate::SessionClockAnchor>,
    pub(crate) active: bool,
    pub(crate) faulted: Option<MidiCaptureFault>,
    pub(crate) route: usize,
    pub(crate) first_occurrence: u64,
    pub(crate) latency_frames: u64,
    clock: MidiCaptureClock,
    frames: usize,
    events: [AcceptedMidiNote; MAX_ACCEPTED_MIDI_NOTES_PER_RENDER],
    len: usize,
    valid: bool,
    /// The host joins consecutive renders into one delivered quantum.
    joined: bool,
}
impl Default for CaptureStorage {
    fn default() -> Self {
        // IDs are scalar placeholders only until a validated Arm installs a binding.
        let empty = AcceptedMidiNote {
            source: MidiCaptureSource::Computer {
                activation: MidiKeyActivation::placeholder(),
                key: 0,
                press_token: 0,
            },
            occurrence_id: 0,
            performance_frame: 0,
            event: MidiCaptureEvent::Off,
        };
        Self {
            replay: Default::default(),
            key_batch: None,
            keys_consumed: 0,
            next_keys: false,
            scratch_next_keys: false,
            binding: None,
            route_anchor: None,
            active: false,
            faulted: None,
            route: 0,
            first_occurrence: 0,
            latency_frames: 0,
            clock: MidiCaptureClock {
                content_frame: 0,
                performance_frame: 0,
                loop_pass: 0,
            },
            frames: 0,
            events: [empty; MAX_ACCEPTED_MIDI_NOTES_PER_RENDER],
            len: 0,
            valid: false,
            joined: false,
        }
    }
}
impl CaptureStorage {
    pub(crate) fn bind(&mut self, binding: MidiCaptureBinding) {
        self.route_anchor = match binding.route {
            MidiCaptureRoute::SessionMidi { clock_anchor, .. } => clock_anchor,
            _ => None,
        };
        self.binding = Some(binding);
    }

    pub(crate) fn route_binding(&self) -> Option<MidiCaptureBinding> {
        let mut binding = self.binding?;
        if let MidiCaptureRoute::SessionMidi { clock_anchor, .. } = &mut binding.route {
            *clock_anchor = self.route_anchor;
        }
        Some(binding)
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active && self.faulted.is_none()
    }
    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
        self.len = 0;
    }
    /// Start one host quantum that may take several renders, or none while
    /// streamed audio waits for its pages.
    pub(crate) fn begin_quantum(&mut self) {
        self.invalidate();
        self.frames = 0;
        self.joined = true;
    }
    /// Hide the previous render's batch, but keep the earlier part of a joined
    /// quantum: its notes have not been delivered yet.
    pub(crate) fn begin_render(&mut self) {
        if !self.joined || self.frames == 0 {
            self.invalidate();
        }
    }
    pub(crate) fn fail(&mut self, fault: MidiCaptureFault) {
        self.invalidate();
        self.faulted = Some(fault);
        self.active = false;
    }
    pub(crate) fn begin(
        &mut self,
        content: u64,
        performance: u64,
        loop_pass: u64,
        frames: usize,
    ) -> Result<(), Invalid> {
        self.begin_render();
        if !self.is_active() {
            return Ok(());
        }
        let binding = self
            .binding
            .ok_or(Invalid("midi capture binding is unavailable"))?;
        let count =
            u64::try_from(frames).map_err(|_| Invalid("midi capture frame count is invalid"))?;
        performance
            .checked_add(count)
            .ok_or(Invalid("midi capture performance clock exhausted"))?;
        let delivered_frames = if let Some((loop_start, loop_end)) = binding.loop_region {
            if loop_start >= loop_end || content >= loop_end {
                self.fail(MidiCaptureFault::Clock);
                return Err(Invalid("midi capture position left its loop region"));
            }
            advance_midi_capture_clock(content, loop_pass, count, Some((loop_start, loop_end)))
                .ok_or(Invalid("midi capture loop pass exhausted"))?;
            frames
        } else {
            let end = binding
                .end_frame
                .checked_add(self.latency_frames)
                .ok_or(Invalid("midi capture latency exceeds frame range"))?;
            if self.joined && self.frames > 0 && content >= end {
                // The take already reached its end earlier in this quantum.
                return Ok(());
            }
            // Loop-off can leave a track take on a later pass before its
            // original punch-in. Delivery still validates the exact clock.
            let wrapped_track = loop_pass > 0 && binding.end_frame == OPEN_ENDED_CAPTURE_END_FRAME;
            if (content < binding.first_frame && !wrapped_track) || content >= end {
                self.fail(MidiCaptureFault::Clock);
                return Err(Invalid("midi capture position left its clip"));
            }
            frames.min(usize::try_from(end - content).unwrap_or(usize::MAX))
        };
        let clock = MidiCaptureClock {
            content_frame: content,
            performance_frame: performance,
            loop_pass,
        };
        if self.joined && self.frames > 0 {
            if self.clock_after(self.frames, binding) != Some(clock) {
                self.fail(MidiCaptureFault::Clock);
                return Err(Invalid("midi capture quantum is not continuous"));
            }
            self.valid = false;
            self.frames += delivered_frames;
        } else {
            self.clock = clock;
            self.frames = delivered_frames;
        }
        Ok(())
    }
    fn clock_after(&self, frames: usize, binding: MidiCaptureBinding) -> Option<MidiCaptureClock> {
        let frames = u64::try_from(frames).ok()?;
        let (content_frame, loop_pass) = advance_midi_capture_clock(
            self.clock.content_frame,
            self.clock.loop_pass,
            frames,
            binding.loop_region,
        )?;
        Some(MidiCaptureClock {
            content_frame,
            performance_frame: self.clock.performance_frame.checked_add(frames)?,
            loop_pass,
        })
    }
    pub(crate) fn push(&mut self, event: AcceptedMidiNote) -> Result<(), Invalid> {
        if !self.is_active() {
            return Ok(());
        }
        let Some(offset) = event
            .performance_frame
            .checked_sub(self.clock.performance_frame)
        else {
            self.fail(MidiCaptureFault::Clock);
            return Err(Invalid("midi capture clock moved backwards"));
        };
        if offset >= self.frames as u64 {
            return Ok(());
        }
        let Some(slot) = self.events.get_mut(self.len) else {
            self.fail(MidiCaptureFault::Capacity);
            return Err(Invalid("midi capture event capacity exceeded"));
        };
        *slot = event;
        self.len += 1;
        Ok(())
    }
    pub(crate) fn seal(&mut self) {
        if !self.is_active() {
            return;
        }
        self.valid = true;
    }
    pub(crate) fn render(&self, take_id: u64) -> Result<Option<MidiCaptureRender<'_>>, Invalid> {
        let Some(binding) = self.binding.filter(|binding| binding.take_id == take_id) else {
            return Ok(None);
        };
        if self.faulted.is_some() {
            return Err(Invalid("midi capture was interrupted"));
        }
        Ok(self.valid.then_some(MidiCaptureRender {
            binding,
            clock: self.clock,
            frames: self.frames,
            events: &self.events[..self.len],
        }))
    }
}
