//! The direct Arrangement input stays open between arming and the punch.
//! Only the setup worker owns the stream. The editor holds its one-shot claim.
use super::{EditorMode, EditorView, InputDeviceId, NATIVE_RECORDING_SUPPORTED, Recorder};
use hex_audio::input_capture::ArmedInput;

#[derive(Clone, PartialEq, Eq)]
struct Target {
    generation: u64,
    track: hex_project::TrackId,
    output: u64,
    rate: u32,
    device: Option<InputDeviceId>,
    monitor: bool,
}

pub(super) struct Armed {
    target: Target,
    owner: Result<ArmedInput, String>,
    ready: bool,
}

impl Armed {
    pub(super) fn needs_poll(&self) -> bool {
        self.owner.is_ok()
    }
}

impl Recorder {
    fn open_for_arm(&mut self, target: &Target) -> Result<ArmedInput, String> {
        #[cfg(test)]
        {
            let _ = target;
            self.fixture_arm
                .take()
                .ok_or_else(|| "no test input available".into())
        }
        #[cfg(not(test))]
        ArmedInput::prepare(target.rate, target.device.clone(), target.monitor)
            .map_err(|error| error.to_string())
    }

    pub(super) fn shutdown_arm(&mut self, remaining: std::time::Duration) -> bool {
        self.armed_input
            .take()
            .is_none_or(|armed| match armed.owner {
                Ok(mut owner) => owner.shutdown(remaining),
                Err(_) => true,
            })
    }

    pub(super) fn claim_arm(&mut self) -> Result<ArmedInput, String> {
        self.armed_input
            .take()
            .ok_or("audio input is not ready")?
            .owner
    }
}

impl EditorView {
    pub(in crate::editor) fn armed_interface(&self) -> Option<hex_project::TrackId> {
        if self.mode != EditorMode::Arrangement || !NATIVE_RECORDING_SUPPORTED {
            return None;
        }
        let track = self
            .recording
            .audio
            .armed_track_for(self.project_generation)?;
        let project = &self.state.as_ref()?.project;
        (project.track(track).is_some()
            && super::super::track_io::audio_inputs(project, track)
                .next()
                .is_none())
        .then_some(track)
    }

    fn arm_target(&self) -> Option<Target> {
        let recorder = &self.recording.audio;
        if recorder.blocks_edits()
            || recorder.paused_input.pending()
            || recorder.retiring_monitor_output.is_some()
            || self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
            || self.persistence.opening_project
        {
            return None;
        }
        let track = self.armed_interface()?;
        let audio = self.audio.as_ref()?;
        let monitor = match self
            .state
            .as_ref()?
            .project
            .track(track)?
            .input_monitoring()
        {
            hex_project::InputMonitoring::In => true,
            hex_project::InputMonitoring::Auto => recorder.software_monitor,
            hex_project::InputMonitoring::Off => false,
        };
        Some(Target {
            generation: self.project_generation,
            track,
            output: audio.control.output_identity()?,
            rate: audio.sample_rate,
            device: recorder.selected_input_id(),
            monitor,
        })
    }

    pub(super) fn tick_armed_input(&mut self) -> bool {
        let target = self.arm_target();
        let recorder = &mut self.recording.audio;
        let mut changed = false;
        if recorder.armed_input.as_ref().map(|a| &a.target) != target.as_ref() {
            recorder.armed_input = None;
            if let Some(target) = target {
                let owner = recorder.open_for_arm(&target);
                recorder.armed_input = Some(Armed {
                    target,
                    owner,
                    ready: false,
                });
            }
            changed = true;
        }
        if let Some(armed) = recorder.armed_input.as_mut()
            && let Ok(owner) = &mut armed.owner
        {
            match owner.poll() {
                Ok(ready) => {
                    changed |= ready != armed.ready;
                    armed.ready = ready;
                }
                Err(reason) => {
                    armed.owner = Err(reason);
                    armed.ready = false;
                    changed = true;
                }
            }
        }
        changed
    }

    pub(in crate::editor) fn interface_ready(&self) -> Result<bool, String> {
        let Some(armed) = self.recording.audio.armed_input.as_ref() else {
            return Ok(false);
        };
        if self.arm_target().as_ref() != Some(&armed.target) {
            return Ok(false);
        }
        match &armed.owner {
            Ok(_) => Ok(armed.ready),
            Err(error) => Err(format!("audio input unavailable · {error}")),
        }
    }
}
