//! One audio-owned transient fader; this does not record or acknowledge delivery.
use super::*;
use crate::Invalid;

/// Track mixer control eligible for callback-timed live automation recording
/// without requiring per-track graph re-arming (`ArmGainRecording`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MixerRecordingControl {
    #[default]
    Gain,
    Balance,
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

/// Inline Copy live mixer override (Gain, Balance, or Return Send) that works on
/// any canonical track without per-track `arm_gain_recording` preparation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LiveMixerState {
    track: Option<TrackId>,
    control: MixerRecordingControl,
    desired: Option<f32>,
    mode: MixerRampMode,
    current: f32,
    from: f32,
    target: f32,
    elapsed: u32,
    duration: u32,
}

impl Default for LiveMixerState {
    fn default() -> Self {
        Self {
            track: None,
            control: MixerRecordingControl::Gain,
            desired: None,
            mode: MixerRampMode::Read,
            current: 0.0,
            from: 0.0,
            target: 0.0,
            elapsed: 0,
            duration: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct LiveMixerValues {
    pub(super) gain: Option<f32>,
    pub(super) balance: Option<f32>,
    pub(super) send: Option<(usize, f32)>,
    pub(super) extra_send: Option<(usize, f32)>,
}

impl LiveMixerValues {
    pub(super) fn has_mix_override(self) -> bool {
        self.gain.is_some() || self.balance.is_some()
    }
}

impl LiveMixerState {
    pub(super) fn affects_track(&self, track: TrackId) -> bool {
        self.track == Some(track)
            && (self.desired.is_some() || !matches!(self.mode, MixerRampMode::Read))
    }

    pub(super) fn affects_send(
        &self,
        track: TrackId,
        send_index: usize,
        return_buses: &[crate::track::ReturnBus],
        track_ref: &crate::Track,
    ) -> bool {
        if !self.affects_track(track) {
            return false;
        }
        matches!(self.control, MixerRecordingControl::Send(ret_id) if track_ref.send_index_for_return(return_buses, ret_id) == Some(send_index))
    }

    pub(super) fn extra_return_send_index(
        &self,
        track: TrackId,
        return_buses: &[crate::track::ReturnBus],
        track_ref: &crate::Track,
    ) -> Option<usize> {
        if !self.affects_track(track) {
            return None;
        }
        let MixerRecordingControl::Send(ret_id) = self.control else {
            return None;
        };
        if track_ref
            .send_index_for_return(return_buses, ret_id)
            .is_some()
        {
            return None;
        }
        return_buses.iter().position(|bus| bus.id.value() == ret_id)
    }

    pub(super) fn next_extra_send(&mut self, rate: u32) -> f32 {
        self.advance_value(0.0, 0.0, rate).unwrap_or(0.0)
    }

    pub(super) fn is_active(&self) -> bool {
        self.track.is_some()
            && (self.desired.is_some() || !matches!(self.mode, MixerRampMode::Read))
    }

    fn retarget(&mut self, target: f32, force: bool, rate: u32) {
        if force || self.target != target {
            self.from = self.current;
            self.target = target;
            self.elapsed = 0;
            self.duration = rate.div_ceil(200).max(1);
        }
    }

    fn advance_value(&mut self, read: f32, prev_read: f32, rate: u32) -> Option<f32> {
        if matches!(self.mode, MixerRampMode::Read) && self.desired.is_none() {
            return None;
        }
        match (self.mode, self.desired) {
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
        if matches!(self.mode, MixerRampMode::Rejoin) && self.elapsed == self.duration {
            self.mode = MixerRampMode::Read;
            self.track = None;
        }
        Some(self.current)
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
        if !self.affects_track(track_id) {
            return LiveMixerValues::default();
        }
        match self.control {
            MixerRecordingControl::Gain => {
                let read = track.read_gain_or_base_at(frame);
                let prev = track.read_gain_or_base_at(frame.saturating_sub(1));
                LiveMixerValues {
                    gain: self.advance_value(read, prev, rate),
                    ..Default::default()
                }
            }
            MixerRecordingControl::Balance => {
                let read = track.read_balance_or_base_at(frame);
                let prev = track.read_balance_or_base_at(frame.saturating_sub(1));
                LiveMixerValues {
                    balance: self.advance_value(read, prev, rate),
                    ..Default::default()
                }
            }
            MixerRecordingControl::Send(return_id) => {
                if let Some(send_index) = track.send_index_for_return(return_buses, return_id) {
                    let read = track.send_gain_at(send_index, frame);
                    let prev = track.send_gain_at(send_index, frame.saturating_sub(1));
                    LiveMixerValues {
                        send: self
                            .advance_value(read, prev, rate)
                            .map(|val| (send_index, val)),
                        ..Default::default()
                    }
                } else if let Some(return_index) = return_buses
                    .iter()
                    .position(|bus| bus.id.value() == return_id)
                {
                    LiveMixerValues {
                        extra_send: self
                            .advance_value(0.0, 0.0, rate)
                            .map(|val| (return_index, val)),
                        ..Default::default()
                    }
                } else {
                    *self = Self::default();
                    LiveMixerValues::default()
                }
            }
        }
    }

    /// Advance only Gain or Balance overrides (never Send, which advances in
    /// the send routing loop via `next_send_for_track`).
    pub(super) fn next_mix_for_track(
        &mut self,
        track: &crate::Track,
        frame: u64,
        rate: u32,
    ) -> LiveMixerValues {
        let Some(track_id) = track.canonical_track_id() else {
            return LiveMixerValues::default();
        };
        if !self.affects_track(track_id) {
            return LiveMixerValues::default();
        }
        match self.control {
            MixerRecordingControl::Gain => {
                let read = track.read_gain_or_base_at(frame);
                let prev = track.read_gain_or_base_at(frame.saturating_sub(1));
                LiveMixerValues {
                    gain: self.advance_value(read, prev, rate),
                    ..Default::default()
                }
            }
            MixerRecordingControl::Balance => {
                let read = track.read_balance_or_base_at(frame);
                let prev = track.read_balance_or_base_at(frame.saturating_sub(1));
                LiveMixerValues {
                    balance: self.advance_value(read, prev, rate),
                    ..Default::default()
                }
            }
            MixerRecordingControl::Send(_) => LiveMixerValues::default(),
        }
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
        if !self.affects_send(track_id, send_index, return_buses, track) {
            return None;
        }
        let read = track.send_gain_at(send_index, frame);
        let prev = track.send_gain_at(send_index, frame.saturating_sub(1));
        self.advance_value(read, prev, rate)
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
            self.duration = rate.div_ceil(200).max(1);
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
        Some(gain) => track.recording_mix(gain),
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
        return track.recording_mix(gain);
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
        if !self.mixer_recording_ready(track, control) {
            return Err(Invalid("mixer recording target is unavailable"));
        }
        control.validate_value(value)?;
        // Preserve exact existing armed-gain path when explicitly armed for Gain.
        if control == MixerRecordingControl::Gain
            && self
                .revision
                .gain_recording_track()
                .is_some_and(|id| id.value() == track)
        {
            self.capture_gain.mixer_recording = LiveMixerState::default();
            self.scratch.mixer_recording = LiveMixerState::default();
            return self.set_gain_recording_override(track, value);
        }
        let track_id = self
            .revision
            .arrangement()
            .tracks()
            .iter()
            .find_map(|t| t.canonical_track_id().filter(|id| id.value() == track))
            .ok_or(Invalid("mixer recording track no longer exists"))?;
        if self.capture_gain.mixer_recording.track != Some(track_id)
            || self.capture_gain.mixer_recording.control != control
        {
            self.capture_gain.mixer_recording = LiveMixerState {
                track: Some(track_id),
                control,
                desired: Some(value),
                ..LiveMixerState::default()
            };
        } else {
            self.capture_gain.mixer_recording.desired = Some(value);
        }
        Ok(())
    }
    pub(crate) fn clear_mixer_recording_override(&mut self) {
        self.capture_gain.mixer_recording = LiveMixerState::default();
        self.scratch.mixer_recording = LiveMixerState::default();
    }
    pub(crate) fn release_mixer_recording_override(&mut self) {
        self.capture_gain.mixer_recording.desired = None;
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
        let expected = source.recording_mix(gain);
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
        let mut state = LiveMixerState {
            track: Some(track),
            control: MixerRecordingControl::Gain,
            desired: Some(1.0),
            ..LiveMixerState::default()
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
}
