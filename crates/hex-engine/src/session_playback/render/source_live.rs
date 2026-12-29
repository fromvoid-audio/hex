//! One selected input scheduler feeds the existing source receiver. Scheduling
//! happens before source synthesis; no keyboard-owned mutable pair is rendered.
use super::*;

impl SessionPlayback {
    pub(super) fn authored_source_voices(
        &self,
        receiver: usize,
    ) -> Result<usize, SessionPlaybackError> {
        self.revision
            .source_routing()
            .contributors(receiver)
            .iter()
            .try_fold(0usize, |sum, &contributor| {
                sum.checked_add(self.source_voice_envelope(usize::from(contributor)))
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)
            })
    }

    pub(super) fn source_input_receiver(&self) -> Option<usize> {
        let keyboard = self
            .live_input
            .computer_keyboard
            .as_ref()
            .filter(|keyboard| keyboard.is_source_input())?;
        let track = self
            .route_state
            .routes
            .iter()
            .position(|route| route.id == keyboard.track())?;
        // A group plays its own instrument live without contributing notes.
        let routing = self.revision.source_routing();
        routing
            .receiver_index(track)
            .filter(|&receiver| receiver == track || routing.contributes(track))
    }
}

pub(super) struct SourceLiveInput<'a, 't> {
    pub(super) revision: &'a PreparedRevision,
    pub(super) keyboard: Option<&'a mut crate::live_keyboard_runtime::ComputerKeyboardRuntime>,
    pub(super) source: Option<&'a mut MutableInstrumentTrackRuntime>,
    pub(super) onsets: &'a mut MutableOnsetBuffer,
    pub(super) events: &'a mut Vec<hex_lattice::NativeInstrumentEvent>,
    pub(super) authored: usize,
    pub(super) performance: u64,
    pub(super) timing: &'a crate::prepared_tempo::SessionTimingView<'t>,
    pub(super) playing: bool,
    pub(super) parameter_values: Option<&'a dyn hex_lattice::NativeParameterAutomation>,
    pub(super) pending: Option<super::super::PendingSharedLive>,
}

pub(super) fn render_source_live_input(
    input: SourceLiveInput<'_, '_>,
    output: &mut [Frame],
) -> Result<(), SessionPlaybackError> {
    let SourceLiveInput {
        revision,
        keyboard,
        source,
        onsets,
        events,
        authored,
        performance,
        timing,
        playing,
        parameter_values,
        pending,
    } = input;
    // A disconnected receiver must not borrow the previous track's events.
    events.clear();
    if source.is_some() && output.len() > 256 {
        return Err(SessionPlaybackError::InvalidCommand);
    }
    let keyboard = keyboard.ok_or(SessionPlaybackError::InvalidCommand)?;
    let input = keyboard
        .source_input_id()
        .ok_or(SessionPlaybackError::InvalidCommand)?;
    let enabled = revision
        .arrangement()
        .tracks()
        .iter()
        .find(|track| track.canonical_track_id() == Some(keyboard.track()))
        .is_some_and(|track| track.receives_source_audio() || track.source_input_enabled());
    if let Some(source) = source.as_ref() {
        keyboard.set_source_capacity(source.live_input_voice_capacity(input, authored));
        keyboard.reclaim_audition_releases(source, input);
    }
    let release = keyboard.take_source_input_release();
    let clock = keyboard
        .musical_clock(timing, performance, playing)
        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
    keyboard
        .render(output, Some(&clock))
        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
    if let Some(source) = source {
        if release {
            source
                .release_live_input(input)
                .map_err(|error| error.render_error())?;
        }
        if enabled {
            source
                .stage_live_events(input, keyboard.source_input_events(), None)
                .map_err(|error| error.render_error())?;
            if let Some(pending) =
                pending.filter(|pending| pending.input == input && pending.frame == performance)
                && let Some(event) = keyboard.muted_source_onset_event(pending.token)
            {
                source
                    .stage_live_events(input, std::slice::from_ref(&event), Some(pending.token))
                    .map_err(|error| error.render_error())?;
                keyboard.clear_muted_source_onset(pending.token);
            } else if !playing {
                // Stopped monitoring keeps its existing no-chase policy.
                keyboard.clear_muted_source_onsets();
            }
        } else {
            for index in 0..keyboard.source_input_events().len() {
                let event = keyboard.source_input_events()[index];
                if let hex_lattice::NativeInstrumentEvent::NoteOn { occurrence_id, .. } = event {
                    keyboard.mark_muted_source_onset(occurrence_id);
                    continue;
                }
                source
                    .stage_live_events(input, std::slice::from_ref(&event), None)
                    .map_err(|error| error.render_error())?;
            }
        }
        if !playing {
            onsets.clear();
            let source_clock = source
                .source_monitor_clock(
                    timing
                        .frame_to_beat(performance)
                        .map_err(|_| SessionPlaybackError::TempoConversion)?
                        .raw(),
                    timing
                        .tempo_micro_bpm_at_frame(performance)
                        .ok_or(SessionPlaybackError::TempoConversion)?,
                    timing.sample_rate(),
                )
                .map_err(|error| error.render_error())?;
            source
                .process_source_segment(
                    performance,
                    output,
                    onsets,
                    events,
                    crate::mutable_instrument::SegmentHostInputs {
                        clock: Some(&source_clock),
                        automation: parameter_values,
                        ..Default::default()
                    },
                    None,
                )
                .map_err(|error| error.render_error())?;
        }
    }
    Ok(())
}
