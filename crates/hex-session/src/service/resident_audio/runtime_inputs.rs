//! Fixed control-side input bindings, independent of any player, factory or source bank.
//! Candidate construction never cancels shared clients. Only accepted canonical replacement
//! retires invalid selections; actual callback installation handles matching client rebinding.
use super::*;
use hex_engine::{live_expression::LiveExpressionInput, tuning_audition::TuningAuditionInput};
use hex_live_input::ComputerKeyboardInput;

pub(in crate::service) const LIVE_EXPRESSION_UNSUPPORTED: &str =
    "this instrument does not accept live controller input";

#[derive(Clone, Copy)]
pub(in crate::service) enum RequiredInput {
    Keyboard,
    Audition,
    Expression,
}

/// Only inputs on the Arrangement graph share its per-graph limit.
#[derive(Clone, Copy, Default)]
pub(super) struct InputAllowance {
    pub(super) arrangement: usize,
    pub(super) monitor: usize,
}

#[derive(Clone, Default)]
pub(in crate::service) struct RuntimeInputs {
    pub(in crate::service) version: u64,
    pub(in crate::service) keyboard: Option<(hex_project::TrackId, Arc<ComputerKeyboardInput>)>,
    pub(in crate::service) audition: Option<Arc<TuningAuditionInput>>,
    pub(in crate::service) expression: Option<Arc<LiveExpressionInput>>,
}
impl RuntimeInputs {
    pub(in crate::service) fn capture_bytes(&self) -> Result<usize, SessionError> {
        let mut bytes = std::mem::size_of::<Self>();
        for extra in [
            self.keyboard
                .as_ref()
                .map_or(0, |(_, input)| input.control_storage_bytes()),
            self.audition.as_ref().map_or(0, |_| {
                std::mem::size_of::<TuningAuditionInput>() + 2 * std::mem::size_of::<usize>()
            }),
            self.expression.as_ref().map_or(0, |_| {
                std::mem::size_of::<LiveExpressionInput>() + 2 * std::mem::size_of::<usize>()
            }),
        ] {
            bytes = bytes
                .checked_add(extra)
                .ok_or(SessionError::Invalid("runtime input capture overflow"))?;
        }
        Ok(bytes)
    }
    pub(super) fn allowance(&self, snapshot: &Snapshot) -> Result<InputAllowance, SessionError> {
        let keyboard = self
            .keyboard
            .as_ref()
            .map_or(0, |(_, input)| input.runtime_storage_limit_on_control());
        let monitor = Playback::paused_source_monitor_allowance_on_control(
            &snapshot.prepared,
            Some(&snapshot.resources),
        )?;
        let arrangement = keyboard
            .checked_add(if self.audition.is_some() {
                hex_engine::tuning_audition::MAX_TUNING_AUDITION_STORAGE_BYTES
            } else {
                0
            })
            .and_then(|bytes| bytes.checked_add(std::mem::size_of::<Self>()))
            .and_then(|bytes| {
                bytes.checked_add(self.expression.as_ref().map_or(0, |_| {
                    std::mem::size_of::<LiveExpressionInput>() + 2 * std::mem::size_of::<usize>()
                }))
            })
            .ok_or(SessionError::Invalid("runtime input allowance overflow"))?;
        Ok(InputAllowance {
            arrangement,
            monitor,
        })
    }
    // A selection update, including invalidation by an ordinary edit, must invalidate a captured
    // seek even when the authored project revision did not change. Physical note words do not.
    pub(in crate::service) fn selected_after(
        &mut self,
        previous: &Self,
    ) -> Result<(), SessionError> {
        if let (Some((track, input)), Some((old_track, old_input))) =
            (&self.keyboard, &previous.keyboard)
            && track != old_track
            && Arc::ptr_eq(input, old_input)
        {
            return Err(SessionError::Invalid(
                "a different keyboard track requires a fresh input client",
            ));
        }
        self.version = if self.same_selection(previous) {
            previous.version
        } else {
            previous
                .version
                .checked_add(1)
                .ok_or(SessionError::Invalid("runtime input version exhausted"))?
        };
        Ok(())
    }
    pub(in crate::service) fn same_selection(&self, other: &Self) -> bool {
        let keyboard = match (&self.keyboard, &other.keyboard) {
            (None, None) => true,
            (Some((a_track, a)), Some((b_track, b))) => a_track == b_track && Arc::ptr_eq(a, b),
            _ => false,
        };
        fn same<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
            match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
        }
        keyboard
            && same(&self.audition, &other.audition)
            && same(&self.expression, &other.expression)
    }
    pub(in crate::service) fn satisfies(&self, requested: &Self, required: RequiredInput) -> bool {
        match required {
            RequiredInput::Keyboard => match (&self.keyboard, &requested.keyboard) {
                (Some((a_track, a)), Some((b_track, b))) => a_track == b_track && Arc::ptr_eq(a, b),
                _ => false,
            },
            RequiredInput::Audition => self
                .audition
                .as_ref()
                .zip(requested.audition.as_ref())
                .is_some_and(|(a, b)| Arc::ptr_eq(a, b)),
            RequiredInput::Expression => self
                .expression
                .as_ref()
                .zip(requested.expression.as_ref())
                .is_some_and(|(a, b)| Arc::ptr_eq(a, b)),
        }
    }
    /// Why `attach` dropped the required input, for an honest refusal.
    pub(in crate::service) fn unbound_reason(
        &self,
        project: &Project,
        playback: &Playback,
        required: RequiredInput,
    ) -> &'static str {
        match required {
            RequiredInput::Expression => match &self.expression {
                None => "controller input was not requested",
                Some(input) if input.is_cancelled() => "controller input was cancelled",
                Some(input)
                    if !project
                        .track(input.track)
                        .and_then(hex_project::Track::instrument)
                        .is_some_and(|device| {
                            device.id() == input.instrument && !device.bypassed()
                        }) =>
                {
                    "controller input track has no active instrument"
                }
                Some(input) if !playback.live_expression_supported_on_control(input.track) => {
                    LIVE_EXPRESSION_UNSUPPORTED
                }
                Some(_) => "controller input could not bind to the current audio",
            },
            RequiredInput::Keyboard => match &self.keyboard {
                Some((_, input)) if input.is_cancelled() => "computer keyboard input was cancelled",
                Some((track, _)) => keyboard_unavailable_reason(project, playback, *track)
                    .unwrap_or("computer keyboard input could not bind to the current audio"),
                None => "computer keyboard input could not bind to the current audio",
            },
            RequiredInput::Audition => "tuning audition input was cancelled",
        }
    }
    /// Hardware notes and expression can use one keyboard selection. Keep
    /// independent expression clients and let attachment drop the optional
    /// lease on instruments that can only receive notes.
    pub(in crate::service) fn pair_keyboard_expression(
        &mut self,
        project: &Project,
        generation: u64,
        track: hex_project::TrackId,
        input: &ComputerKeyboardInput,
    ) -> Option<Arc<LiveExpressionInput>> {
        if !input.is_output_bound() || input.live_notes().is_none() {
            return None;
        }
        if let Some(old) = &self.expression {
            let switching = old.track != track
                && self
                    .keyboard
                    .as_ref()
                    .is_some_and(|(previous, keys)| *previous == old.track && keys.is_cancelled());
            if !switching && !old.is_cancelled() {
                return None;
            }
        }
        let instrument = project.track(track)?.instrument()?;
        let lease = Arc::new(LiveExpressionInput::new(generation, track, instrument.id()));
        self.expression = Some(Arc::clone(&lease));
        Some(lease)
    }

    pub(in crate::service) fn attach(
        &mut self,
        project: &Project,
        playback: &mut Playback,
        resources: &hex_engine::native_device_resources::PreparedDeviceResources,
    ) -> Result<(), SessionError> {
        if let Some((track, input)) = &self.keyboard {
            let valid = !input.is_cancelled()
                && keyboard_unavailable_reason(project, playback, *track).is_none();
            if valid {
                playback.prepare_computer_keyboard(project, *track, Arc::clone(input))?;
            } else {
                self.keyboard = None;
            }
        }
        if let Some(input) = &self.expression {
            let valid = !input.is_cancelled()
                && project
                    .track(input.track)
                    .and_then(hex_project::Track::instrument)
                    .is_some_and(|device| device.id() == input.instrument && !device.bypassed())
                && playback.live_expression_supported_on_control(input.track);
            if valid {
                playback.prepare_live_expression(project, Arc::clone(input))?;
            } else {
                self.expression = None;
            }
        }
        if let Some(input) = &self.audition {
            if input.is_cancelled() {
                self.audition = None;
            } else {
                playback.prepare_tuning_audition(project, Arc::clone(input))?;
            }
        }
        playback.prepare_resident_paused_source_monitor(Some(resources))?;
        Ok(())
    }
    pub(in crate::service) fn cancel_retired_from(&self, old: &Self) {
        if let Some((_, input)) = &old.keyboard
            && !self
                .keyboard
                .as_ref()
                .is_some_and(|(_, next)| Arc::ptr_eq(input, next))
        {
            input.cancel();
        }
        if let Some(input) = &old.expression
            && !self
                .expression
                .as_ref()
                .is_some_and(|next| Arc::ptr_eq(input, next))
        {
            input.cancel();
        }
        if let Some(input) = &old.audition
            && !self
                .audition
                .as_ref()
                .is_some_and(|next| Arc::ptr_eq(input, next))
        {
            input.cancel();
        }
    }
}

// An unavailable hosted instrument keeps its authored identity in the project
// but has no keyboard endpoint in this candidate. Retire the optional client
// only after acceptance, just like bypass or removal.
fn keyboard_unavailable_reason(
    project: &Project,
    playback: &Playback,
    track: hex_project::TrackId,
) -> Option<&'static str> {
    let Some(device) = project
        .track(track)
        .and_then(hex_project::Track::instrument)
        .filter(|device| !device.bypassed())
    else {
        return Some("computer keyboard track has no active instrument");
    };
    (device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID
        && playback
            .foreign_instrument_binding_on_control(track, device.id())
            .is_none())
    .then_some("computer keyboard vst3 instrument is unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor, TrackCommand, TrackDeviceSlot};

    #[test]
    fn unavailable_vst3_keyboard_does_not_block_recovery_or_cancel_before_acceptance() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let state = hex_plugin_state::encode(hex_plugin_state::State {
            identity: hex_plugin_state::Identity {
                class: hex_plugin_state::ClassId::new([1; 16]).unwrap(),
                binary: hex_plugin_state::BinaryIdentity {
                    executable_sha256: [2; 32],
                    info_sha256: [3; 32],
                },
            },
            component: Some(b"keys"),
            controller: None,
        })
        .unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state,
            }))
            .unwrap()
        else {
            panic!("expected track")
        };
        let project = editor.project();
        let id = project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id()
            .value();
        let devices = [(
            hex_engine::ProcessorChainOwner::Track(track.value()),
            id,
            true,
            hex_lattice_contract::VST3_DEVICE_TYPE_ID,
            hex_lattice_contract::ForeignProcessorBinding {
                root: 1,
                instance: id,
                graph: 1,
                epoch: 1,
            },
        )];
        let resources = PreparedDeviceResources::prepare_on_control(
            &Default::default(),
            project,
            1024 * 1024,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let input = Arc::new(ComputerKeyboardInput::default());
        let current = RuntimeInputs {
            keyboard: Some((track, Arc::clone(&input))),
            ..Default::default()
        };
        for available in [true, false] {
            let revision = hex_engine::AudioCandidateEffects::with_test_foreign_devices(
                if available { &devices } else { &[] },
                std::num::NonZeroU64::MIN,
                7,
                |effects| {
                    effects.prepare_registered_revision(
                        project,
                        &Default::default(),
                        hex_engine::PreparedDeviceResourcesInputs {
                            sine_table: Arc::new(hex_devices::SineTable::new()),
                            previous_session: None,
                            transforms: &Default::default(),
                            resources: &resources,
                            max_scan_frames: 1024,
                            cancel: &Default::default(),
                        },
                        None,
                    )
                },
            )
            .unwrap();
            let mut playback =
                Playback::try_from_prepared_with_device_resources(Arc::new(revision), &resources)
                    .unwrap();
            let mut next = current.clone();
            next.attach(project, &mut playback, &resources).unwrap();
            assert_eq!(next.satisfies(&current, RequiredInput::Keyboard), available);
            if !available {
                assert_eq!(
                    current.unbound_reason(project, &playback, RequiredInput::Keyboard),
                    "computer keyboard vst3 instrument is unavailable"
                );
            }
            assert!(!input.is_cancelled());
            next.cancel_retired_from(&current);
            assert_eq!(input.is_cancelled(), !available);
        }
    }
}
