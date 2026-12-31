//! Lock the input order to the visible project columns, independently of
//! the order in which the user armed them. Keep one stream for all pairs.
use super::*;
use hex_audio::input_capture::{MAX_INPUT_PAIRS, PreparedSceneInput, SceneInputSetup};
use hex_audio::input_devices::InputDeviceId;

#[derive(PartialEq)]
pub(super) struct Plan {
    pub(super) generation: u64,
    pub(super) scene: SceneId,
    pub(super) rate: u32,
    pub(super) leader: TrackId,
    pub(super) midi: bool,
    pub(super) print: Option<Print>,
    pub(super) physical: Vec<(TrackId, bool)>,
    input: Option<InputDeviceId>,
}

#[derive(PartialEq)]
pub(super) struct Print {
    pub(super) track: TrackId,
    pub(super) inputs: Vec<(OutputCaptureId, f32)>,
}

impl Plan {
    pub(super) fn audio(&self) -> impl Iterator<Item = TrackId> + '_ {
        self.print
            .iter()
            .map(|p| p.track)
            .chain(self.physical.iter().map(|p| p.0))
    }
    pub(super) fn tracks(&self) -> impl Iterator<Item = TrackId> + '_ {
        self.midi
            .then_some(self.leader)
            .into_iter()
            .chain(self.audio())
    }
    pub(super) fn count(&self) -> usize {
        usize::from(self.midi) + usize::from(self.print.is_some()) + self.physical.len()
    }
}

impl EditorView {
    pub(super) fn scene_plan(&self, scene: SceneId) -> Result<Plan, &'static str> {
        let state = self.state.as_ref().ok_or("open a project to record")?;
        let project = &state.project;
        if !project.scenes().iter().any(|row| row.id() == scene) {
            return Err("the recording scene changed");
        }
        let mut instrument = None;
        let mut print = None;
        let mut physical = Vec::new();
        for t in project
            .tracks()
            .iter()
            .filter(|t| self.is_track_armed(t.id()))
        {
            let id = t.id();
            if t.is_group() {
                return Err("select audio tracks or an instrument to record");
            }
            if project.session_cell(id, scene).is_some() {
                return Err("select a scene with empty cells on every armed track");
            }
            if let Some(device) = t.instrument() {
                if device.bypassed() {
                    return Err("enable the armed instrument before recording");
                }
                if instrument.replace(id).is_some() {
                    return Err("arm one instrument for a scene recording");
                }
                continue;
            }
            let inputs = crate::editor::audio_recording::routed::inputs(project, id);
            if !inputs.is_empty() {
                if print.replace(Print { track: id, inputs }).is_some() {
                    return Err("arm one routed print for a scene recording");
                }
                continue;
            }
            if physical.len() == MAX_INPUT_PAIRS {
                return Err("arm up to four stereo interface tracks");
            }
            let monitor = match t.input_monitoring() {
                hex_project::InputMonitoring::In => true,
                hex_project::InputMonitoring::Auto => self.recording.audio.software_monitor,
                hex_project::InputMonitoring::Off => false,
            };
            physical.push((id, monitor));
        }
        let leader = instrument
            .or_else(|| print.as_ref().map(|p| p.track))
            .or_else(|| physical.first().map(|p| p.0))
            .ok_or("arm tracks for scene recording")?;
        let plan = Plan {
            generation: self.project_generation,
            scene,
            leader,
            midi: instrument.is_some(),
            print,
            rate: project.sample_rate(),
            input: if physical.is_empty() {
                None
            } else {
                self.recording.audio.selected_input_id()
            },
            physical,
        };
        let count = plan.count();
        if count < 2
            || count
                != self
                    .recording
                    .mode
                    .armed_tracks_for(self.project_generation)
                    .count()
        {
            return Err("arm at least two available tracks before recording a scene");
        }
        if self.session_grid.cell_joins.len() + count
            > hex_engine::session_playback::MAX_RECORDED_TRACKS
            || self
                .audio
                .as_ref()
                .and_then(|a| a.control.console_capacity())
                .is_none_or(|c| c.free_loops < count)
        {
            return Err("wait for enough recording slots for every armed track");
        }
        Ok(plan)
    }

    pub(in crate::editor::midi_recording::console_cell) fn prepare_scene_inputs(
        &mut self,
    ) -> Result<bool, String> {
        let Some(scene) = self.midi_editor.recorder.scene.as_ref() else {
            return Ok(true);
        };
        let plan = self.scene_plan(scene.plan.scene)?;
        if plan != scene.plan {
            return Err("armed tracks or input assignments changed".into());
        }
        if plan.physical.is_empty() || scene.prepared.is_some() {
            return Ok(true);
        }
        if self.recording.audio.waiting_for_monitor_retirement() {
            return Ok(false);
        }
        let Some(scene) = self.midi_editor.recorder.scene.as_mut() else {
            return Err("recording was cancelled".into());
        };
        if scene.setup.is_none() {
            let pairs: Vec<_> = plan
                .physical
                .iter()
                .enumerate()
                .map(|(i, (_, monitor))| (i as u16, *monitor))
                .collect();
            scene.setup = Some(open_input(&plan, &pairs)?);
            self.status = "preparing the armed interface pairs".into();
        }
        let Some(setup) = scene.setup.as_mut() else {
            return Ok(false);
        };
        let ready = match setup.try_recv() {
            Err(TryRecvError::Empty) => return Ok(false),
            Err(TryRecvError::Disconnected) => {
                return Err("scene interface setup disconnected".into());
            }
            Ok(result) => result?,
        };
        if !plan.accepts(&ready) {
            return Err("the interface cannot supply every selected input and monitor".into());
        }
        scene.setup = None;
        scene.prepared = Some(ready);
        Ok(true)
    }
}

impl Plan {
    fn accepts(&self, ready: &PreparedSceneInput) -> bool {
        let (id, format) = ready.input.source();
        self.input.as_ref().is_none_or(|selected| selected == id)
            && format.sample_rate == self.rate
            && usize::from(format.channels) / 2 >= self.physical.len()
            && ready
                .monitors
                .iter()
                .map(Option::is_some)
                .eq(self.physical.iter().map(|p| p.1))
    }
}

#[cfg(not(test))]
fn open_input(plan: &Plan, pairs: &[(u16, bool)]) -> Result<SceneInputSetup, String> {
    hex_audio::input_capture::spawn_scene_input_setup(plan.rate, plan.input.clone(), pairs)
        .map_err(|why| format!("could not prepare scene input · {why}"))
}

#[cfg(test)]
fn open_input(_: &Plan, _: &[(u16, bool)]) -> Result<SceneInputSetup, String> {
    Err("no test interface is available".into())
}
