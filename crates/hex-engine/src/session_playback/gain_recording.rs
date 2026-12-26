//! One audio-owned transient fader; this does not record or acknowledge delivery.
use super::*;
use crate::Invalid;

/// Maximum concurrent live mixer overrides (Touch, Latch, or Write) held inline
/// without heap allocation on the audio thread.
pub const MAX_CONCURRENT_MIXER_OVERRIDES: usize = 32;

/// Release behavior when an active live automation gesture ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LiveOverrideRelease {
    /// Touch semantics: smoothly rejoin the underlying curve on release.
    #[default]
    Rejoin,
    /// Latch/Write semantics: hold the last written value continuously until
    /// an explicit flush, stop, or mode switch.
    HoldLatch,
}

/// Track mixer control eligible for callback-timed live automation recording
/// without requiring per-track graph re-arming (`ArmGainRecording`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MixerRecordingControl {
    #[default]
    Gain,
    Balance,
    Mute,
    Send(u64),
}

impl MixerRecordingControl {
    pub fn validate_value(self, value: f32) -> Result<(), Invalid> {
        if !value.is_finite() {
            return Err(Invalid("mixer recording value must be finite"));
        }
        match self {
            Self::Gain | Self::Send(_) => {
                if !(0.0..=2.0).contains(&value) {
                    return Err(Invalid(
                        "mixer recording gain/send value must be within 0..2",
                    ));
                }
            }
            Self::Balance => {
                if !(-1.0..=1.0).contains(&value) {
                    return Err(Invalid(
                        "mixer recording balance value must be within -1..1",
                    ));
                }
            }
            Self::Mute => {
                if !(0.0..=1.0).contains(&value) {
                    return Err(Invalid("mixer recording mute value must be within 0..1"));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MixerRampMode {
    #[default]
    Read,
    Touch,
    Rejoin,
}

/// A scene morph covers `progress` of its way within the next `frames`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MorphStep {
    pub(super) progress: f32,
    pub(super) frames: u32,
}

impl MorphStep {
    pub(super) fn between(self, from: f32, to: f32) -> f32 {
        if self.progress >= 1.0 {
            to
        } else {
            from + (to - from) * self.progress
        }
    }
}

/// One inline Copy mixer override slot inside [`LiveMixerState`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct LiveMixerSlot {
    track: Option<TrackId>,
    control: MixerRecordingControl,
    desired: Option<f32>,
    release: LiveOverrideRelease,
    latched: bool,
    /// Set by a console scene, not by a gesture.
    recalled: bool,
    /// The way a scene morph has come, and where it started once known.
    morph: Option<MorphStep>,
    morph_from: Option<f32>,
    mode: MixerRampMode,
    current: f32,
    from: f32,
    target: f32,
    elapsed: u32,
    duration: u32,
}

impl Default for LiveMixerSlot {
    fn default() -> Self {
        Self {
            track: None,
            control: MixerRecordingControl::Gain,
            desired: None,
            release: LiveOverrideRelease::Rejoin,
            latched: false,
            recalled: false,
            morph: None,
            morph_from: None,
            mode: MixerRampMode::Read,
            current: 0.0,
            from: 0.0,
            target: 0.0,
            elapsed: 0,
            duration: 1,
        }
    }
}

impl LiveMixerSlot {
    fn is_active(&self) -> bool {
        self.track.is_some()
            && (self.desired.is_some() || !matches!(self.mode, MixerRampMode::Read))
    }

    fn matches(&self, track: TrackId, control: MixerRecordingControl) -> bool {
        self.is_active() && self.track == Some(track) && self.control == control
    }

    fn retarget(&mut self, target: f32, force: bool, rate: u32) {
        if force || self.target != target {
            self.from = self.current;
            self.target = target;
            self.elapsed = 0;
            // A morph arrives at each step in time to leave for the next.
            let ramp = rate.div_ceil(200);
            self.duration = self.morph.map_or(ramp, |step| step.frames).max(1);
        }
    }

    fn advance_value(&mut self, read: f32, prev_read: f32, rate: u32) -> Option<f32> {
        if matches!(self.mode, MixerRampMode::Read) && self.desired.is_none() {
            return None;
        }
        if self.control == MixerRecordingControl::Mute {
            return match self.desired {
                Some(target) => {
                    let snapped = if target >= 0.5 { 1.0 } else { 0.0 };
                    self.current = snapped;
                    self.from = snapped;
                    self.target = snapped;
                    self.elapsed = 1;
                    self.duration = 1;
                    self.mode = MixerRampMode::Touch;
                    Some(snapped)
                }
                None => {
                    *self = Self::default();
                    None
                }
            };
        }
        let desired = self.desired.map(|target| {
            let Some(step) = self.morph else {
                return target;
            };
            let heard = if matches!(self.mode, MixerRampMode::Read) {
                prev_read
            } else {
                self.current
            };
            step.between(*self.morph_from.get_or_insert(heard), target)
        });
        match (self.mode, desired) {
            (MixerRampMode::Read, None) => return None,
            (MixerRampMode::Read, Some(target)) => {
                self.current = prev_read;
                self.retarget(target, true, rate);
                self.mode = MixerRampMode::Touch;
            }
            (_, Some(target)) => {
                self.retarget(target, !matches!(self.mode, MixerRampMode::Touch), rate);
                self.mode = MixerRampMode::Touch;
            }
            (mode, None) => {
                if !matches!(mode, MixerRampMode::Rejoin) {
                    self.retarget(read, true, rate);
                    self.mode = MixerRampMode::Rejoin;
                } else {
                    // Track the live automation target while keeping `elapsed`
                    // monotonic so sloped curves finish rejoining in `duration`.
                    self.target = read;
                }
            }
        }
        self.elapsed = self.elapsed.saturating_add(1).min(self.duration);
        self.current = if self.elapsed == self.duration {
            self.target
        } else {
            (f64::from(self.from)
                + (f64::from(self.target) - f64::from(self.from)) * f64::from(self.elapsed)
                    / f64::from(self.duration)) as f32
        };
        let out = self.current;
        if matches!(self.mode, MixerRampMode::Rejoin) && self.elapsed == self.duration {
            *self = Self::default();
        }
        Some(out)
    }
}

/// Bounded inline Copy multi-slot live mixer override pool (`Gain`, `Balance`,
/// `Mute`, or `Return Send`) working across arbitrary tracks without heap
/// allocations or per-track `arm_gain_recording` preparation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LiveMixerState {
    slots: [LiveMixerSlot; MAX_CONCURRENT_MIXER_OVERRIDES],
}

impl Default for LiveMixerState {
    fn default() -> Self {
        Self {
            slots: [LiveMixerSlot::default(); MAX_CONCURRENT_MIXER_OVERRIDES],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LiveMixerValues {
    pub(super) gain: Option<f32>,
    pub(super) balance: Option<f32>,
    pub(super) muted: Option<bool>,
    sends: [(usize, f32); hex_project::MAX_RETURN_TRACKS],
    send_len: u8,
    extra_sends: [(usize, f32); hex_project::MAX_RETURN_TRACKS],
    extra_send_len: u8,
}

impl Default for LiveMixerValues {
    fn default() -> Self {
        Self {
            gain: None,
            balance: None,
            muted: None,
            sends: [(0, 0.0); hex_project::MAX_RETURN_TRACKS],
            send_len: 0,
            extra_sends: [(0, 0.0); hex_project::MAX_RETURN_TRACKS],
            extra_send_len: 0,
        }
    }
}

impl LiveMixerValues {
    pub(super) fn has_mix_override(self) -> bool {
        self.gain.is_some() || self.balance.is_some() || self.muted.is_some()
    }

    pub(super) fn has_extra_sends(&self) -> bool {
        self.extra_send_len > 0
    }

    pub(super) fn send_override(&self, send_index: usize) -> Option<f32> {
        self.sends[..usize::from(self.send_len)]
            .iter()
            .find_map(|&(idx, gain)| (idx == send_index).then_some(gain))
    }

    pub(super) fn extra_sends(&self) -> &[(usize, f32)] {
        &self.extra_sends[..usize::from(self.extra_send_len)]
    }

    fn push_send(&mut self, send_index: usize, gain: f32) {
        let len = usize::from(self.send_len);
        if len < self.sends.len() {
            self.sends[len] = (send_index, gain);
            self.send_len += 1;
        }
    }

    fn push_extra_send(&mut self, return_index: usize, gain: f32) {
        let len = usize::from(self.extra_send_len);
        if len < self.extra_sends.len() {
            self.extra_sends[len] = (return_index, gain);
            self.extra_send_len += 1;
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ExtraSendBatch {
    entries: [(usize, f32); hex_project::MAX_RETURN_TRACKS],
    len: u8,
}

impl ExtraSendBatch {
    pub(super) fn as_slice(&self) -> &[(usize, f32)] {
        &self.entries[..usize::from(self.len)]
    }
}

impl LiveMixerState {
    pub(super) fn affects_track(&self, track: TrackId) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.is_active() && slot.track == Some(track))
    }

    pub(super) fn affects_send(
        &self,
        track: TrackId,
        send_index: usize,
        return_buses: &[crate::track::ReturnBus],
        track_ref: &crate::Track,
    ) -> bool {
        self.slots.iter().any(|slot| {
            slot.is_active()
                && slot.track == Some(track)
                && matches!(
                    slot.control,
                    MixerRecordingControl::Send(ret_id)
                        if track_ref.send_index_for_return(return_buses, ret_id) == Some(send_index)
                )
        })
    }

    pub(super) fn has_pre_fader_extra_return_send(
        &self,
        track: TrackId,
        return_buses: &[crate::track::ReturnBus],
        track_ref: &crate::Track,
    ) -> bool {
        self.slots.iter().any(|slot| {
            slot.is_active()
                && slot.track == Some(track)
                && matches!(
                    slot.control,
                    MixerRecordingControl::Send(ret_id)
                        if track_ref.send_index_for_return(return_buses, ret_id).is_none()
                            && return_buses
                                .iter()
                                .any(|bus| bus.id.value() == ret_id && bus.pre_fader)
                )
        })
    }

    pub(super) fn has_extra_return_sends(
        &self,
        track: TrackId,
        return_buses: &[crate::track::ReturnBus],
        track_ref: &crate::Track,
    ) -> bool {
        self.slots.iter().any(|slot| {
            slot.is_active()
                && slot.track == Some(track)
                && matches!(
                    slot.control,
                    MixerRecordingControl::Send(ret_id)
                        if track_ref.send_index_for_return(return_buses, ret_id).is_none()
                            && return_buses.iter().any(|bus| bus.id.value() == ret_id)
                )
        })
    }

    pub(super) fn next_extra_sends_for_track(
        &mut self,
        track: TrackId,
        return_buses: &[crate::track::ReturnBus],
        track_ref: &crate::Track,
        rate: u32,
    ) -> ExtraSendBatch {
        let mut batch = ExtraSendBatch {
            entries: [(0, 0.0); hex_project::MAX_RETURN_TRACKS],
            len: 0,
        };
        for slot in &mut self.slots {
            if !slot.is_active() || slot.track != Some(track) {
                continue;
            }
            let MixerRecordingControl::Send(ret_id) = slot.control else {
                continue;
            };
            if track_ref
                .send_index_for_return(return_buses, ret_id)
                .is_some()
            {
                continue;
            }
            if let Some(return_index) = return_buses.iter().position(|bus| bus.id.value() == ret_id)
            {
                let gain = slot.advance_value(0.0, 0.0, rate).unwrap_or(0.0);
                let len = usize::from(batch.len);
                if len < batch.entries.len() {
                    batch.entries[len] = (return_index, gain);
                    batch.len += 1;
                }
            } else {
                *slot = LiveMixerSlot::default();
            }
        }
        batch
    }

    pub(super) fn is_active(&self) -> bool {
        self.slots.iter().any(LiveMixerSlot::is_active)
    }

    pub(super) fn active_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_active()).count()
    }

    pub(super) fn set_override(
        &mut self,
        track: TrackId,
        control: MixerRecordingControl,
        value: f32,
        release: LiveOverrideRelease,
    ) -> Result<(), Invalid> {
        if let Some(slot) = self
            .slots
            .iter_mut()
            .find(|slot| slot.matches(track, control))
        {
            slot.desired = Some(value);
            slot.release = release;
            slot.latched = false;
            slot.recalled = false;
            slot.morph = None;
            return Ok(());
        }
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| !slot.is_active())
            .ok_or(Invalid("concurrent mixer override capacity exceeded"))?;
        *slot = LiveMixerSlot {
            track: Some(track),
            control,
            desired: Some(value),
            release,
            latched: false,
            ..LiveMixerSlot::default()
        };
        Ok(())
    }

    /// Hold exactly `values` besides the gestures, which win. A value that is
    /// no longer wanted ramps back like a released gesture. With `morph` the
    /// continuous ones are on their way, from now if it `begins`.
    pub(super) fn sync_recall<I>(
        &mut self,
        morph: Option<MorphStep>,
        begins: bool,
        values: impl Fn() -> I,
    ) where
        I: Iterator<Item = (TrackId, MixerRecordingControl, f32)>,
    {
        for slot in self.slots.iter_mut().filter(|slot| slot.recalled) {
            if !values().any(|(track, control, _)| slot.matches(track, control)) {
                slot.desired = None;
                slot.recalled = false;
                slot.morph = None;
            }
        }
        for (track, control, value) in values() {
            let held = self
                .slots
                .iter()
                .position(|slot| slot.matches(track, control));
            let index = held.or_else(|| self.slots.iter().position(|slot| !slot.is_active()));
            let Some(slot) = index.map(|index| &mut self.slots[index]) else {
                return;
            };
            if held.is_none() {
                *slot = LiveMixerSlot {
                    track: Some(track),
                    control,
                    ..LiveMixerSlot::default()
                };
            } else if !slot.recalled && slot.desired.is_some() {
                continue;
            }
            if begins {
                slot.morph_from = None;
            }
            slot.desired = Some(value);
            slot.release = LiveOverrideRelease::Rejoin;
            slot.latched = false;
            slot.recalled = true;
            slot.morph = morph;
        }
    }

    pub(super) fn release_target(&mut self, track: TrackId, control: MixerRecordingControl) {
        if let Some(slot) = self
            .slots
            .iter_mut()
            .find(|slot| slot.matches(track, control))
        {
            match slot.release {
                LiveOverrideRelease::Rejoin => {
                    slot.desired = None;
                    slot.latched = false;
                }
                LiveOverrideRelease::HoldLatch => {
                    slot.latched = true;
                }
            }
        }
    }

    pub(super) fn release_all_rejoin(&mut self) {
        for slot in &mut self.slots {
            if !slot.is_active() {
                continue;
            }
            match slot.release {
                LiveOverrideRelease::Rejoin => {
                    slot.desired = None;
                    slot.latched = false;
                }
                LiveOverrideRelease::HoldLatch => {
                    slot.latched = true;
                }
            }
        }
    }

    pub(super) fn flush_target(&mut self, track: TrackId, control: MixerRecordingControl) {
        if let Some(slot) = self
            .slots
            .iter_mut()
            .find(|slot| slot.matches(track, control))
        {
            slot.release = LiveOverrideRelease::Rejoin;
            slot.latched = false;
            slot.desired = None;
        }
    }

    pub(super) fn flush_track(&mut self, track: TrackId) {
        for slot in &mut self.slots {
            if slot.is_active() && slot.track == Some(track) {
                slot.release = LiveOverrideRelease::Rejoin;
                slot.latched = false;
                slot.desired = None;
            }
        }
    }

    pub(super) fn flush_all(&mut self) {
        for slot in &mut self.slots {
            if slot.is_active() {
                slot.release = LiveOverrideRelease::Rejoin;
                slot.latched = false;
                slot.desired = None;
            }
        }
    }

    pub(super) fn next_for_track(
        &mut self,
        track: &crate::Track,
        return_buses: &[crate::track::ReturnBus],
        frame: u64,
        rate: u32,
    ) -> LiveMixerValues {
        let Some(track_id) = track.canonical_track_id() else {
            return LiveMixerValues::default();
        };
        let mut values = LiveMixerValues::default();
        for slot in &mut self.slots {
            if !slot.is_active() || slot.track != Some(track_id) {
                continue;
            }
            match slot.control {
                MixerRecordingControl::Gain => {
                    let read = track.read_gain_or_base_at(frame);
                    let prev = track.read_gain_or_base_at(frame.saturating_sub(1));
                    values.gain = slot.advance_value(read, prev, rate);
                }
                MixerRecordingControl::Balance => {
                    let read = track.read_balance_or_base_at(frame);
                    let prev = track.read_balance_or_base_at(frame.saturating_sub(1));
                    values.balance = slot.advance_value(read, prev, rate);
                }
                MixerRecordingControl::Mute => {
                    let read = if track.read_mute_at(frame) { 1.0 } else { 0.0 };
                    let prev = if track.read_mute_at(frame.saturating_sub(1)) {
                        1.0
                    } else {
                        0.0
                    };
                    values.muted = slot.advance_value(read, prev, rate).map(|v| v >= 0.5);
                }
                MixerRecordingControl::Send(return_id) => {
                    if let Some(send_index) = track.send_index_for_return(return_buses, return_id) {
                        let read = track.send_gain_at(send_index, frame);
                        let prev = track.send_gain_at(send_index, frame.saturating_sub(1));
                        if let Some(val) = slot.advance_value(read, prev, rate) {
                            values.push_send(send_index, val);
                        }
                    } else if let Some(return_index) = return_buses
                        .iter()
                        .position(|bus| bus.id.value() == return_id)
                    {
                        if let Some(val) = slot.advance_value(0.0, 0.0, rate) {
                            values.push_extra_send(return_index, val);
                        }
                    } else {
                        *slot = LiveMixerSlot::default();
                    }
                }
            }
        }
        values
    }

    /// Advance only Gain, Balance, and Mute overrides (never Send, which
    /// advances in the send routing loop via `next_send_for_track`).
    pub(super) fn next_mix_for_track(
        &mut self,
        track: &crate::Track,
        frame: u64,
        rate: u32,
    ) -> LiveMixerValues {
        let Some(track_id) = track.canonical_track_id() else {
            return LiveMixerValues::default();
        };
        let mut values = LiveMixerValues::default();
        for slot in &mut self.slots {
            if !slot.is_active() || slot.track != Some(track_id) {
                continue;
            }
            match slot.control {
                MixerRecordingControl::Gain => {
                    let read = track.read_gain_or_base_at(frame);
                    let prev = track.read_gain_or_base_at(frame.saturating_sub(1));
                    values.gain = slot.advance_value(read, prev, rate);
                }
                MixerRecordingControl::Balance => {
                    let read = track.read_balance_or_base_at(frame);
                    let prev = track.read_balance_or_base_at(frame.saturating_sub(1));
                    values.balance = slot.advance_value(read, prev, rate);
                }
                MixerRecordingControl::Mute => {
                    let read = if track.read_mute_at(frame) { 1.0 } else { 0.0 };
                    let prev = if track.read_mute_at(frame.saturating_sub(1)) {
                        1.0
                    } else {
                        0.0
                    };
                    values.muted = slot.advance_value(read, prev, rate).map(|v| v >= 0.5);
                }
                MixerRecordingControl::Send(_) => {}
            }
        }
        values
    }

    pub(super) fn next_send_for_track(
        &mut self,
        track: &crate::Track,
        return_buses: &[crate::track::ReturnBus],
        send_index: usize,
        frame: u64,
        rate: u32,
    ) -> Option<f32> {
        let track_id = track.canonical_track_id()?;
        let slot = self.slots.iter_mut().find(|slot| {
            slot.is_active()
                && slot.track == Some(track_id)
                && matches!(
                    slot.control,
                    MixerRecordingControl::Send(ret_id)
                        if track.send_index_for_return(return_buses, ret_id) == Some(send_index)
                )
        })?;
        let read = track.send_gain_at(send_index, frame);
        let prev = track.send_gain_at(send_index, frame.saturating_sub(1));
        slot.advance_value(read, prev, rate)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum GainMode {
    Read,
    Touch,
    Rejoin(Option<crate::gain_envelope::TouchTarget>),
}

/// One armed fader, copied before rendering so a failed block cannot advance it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LiveGain {
    mode: GainMode,
    next_frame: u64,
    current: f32,
    from: f32,
    target: f32,
    elapsed: u32,
    duration: u32,
}

impl Default for LiveGain {
    fn default() -> Self {
        Self {
            mode: GainMode::Read,
            next_frame: 0,
            current: 0.0,
            from: 0.0,
            target: 0.0,
            elapsed: 0,
            duration: 1,
        }
    }
}

impl LiveGain {
    pub(super) fn audible(&self) -> Option<f32> {
        (!matches!(self.mode, GainMode::Read)).then_some(self.current)
    }
    fn retarget(&mut self, target: f32, force: bool, rate: u32) {
        if force || self.target != target {
            self.from = self.current;
            self.target = target;
            self.elapsed = 0;
            // A morph arrives at each step in time to leave for the next.
            let ramp = rate.div_ceil(200);
            self.duration = self.morph.map_or(ramp, |step| step.frames).max(1);
        }
    }

    pub(super) fn next(
        &mut self,
        track: &crate::Track,
        frame: u64,
        desired: Option<f32>,
        rate: u32,
    ) -> Option<f32> {
        if matches!(self.mode, GainMode::Read) && desired.is_none() {
            return None;
        }
        let read = track.read_gain_at(frame)?;
        match (self.mode, desired) {
            (GainMode::Read, None) => return None,
            (GainMode::Read, Some(target)) => {
                self.current = track.read_gain_at(frame.saturating_sub(1)).unwrap_or(read);
                self.retarget(target, true, rate);
                self.mode = GainMode::Touch;
            }
            (_, Some(target)) => {
                self.retarget(target, !matches!(self.mode, GainMode::Touch), rate);
                self.mode = GainMode::Touch;
            }
            (mode, None) => {
                let event = track.gain_touch_target_at(frame);
                let previous = match mode {
                    GainMode::Rejoin(previous) => previous,
                    _ => None,
                };
                let changed = !matches!(mode, GainMode::Rejoin(_)) || event != previous;
                if changed {
                    let target = event
                        .map(|event| event.gain)
                        .or_else(|| {
                            track.base_gain_at(
                                frame.saturating_add(u64::from(rate.div_ceil(200).max(1) - 1)),
                            )
                        })
                        .unwrap_or(read);
                    let force = event.map(|event| event.span) != previous.map(|event| event.span);
                    self.retarget(target, force || !matches!(mode, GainMode::Rejoin(_)), rate);
                    self.mode = GainMode::Rejoin(event);
                } else if event.is_none() && frame != self.next_frame {
                    // A loop wrapped during release. Recompute the endpoint on
                    // the actual content clock without restarting the fade.
                    let remaining = self.duration.saturating_sub(self.elapsed).max(1);
                    self.from = self.current;
                    self.target = track
                        .base_gain_at(frame.saturating_add(u64::from(remaining - 1)))
                        .unwrap_or(read);
                    self.elapsed = 0;
                    self.duration = remaining;
                }
            }
        }
        self.next_frame = frame.saturating_add(1);
        self.elapsed = self.elapsed.saturating_add(1).min(self.duration);
        self.current = if self.elapsed == self.duration {
            self.target
        } else {
            (f64::from(self.from)
                + (f64::from(self.target) - f64::from(self.from)) * f64::from(self.elapsed)
                    / f64::from(self.duration)) as f32
        };
        if matches!(self.mode, GainMode::Rejoin(_))
            && self.elapsed == self.duration
            && self.current == read
        {
            self.mode = GainMode::Read;
        }
        Some(self.current)
    }
}
pub(super) fn effective_mix(
    track: &crate::Track,
    frame: u64,
    armed: Option<TrackId>,
    override_gain: Option<f32>,
) -> crate::PreparedTrackMix {
    match override_gain.filter(|_| armed.is_some() && armed == track.canonical_track_id()) {
        Some(gain) => track.recording_mix(frame, gain),
        None => track.mix_at(frame),
    }
}

/// Snapshot the committed audible fader when a current track becomes detached.
pub(super) fn detached_mix(
    playback: &SessionPlayback,
    track: &crate::Track,
    index: usize,
    frame: u64,
) -> crate::PreparedTrackMix {
    if playback.revision.gain_recording_track() == track.canonical_track_id()
        && let Some(gain) = playback.capture_gain.live_gain.audible()
    {
        return track.recording_mix(frame, gain);
    }
    let mix = effective_mix(
        track,
        frame,
        playback.revision.gain_recording_track(),
        playback.capture_gain.gain_recording_override,
    );
    let recording = playback.capture_gain.gain_recording_override.is_some()
        && playback.revision.gain_recording_track() == track.canonical_track_id();
    if !track.has_gain_automation()
        && !recording
        && playback.route_state.track_faders[index].active()
    {
        mix.with_channel_gain(playback.route_state.track_faders[index].current())
    } else {
        mix
    }
}
impl SessionPlayback {
    /// The published take already includes its release ramp. Avoid blending it
    /// twice only if the new curve matches the last delivered touch sample.
    pub(super) fn continues_gain_rejoin(&self, next: &crate::Track) -> bool {
        let Some(id) = self.revision.gain_recording_track() else {
            return false;
        };
        let live = &self.capture_gain.live_gain;
        if next.canonical_track_id() != Some(id) || !matches!(live.mode, GainMode::Rejoin(_)) {
            return false;
        }
        self.gain_recording_clock(id.value())
            .and_then(|(frame, _, _)| frame.checked_sub(1))
            .and_then(|frame| next.read_gain_at(frame))
            == Some(live.current)
    }

    pub(crate) fn gain_recording_ready(&self, track: u64) -> bool {
        self.gain_recording_clock(track).is_some()
    }
    pub(crate) fn set_gain_recording_override(
        &mut self,
        track: u64,
        gain: f32,
    ) -> Result<(), Invalid> {
        if !self.gain_recording_ready(track) {
            return Err(Invalid("gain recording target is not armed"));
        }
        if !gain.is_finite() || !(0.0..=2.0).contains(&gain) {
            return Err(Invalid(
                "gain recording override must be finite and within 0..2",
            ));
        }
        if self.capture_gain.gain_recording_override == Some(gain) {
            return Ok(());
        }
        self.capture_gain.gain_recording_override = Some(gain);
        Ok(())
    }
    pub(crate) fn clear_gain_recording_override(&mut self) {
        self.capture_gain.gain_recording_override = None;
        self.capture_gain.live_gain = LiveGain::default();
        self.scratch.live_gain = LiveGain::default();
        self.clear_mixer_recording_override();
    }
    pub(crate) fn release_gain_recording_override(&mut self) {
        self.capture_gain.gain_recording_override = None;
        self.release_mixer_recording_override();
    }
    /// Unarmed mixer recording readiness (Gain, Balance, or Return Send) on any
    /// canonical track without requiring `arm_gain_recording`.
    pub(crate) fn mixer_recording_ready(&self, track: u64, control: MixerRecordingControl) -> bool {
        self.mixer_recording_clock(track, control).is_some()
    }
    pub(crate) fn set_mixer_recording_override(
        &mut self,
        track: u64,
        control: MixerRecordingControl,
        value: f32,
    ) -> Result<(), Invalid> {
        self.set_mixer_recording_override_with_release(
            track,
            control,
            value,
            LiveOverrideRelease::Rejoin,
        )
    }
    pub(crate) fn set_mixer_recording_override_with_release(
        &mut self,
        track: u64,
        control: MixerRecordingControl,
        value: f32,
        release: LiveOverrideRelease,
    ) -> Result<(), Invalid> {
        if !self.mixer_recording_ready(track, control) {
            return Err(Invalid("mixer recording target is unavailable"));
        }
        control.validate_value(value)?;
        // Keep an armed touch on its original ramp when another control
        // starts. Moving subsequent updates to a second slot restarts gain
        // from the saved curve and leaves the first target active.
        if release == LiveOverrideRelease::Rejoin
            && control == MixerRecordingControl::Gain
            && (self.capture_gain.gain_recording_override.is_some()
                || self.capture_gain.live_gain.audible().is_some()
                || !self.capture_gain.mixer_recording.is_active())
            && self
                .revision
                .gain_recording_track()
                .is_some_and(|id| id.value() == track)
        {
            return self.set_gain_recording_override(track, value);
        }
        let track_id = self
            .revision
            .arrangement()
            .tracks()
            .iter()
            .find_map(|t| t.canonical_track_id().filter(|id| id.value() == track))
            .ok_or(Invalid("mixer recording track no longer exists"))?;
        self.capture_gain
            .mixer_recording
            .set_override(track_id, control, value, release)
    }
    pub(crate) fn clear_mixer_recording_override(&mut self) {
        self.capture_gain.mixer_recording = LiveMixerState::default();
        self.scratch.mixer_recording = LiveMixerState::default();
    }
    pub(crate) fn release_mixer_recording_override(&mut self) {
        self.capture_gain.mixer_recording.release_all_rejoin();
    }
    pub(crate) fn release_mixer_recording_override_target(
        &mut self,
        track: u64,
        control: MixerRecordingControl,
    ) {
        if control == MixerRecordingControl::Gain
            && self
                .revision
                .gain_recording_track()
                .is_some_and(|id| id.value() == track)
        {
            self.capture_gain.gain_recording_override = None;
        }
        if let Some(track_id) = self
            .revision
            .arrangement()
            .tracks()
            .iter()
            .find_map(|t| t.canonical_track_id().filter(|id| id.value() == track))
        {
            self.capture_gain
                .mixer_recording
                .release_target(track_id, control);
        }
    }
    pub(crate) fn flush_mixer_recording_override_target(
        &mut self,
        track: u64,
        control: MixerRecordingControl,
    ) {
        if control == MixerRecordingControl::Gain
            && self
                .revision
                .gain_recording_track()
                .is_some_and(|id| id.value() == track)
        {
            self.capture_gain.gain_recording_override = None;
        }
        if let Some(track_id) = self
            .revision
            .arrangement()
            .tracks()
            .iter()
            .find_map(|t| t.canonical_track_id().filter(|id| id.value() == track))
        {
            self.capture_gain
                .mixer_recording
                .flush_target(track_id, control);
        }
    }
    pub(crate) fn flush_mixer_recording_overrides_for_track(&mut self, track: u64) {
        if self
            .revision
            .gain_recording_track()
            .is_some_and(|id| id.value() == track)
        {
            self.capture_gain.gain_recording_override = None;
        }
        if let Some(track_id) = self
            .revision
            .arrangement()
            .tracks()
            .iter()
            .find_map(|t| t.canonical_track_id().filter(|id| id.value() == track))
        {
            self.capture_gain.mixer_recording.flush_track(track_id);
        }
    }
    pub(crate) fn flush_all_mixer_recording_overrides(&mut self) {
        self.capture_gain.gain_recording_override = None;
        self.capture_gain.mixer_recording.flush_all();
    }
    pub(crate) fn active_mixer_override_count(&self) -> usize {
        self.capture_gain.mixer_recording.active_count()
    }
    /// Arrangement content frame, known Main delivery delay, and loop pass for
    /// any canonical track's Gain, Balance, or Return Send — without requiring
    /// `arm_gain_recording`.
    pub(crate) fn mixer_recording_clock(
        &self,
        track: u64,
        control: MixerRecordingControl,
    ) -> Option<(u64, u64, u64)> {
        if self.handoff_policy.linear_arrangement_export {
            return None;
        }
        let arrangement = self.revision.arrangement();
        let _compiled_track = arrangement
            .tracks()
            .iter()
            .find(|t| t.canonical_track_id().is_some_and(|id| id.value() == track))?;
        if let MixerRecordingControl::Send(return_id) = control
            && !arrangement
                .return_buses()
                .iter()
                .any(|bus| bus.id.value() == return_id)
        {
            return None;
        }
        let final_arrival = arrangement.main_latency_frames();
        if let Some(compensation) = &self.compensation {
            let target = compensation
                .graph
                .tracks
                .iter()
                .find(|plan| plan.id.is_some_and(|id| id.value() == track))?;
            let arrival = compensation
                .graph
                .plan
                .nodes()
                .get(target.fader)?
                .output_arrival_frames;
            let delay = final_arrival.checked_sub(arrival)?;
            let (frame, pass) = if arrival == 0 {
                (
                    self.clocks.arrangement_frame,
                    self.clocks.arrangement_loop_pass,
                )
            } else {
                let origin = compensation.delays.stamp_at_delay(arrival - 1)?;
                (origin.arrangement_frame, origin.loop_pass)
            };
            Some((frame, u64::from(delay), pass))
        } else {
            Some((
                self.clocks.arrangement_frame,
                u64::from(final_arrival),
                self.clocks.arrangement_loop_pass,
            ))
        }
    }
    pub(crate) fn gain_recording_clock(&self, track: u64) -> Option<(u64, u64, u64)> {
        if self.handoff_policy.linear_arrangement_export
            || self
                .revision
                .gain_recording_track()
                .is_none_or(|id| id.value() != track)
        {
            return None;
        }
        // The graph's summing arrival excludes serial Main processors. Receipt
        // delivery must wait through the complete final output path instead.
        let final_arrival = self.revision.arrangement().main_latency_frames();
        if let Some(compensation) = &self.compensation {
            let target = compensation
                .graph
                .tracks
                .iter()
                .find(|plan| plan.id.is_some_and(|id| id.value() == track))?;
            let arrival = compensation
                .graph
                .plan
                .nodes()
                .get(target.fader)?
                .output_arrival_frames;
            let delay = final_arrival.checked_sub(arrival)?;
            let (frame, pass) = if arrival == 0 {
                (
                    self.clocks.arrangement_frame,
                    self.clocks.arrangement_loop_pass,
                )
            } else {
                let origin = compensation.delays.stamp_at_delay(arrival - 1)?;
                (origin.arrangement_frame, origin.loop_pass)
            };
            Some((frame, u64::from(delay), pass))
        } else {
            // A Main-only delay does not require upstream compensation rings.
            Some((
                self.clocks.arrangement_frame,
                u64::from(final_arrival),
                self.clocks.arrangement_loop_pass,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor, Project};
    use std::collections::BTreeMap;
    fn armed() -> (SessionPlayback, TrackId) {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "record".into(),
                    path: "memory.wav".into(),
                    source_sample_rate: 48000,
                    source_frames: 1024,
                    playback_frames: 1024,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("import")
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 0.0,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::Balance {
                track,
                balance: 0.5,
            }))
            .unwrap();
        let Created::ReturnTrack(bus) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track: bus,
                gain: 0.5,
            }))
            .unwrap();
        let revision = Arc::new(
            PreparedRevision::prepare_for_gain_recording(
                editor.project(),
                &BTreeMap::from([(
                    asset,
                    crate::Audio::new(48000, vec![[0.25, -0.5]; 1024]).unwrap(),
                )]),
                Arc::new(crate::SineTable::new()),
                None,
                track,
            )
            .unwrap(),
        );
        let mut runtime = SessionPlayback::new(revision).unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        (runtime, track)
    }
    #[test]
    fn gain_recording_override_is_once_before_capture_sends_and_master() {
        let (mut runtime, track) = armed();
        runtime
            .set_gain_recording_override(track.value(), 0.8)
            .unwrap();
        let bus = runtime.revision.arrangement().return_buses()[0].id;
        let plan = runtime
            .output_capture_plan(
                &[OutputCaptureId::Track(track), OutputCaptureId::Return(bus)],
                8,
            )
            .unwrap();
        let mut main = [[0.0; 2]; 8];
        let mut track = main;
        let mut returned = main;
        let mut buffers = [&mut track[..], &mut returned[..]];
        let mut capture = OutputCapture::new(&plan, &mut buffers);
        runtime
            .render_with_capture(&mut main, &mut capture)
            .unwrap();
        for (index, frame) in main.iter().enumerate() {
            let progress = (index + 1) as f32 / 240.0;
            let track = capture.output(0).unwrap()[index];
            let returned = capture.output(1).unwrap()[index];
            for (channel, target) in [0.1, -0.4].into_iter().enumerate() {
                assert!((track[channel] - target * progress).abs() < 1e-6);
                assert!((returned[channel] - target * progress * 0.5).abs() < 1e-6);
                assert!((frame[channel] - (track[channel] + returned[channel])).abs() < 1e-6);
            }
        }
    }
    #[test]
    fn group_gain_override_changes_only_its_submix_path() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "source".into(),
                    path: "memory.wav".into(),
                    source_sample_rate: 48_000,
                    source_frames: 16,
                    playback_frames: 16,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("import")
        };
        let Created::Track(group) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        let Created::ReturnTrack(bus) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track: bus,
                gain: 0.5,
            }))
            .unwrap();
        let revision = Arc::new(
            PreparedRevision::prepare_for_gain_recording(
                editor.project(),
                &BTreeMap::from([(
                    asset,
                    crate::Audio::new(48_000, vec![[0.25, -0.5]; 16]).unwrap(),
                )]),
                Arc::new(crate::SineTable::new()),
                None,
                group,
            )
            .unwrap(),
        );
        let mut runtime = SessionPlayback::new(revision).unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        runtime
            .set_gain_recording_override(group.value(), 0.5)
            .unwrap();
        let mut output = [[0.0; 2]; 8];
        runtime.render(&mut output).unwrap();
        // The submix ramps while the independent send remains unchanged.
        for (index, frame) in output.iter().enumerate() {
            let gain = 1.0 - 0.5 * (index + 1) as f32 / 240.0;
            assert!((frame[0] - (0.25 * gain + 0.125)).abs() < 1e-6);
            assert!((frame[1] - (-0.5 * gain - 0.25)).abs() < 1e-6);
        }
        assert_eq!(runtime.gain_recording_clock(group.value()), Some((8, 0, 0)));
    }
    #[test]
    fn gain_recording_fault_rolls_back_pcm_clock_and_stop_clears_override() {
        let (mut runtime, track) = armed();
        let (mut oracle, oracle_track) = armed();
        runtime
            .set_gain_recording_override(track.value(), 0.8)
            .unwrap();
        oracle
            .set_gain_recording_override(oracle_track.value(), 0.8)
            .unwrap();
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();
        oracle.render(&mut [[0.0; 2]; 8]).unwrap();
        let committed = runtime.capture_gain.live_gain;
        let frame = runtime.clocks.arrangement_frame;
        runtime.clocks.arrangement_frame = u64::MAX - 300;
        let mut output = [[9.0; 2]; 512];
        assert!(runtime.render(&mut output).is_err());
        assert_eq!(output, [[0.0; 2]; 512]);
        assert_eq!(runtime.clocks.performance_frame, 8);
        assert_eq!(runtime.clocks.arrangement_frame, u64::MAX - 300);
        assert_eq!(runtime.capture_gain.live_gain, committed);
        runtime.clocks.arrangement_frame = frame;
        let mut actual = [[0.0; 2]; 16];
        let mut expected = actual;
        runtime.render(&mut actual).unwrap();
        oracle.render(&mut expected).unwrap();
        assert_eq!(actual, expected);
        // It is an already accepted control command. Native failure cancellation
        // must explicitly terminate the take; a failed render invents no receipt.
        assert_eq!(runtime.capture_gain.gain_recording_override, Some(0.8));
        runtime.apply(SessionPlaybackCommand::Stop).unwrap();
        assert_eq!(runtime.capture_gain.gain_recording_override, None);
        assert_eq!(runtime.gain_recording_clock(track.value()), Some((0, 0, 0)));
    }

    #[test]
    fn detached_mix_freezes_the_audible_recording_level() {
        let (mut runtime, track) = armed();
        runtime
            .set_gain_recording_override(track.value(), 0.8)
            .unwrap();
        runtime.render(&mut [[0.0; 2]; 16]).unwrap();
        let source = &runtime.revision.arrangement().tracks()[0];
        let actual = detached_mix(&runtime, source, 0, runtime.clocks.arrangement_frame);
        let gain = 0.8 * 16.0 / 240.0;
        let expected = source.recording_mix(runtime.clocks.arrangement_frame, gain);
        for (actual, expected) in actual
            .channel_gain()
            .into_iter()
            .zip(expected.channel_gain())
        {
            assert!((actual - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn unarmed_mixer_override_renders_gain_balance_and_return_send_and_rejoins_smoothly() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "unarmed-mixer".into(),
                    path: "memory/tone.wav".into(),
                    source_sample_rate: 48_000,
                    source_frames: 4096,
                    playback_frames: 4096,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("import")
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "ret".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 0.5,
            }))
            .unwrap();
        let media = BTreeMap::from([(
            asset,
            crate::Audio::new(48_000, vec![[0.5, 0.5]; 4096]).unwrap(),
        )]);
        // Ordinary preparation — NO arm_gain_recording!
        let revision = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &media,
                Arc::new(crate::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mut runtime = SessionPlayback::new(revision).unwrap();
        assert!(!runtime.gain_recording_ready(track.value()));
        assert!(runtime.mixer_recording_ready(track.value(), MixerRecordingControl::Gain));
        assert!(runtime.mixer_recording_ready(track.value(), MixerRecordingControl::Balance));
        assert!(
            runtime.mixer_recording_ready(track.value(), MixerRecordingControl::Send(ret.value()))
        );
        assert!(!runtime.mixer_recording_ready(track.value(), MixerRecordingControl::Send(999)));

        runtime.apply(SessionPlaybackCommand::Play).unwrap();

        // 1. Unarmed Gain override ramps to 1.0 (audible output doubles from 0.25 to 0.5).
        runtime
            .set_mixer_recording_override(track.value(), MixerRecordingControl::Gain, 1.0)
            .unwrap();
        let mut buf = [[0.0_f32; 2]; 256];
        runtime.render(&mut buf).unwrap();
        assert!((buf[255][0] - 0.5).abs() < 1e-5, "got {:?}", buf[255]);
        assert!((buf[255][1] - 0.5).abs() < 1e-5, "got {:?}", buf[255]);
        runtime.release_mixer_recording_override();
        runtime.render(&mut buf).unwrap();
        assert!((buf[255][0] - 0.25).abs() < 1e-5, "rejoin {:?}", buf[255]);

        // 2. Unarmed Balance override pans hard right (+1.0 -> left becomes 0.0, right stays 0.25).
        runtime
            .set_mixer_recording_override(track.value(), MixerRecordingControl::Balance, 1.0)
            .unwrap();
        runtime.render(&mut buf).unwrap();
        assert!(buf[255][0].abs() < 1e-5, "hard right L {:?}", buf[255]);
        assert!(
            (buf[255][1] - 0.25).abs() < 1e-5,
            "hard right R {:?}",
            buf[255]
        );
        runtime.release_mixer_recording_override();
        runtime.render(&mut buf).unwrap();
        assert!(
            (buf[255][0] - 0.25).abs() < 1e-5,
            "balance rejoin {:?}",
            buf[255]
        );

        // 3. Unarmed Return Send override adds post-fader send (0.25 * 1.0) onto Main mix (= 0.5).
        runtime
            .set_mixer_recording_override(
                track.value(),
                MixerRecordingControl::Send(ret.value()),
                1.0,
            )
            .unwrap();
        runtime.render(&mut buf).unwrap();
        assert!(
            (buf[255][0] - 0.5).abs() < 1e-5,
            "send active {:?}",
            buf[255]
        );
        runtime.release_mixer_recording_override();
        runtime.render(&mut buf).unwrap();
        assert!(
            (buf[255][0] - 0.25).abs() < 1e-5,
            "send rejoin {:?}",
            buf[255]
        );
    }

    #[test]
    fn rejoin_completes_on_sloped_automation_curve_without_resetting_ramp() {
        let rate: u32 = 48_000;
        let expected_duration = rate.div_ceil(200);
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(rate).unwrap(), 4).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "a".into() },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let mut state = LiveMixerSlot {
            track: Some(track),
            control: MixerRecordingControl::Gain,
            desired: Some(1.0),
            ..LiveMixerSlot::default()
        };
        // Settle Touch ramp to 1.0.
        for _ in 0..expected_duration {
            let _ = state.advance_value(0.0, 0.0, rate);
        }
        assert!((state.current - 1.0).abs() < 1e-6);
        assert!(state.is_active());

        // Release override onto a sloped automation ramp moving every sample.
        state.desired = None;
        let mut last = 1.0_f32;
        for step in 1..=expected_duration {
            let read = 0.2 + 0.001 * (step as f32);
            last = state.advance_value(read, read - 0.001, rate).unwrap();
        }
        let final_read = 0.2 + 0.001 * (expected_duration as f32);
        assert!(
            (last - final_read).abs() < 1e-6,
            "expected rejoin to land on live sloped curve {final_read}, got {last}"
        );
        assert!(
            !state.is_active(),
            "rejoin must complete and deactivate after duration frames on sloped curves"
        );
    }

    #[test]
    fn multi_slot_latch_vs_touch_mute_and_capacity_limit() {
        let rate: u32 = 48_000;
        let ramp = rate.div_ceil(200);
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(rate).unwrap(), 8).unwrap();
        let hex_project::Created::Track(track_a) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "a".into() },
            ))
            .unwrap()
        else {
            panic!("track a");
        };
        let hex_project::Created::Track(track_b) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "b".into() },
            ))
            .unwrap()
        else {
            panic!("track b");
        };

        let mut state = LiveMixerState::default();
        // Concurrent Touch (Rejoin) on track_a Gain, HoldLatch on track_a Balance & Mute, HoldLatch on track_b Gain.
        state
            .set_override(
                track_a,
                MixerRecordingControl::Gain,
                0.5,
                LiveOverrideRelease::Rejoin,
            )
            .unwrap();
        state
            .set_override(
                track_a,
                MixerRecordingControl::Balance,
                -0.75,
                LiveOverrideRelease::HoldLatch,
            )
            .unwrap();
        state
            .set_override(
                track_a,
                MixerRecordingControl::Mute,
                1.0,
                LiveOverrideRelease::HoldLatch,
            )
            .unwrap();
        state
            .set_override(
                track_b,
                MixerRecordingControl::Gain,
                0.25,
                LiveOverrideRelease::HoldLatch,
            )
            .unwrap();
        assert_eq!(state.active_count(), 4);

        // Release track_a Gain (Touch -> rejoins), track_a Balance & Mute (Latch -> hold!).
        state.release_target(track_a, MixerRecordingControl::Gain);
        state.release_target(track_a, MixerRecordingControl::Balance);
        state.release_target(track_a, MixerRecordingControl::Mute);
        assert!(state.slots[0].desired.is_none());
        assert_eq!(state.slots[1].desired, Some(-0.75));
        assert!(state.slots[1].latched);
        assert_eq!(state.slots[2].desired, Some(1.0));
        assert!(state.slots[2].latched);

        // Advance past rejoin ramp: Touch Gain slot deactivates, Latch slots keep holding!
        for _ in 0..=ramp {
            let _ = state.slots[0].advance_value(1.0, 1.0, rate);
            let _ = state.slots[1].advance_value(0.0, 0.0, rate);
            let _ = state.slots[2].advance_value(0.0, 0.0, rate);
        }
        assert!(!state.slots[0].is_active());
        assert!(state.slots[1].is_active());
        assert!((state.slots[1].current - (-0.75)).abs() < 1e-6);
        assert!(state.slots[2].is_active());
        assert_eq!(state.slots[2].current, 1.0);

        // Flush track_a -> clears latched Mute immediately and transitions Balance to Rejoin.
        state.flush_track(track_a);
        assert!(state.slots[1].desired.is_none());
        assert!(state.slots[2].desired.is_none());
        assert_eq!(state.slots[3].desired, Some(0.25)); // track_b unaffected!
        assert!(state.slots[2].advance_value(0.0, 0.0, rate).is_none());
        assert!(!state.slots[2].is_active());

        // Flush all -> track_b also releases.
        state.flush_all();
        assert!(state.slots[3].desired.is_none());

        // Enforce 32-slot capacity cleanly with zero allocation.
        let mut full = LiveMixerState::default();
        for i in 0..MAX_CONCURRENT_MIXER_OVERRIDES {
            full.set_override(
                track_a,
                MixerRecordingControl::Send(i as u64 + 1),
                0.5,
                LiveOverrideRelease::HoldLatch,
            )
            .unwrap();
        }
        assert_eq!(full.active_count(), MAX_CONCURRENT_MIXER_OVERRIDES);
        assert!(
            full.set_override(
                track_b,
                MixerRecordingControl::Gain,
                0.5,
                LiveOverrideRelease::HoldLatch,
            )
            .is_err()
        );
    }

    #[test]
    fn automation_mode_off_bypasses_track_return_and_main_envelopes_without_deleting_data() {
        use hex_devices::utility::{UTILITY_DEFINITION, parameter};
        use hex_lattice_contract::{DeviceAutomationTarget, NativeDeviceMetadata, ParameterValue};
        use hex_project::{
            AutomationCommand, AutomationInterpolation, AutomationMode, AutomationModeOwner,
            AutomationPoint, AutomationValue, BeatTime, GainInterpolation, GainPoint,
            MixerAutomationPoint, MixerLaneTarget, TrackCommand,
        };

        let rate = 48_000;
        let mut editor = Editor::new(Project::new(rate).unwrap(), 16).unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "off-test".into(),
                    path: "memory.wav".into(),
                    source_sample_rate: rate,
                    source_frames: 48_000,
                    playback_frames: 48_000,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(TrackCommand::AddReturnTrack {
                name: "ret".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        // Set track static gain = 1.0, balance = 0.0, mute = false, send = 0.5.
        editor
            .execute(Command::from(TrackCommand::SetReturnSend {
                track,
                return_track: ret,
                gain: 0.5,
            }))
            .unwrap();
        // Author contrasting envelopes: gain = 0.25, mute = 1.0, balance = -1.0.
        editor
            .execute(Command::from(AutomationCommand::ReplaceTrackGainEnvelope {
                track,
                points: vec![GainPoint {
                    incoming_gain: None,
                    beat: BeatTime::ZERO,
                    gain: 0.25,
                    outgoing: GainInterpolation::Step,
                }],
            }))
            .unwrap();
        editor
            .execute(Command::from(AutomationCommand::SetTrackMixerAutomation {
                track,
                target: MixerLaneTarget::Mute,
                points: vec![MixerAutomationPoint {
                    beat: BeatTime::ZERO,
                    value: 1.0,
                    outgoing: AutomationInterpolation::Step,
                }],
            }))
            .unwrap();
        editor
            .execute(Command::from(AutomationCommand::SetTrackMixerAutomation {
                track,
                target: MixerLaneTarget::Balance,
                points: vec![MixerAutomationPoint {
                    beat: BeatTime::ZERO,
                    value: -1.0,
                    outgoing: AutomationInterpolation::Step,
                }],
            }))
            .unwrap();
        // Add a Utility on Track, Return, and Main with gain automated to minimum (-inf/0.0).
        let util = UTILITY_DEFINITION.default_state().unwrap();
        let Created::Device(track_dev) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: util.clone(),
            }))
            .unwrap()
        else {
            panic!("track dev");
        };
        let Created::Device(ret_dev) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: ret,
                    before: None,
                    state: util.clone(),
                },
            ))
            .unwrap()
        else {
            panic!("ret dev");
        };
        let Created::Device(main_dev) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: util,
                },
            ))
            .unwrap()
        else {
            panic!("main dev");
        };
        let zero_pts = vec![AutomationPoint {
            beat: BeatTime::ZERO,
            value: AutomationValue::new(0.0).unwrap(),
            outgoing: AutomationInterpolation::Step,
        }];
        for dev in [track_dev, ret_dev, main_dev] {
            editor
                .execute(Command::from(
                    AutomationCommand::ReplaceDeviceAutomationTarget {
                        device: dev,
                        target: DeviceAutomationTarget::Parameter(parameter::GAIN),
                        points: zero_pts.clone(),
                    },
                ))
                .unwrap();
        }
        let _ = ParameterValue::Float(0.0);

        let mut sources = BTreeMap::new();
        sources.insert(
            asset,
            crate::Audio::new(rate, vec![[0.5, 0.5]; 48_000]).unwrap(),
        );

        // In Read mode, track mute automation + utility gain=0 produces silence and query reports automated mute.
        let sine = Arc::new(crate::SineTable::new());
        let read_rev =
            PreparedRevision::prepare(editor.project(), &sources, Arc::clone(&sine), None).unwrap();
        assert!(read_rev.arrangement().tracks()[0].has_gain_automation());
        assert!(
            !read_rev.arrangement().tracks()[0].device_chain[0]
                .automation
                .is_empty()
        );
        assert!(
            !read_rev.arrangement().return_buses()[0].device_chain[0]
                .automation
                .is_empty()
        );
        assert!(
            !read_rev.arrangement().main_device_chain[0]
                .automation
                .is_empty()
        );
        let read_facts = crate::MixInspection::new(editor.project())
            .at(track, 0)
            .unwrap();
        assert_eq!(read_facts.automated_mute, Some(true));
        assert!(read_facts.automated_gain.is_some());

        // Switch Track, Return, and Main to Off -> envelopes bypassed, authored data preserved!
        let prev_project = editor.project().clone();
        editor
            .execute(Command::from(AutomationCommand::SetAutomationModes {
                changes: vec![
                    (AutomationModeOwner::Track(track), AutomationMode::Off),
                    (AutomationModeOwner::Return(ret), AutomationMode::Off),
                    (AutomationModeOwner::Main, AutomationMode::Off),
                ],
            }))
            .unwrap();
        // Incremental preparation must return None so Off bypass triggers full recompile.
        assert!(
            PreparedRevision::try_prepare_incremental(&prev_project, editor.project(), &read_rev)
                .unwrap()
                .is_none()
        );
        let off_rev = PreparedRevision::prepare(editor.project(), &sources, sine, None).unwrap();
        assert!(!off_rev.arrangement().tracks()[0].has_gain_automation());
        assert!(
            off_rev.arrangement().tracks()[0].device_chain[0]
                .automation
                .is_empty()
        );
        assert!(
            off_rev.arrangement().return_buses()[0].device_chain[0]
                .automation
                .is_empty()
        );
        assert!(
            off_rev.arrangement().main_device_chain[0]
                .automation
                .is_empty()
        );
        let off_facts = crate::MixInspection::new(editor.project())
            .at(track, 0)
            .unwrap();
        assert_eq!(off_facts.automated_mute, None);
        assert_eq!(off_facts.automated_gain, None);
        // Authored curves remain untouched in project!
        assert_eq!(
            editor.project().track(track).unwrap().gain_envelope().len(),
            1
        );
        assert_eq!(
            editor
                .project()
                .track(track)
                .unwrap()
                .mute_lane()
                .points()
                .len(),
            1
        );
    }
}
