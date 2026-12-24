//! Exercise compensated Play and the first running graph handoff before a device owns the executor.
use super::{PARALLEL_WAVE_MIN_TASKS, WaveExecutor};
use crate::{Invalid, PlaybackAction, PlaybackCommand, PreparedRevision, playback::Playback};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{Created, DeviceCommand, Editor, Project, TrackCommand};
use std::sync::Arc;

/// Render silent blocks on control before and after a graph handoff.
/// A limiter supplies lookahead and EQ supplies independent zero-delay
/// chains for one parallel wave per block.
/// No project media, live processors or transport state cross this boundary.
pub fn prime_playback_on_control(rate: u32, wave: &mut dyn WaveExecutor) -> Result<(), Invalid> {
    let mut editor = Editor::new(Project::new(rate)?, 1)?;
    for index in 0..PARALLEL_WAVE_MIN_TASKS {
        let Created::Track(track) = editor.execute(
            TrackCommand::AddTrack {
                name: "warmup".into(),
            }
            .into(),
        )?
        else {
            return Err(Invalid("could not prepare playback warmup track"));
        };
        let state = if index == 0 {
            hex_devices::limiter::DEFINITION.default_state()
        } else {
            hex_devices::eq::EQ_DEFINITION.default_state()
        }
        .map_err(|_| Invalid("could not prepare playback warmup effect"))?;
        editor.execute(
            DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }
            .into(),
        )?;
    }
    let revision = PreparedRevision::prepare(
        editor.project(),
        &Default::default(),
        Arc::new(hex_devices::SineTable::new()),
        None,
    )?;
    let revision = Arc::new(revision);
    let mut playback = Playback::try_from_prepared_with_session(Arc::clone(&revision))
        .map_err(|_| Invalid("could not prepare playback warmup"))?;
    playback
        .try_apply_declicked_action(PlaybackAction::Transport(PlaybackCommand::PlayFrom(1)))
        .map_err(|_| Invalid("could not start playback warmup"))?;
    playback.render_with_wave_executor(&mut [[0.0; 2]; 128], wave)?;

    // The first import during playback also transfers live device history
    // and compensation. Only the immutable preparation is shared.
    let mut next = Playback::try_from_prepared_with_session(revision)
        .map_err(|_| Invalid("could not prepare handoff warmup"))?;
    next.try_inherit_runtime_from(&mut playback)
        .map_err(|_| Invalid("could not transfer playback warmup"))?;
    next.render_with_wave_executor(&mut [[0.0; 2]; 128], wave)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SerialWaveExecutor;

    #[test]
    fn priming_rejects_an_invalid_rate_and_leaves_the_executor_reusable() {
        let mut executor = SerialWaveExecutor::new(PARALLEL_WAVE_MIN_TASKS);
        assert!(prime_playback_on_control(0, &mut executor).is_err());
        prime_playback_on_control(44_100, &mut executor).unwrap();
        prime_playback_on_control(96_000, &mut executor).unwrap();
    }
}
