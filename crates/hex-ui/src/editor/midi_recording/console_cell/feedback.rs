//! Per-cell feedback for the recorder and each pending handoff. The audio endpoint supplies
//! start and end frames. An edit receipt alone never means that playback joined.
mod clock;

use super::*;
use clock::{Clock, Cue};
use hex_project::ClipId;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) struct CellFeedback {
    generation: u64,
    track: TrackId,
    scene: SceneId,
    cue: Cue,
    notice: Option<(Option<ClipId>, Instant)>,
}

impl CellFeedback {
    pub(in crate::editor) fn label(self) -> String {
        match self.cue {
            Cue::Count(n) => format!("in {n}"),
            Cue::Preparing => "setup".into(),
            Cue::Starting(0) => "ready".into(),
            Cue::Starting(n) => format!("in {}.{}s", n / 10, n % 10),
            Cue::Recording => "rec".into(),
            Cue::Queued => "queued".into(),
            Cue::Finishing(n) => format!("end {}.{}s", n / 10, n % 10),
            Cue::Playing(_) => "▶ saving".into(),
            Cue::Joining => "sync".into(),
            Cue::Stopping => "stop".into(),
            Cue::Saved => "saved".into(),
            Cue::Fault => "check".into(),
        }
    }

    pub(in crate::editor) fn selector(self) -> &'static str {
        match self.cue {
            Cue::Count(_) | Cue::Starting(_) => "console-cell-starting",
            Cue::Preparing => "console-cell-preparing",
            Cue::Recording => "console-cell-recording",
            Cue::Queued | Cue::Finishing(_) => "console-cell-finishing",
            Cue::Playing(_) => "console-cell-playing-saving",
            Cue::Joining => "console-cell-joining",
            Cue::Stopping => "console-cell-stopping",
            Cue::Saved => "console-cell-saved",
            Cue::Fault => "console-cell-fault",
        }
    }

    pub(in crate::editor) fn glyph(self) -> &'static str {
        match self.cue {
            Cue::Count(_) | Cue::Starting(_) | Cue::Preparing => "…",
            Cue::Recording => "●",
            Cue::Queued | Cue::Finishing(_) => "→",
            Cue::Playing(_) | Cue::Joining => "▶",
            Cue::Stopping => "■",
            Cue::Saved => "✓",
            Cue::Fault => "!",
        }
    }

    pub(in crate::editor) fn phase(self) -> Option<f32> {
        match self.cue {
            Cue::Playing(n) => Some(f32::from(n) / 100.0),
            _ => None,
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn cell_feedback(
        &self,
        track: TrackId,
        scene: SceneId,
    ) -> Option<CellFeedback> {
        self.session_grid
            .cell_feedback
            .iter()
            .rev()
            .copied()
            .find(|f| {
                f.generation == self.project_generation && f.track == track && f.scene == scene
            })
    }

    // Only the settled badge expires by UI time. Playback and countdowns
    // are always recomputed from one device position, even after a long stall.
    pub(super) fn cell_result<S>(
        &mut self,
        take: CellRecording<S>,
        clip: Option<ClipId>,
        saved: bool,
    ) {
        let feedback = &mut self.session_grid.cell_feedback;
        feedback.retain(|f| (f.track, f.scene) != (take.track, take.scene));
        if feedback.iter().filter(|f| f.notice.is_some()).count()
            >= hex_engine::session_playback::MAX_RECORDED_TRACKS
            && let Some(oldest) = feedback.iter().position(|f| f.notice.is_some())
        {
            feedback.remove(oldest);
        }
        feedback.push(CellFeedback {
            track: take.track,
            scene: take.scene,
            generation: take.generation,
            cue: if saved { Cue::Saved } else { Cue::Fault },
            notice: Some((clip, Instant::now())),
        });
    }

    pub(in crate::editor) fn refresh_cell_feedback(&mut self) -> bool {
        let old = &self.session_grid.cell_feedback;
        if old.is_empty()
            && self.session_grid.cell_joins.is_empty()
            && self.active_recording_cell().is_none()
        {
            return false;
        }
        let mut new = Vec::with_capacity(old.len().max(self.session_grid.cell_joins.len() + 1));
        new.extend(old.iter().copied().filter(|f| {
            let Some((clip, at)) = f.notice else {
                return false;
            };
            f.generation == self.project_generation
                && at.elapsed() < Duration::from_secs(2)
                && self.state.as_ref().is_some_and(|s| {
                    s.project
                        .session_cell(f.track, f.scene)
                        .and_then(SessionCellContent::clip_id)
                        == clip
                })
        }));
        for take in &self.session_grid.cell_joins {
            new.push(CellFeedback {
                generation: take.generation,
                track: take.track,
                scene: take.scene,
                cue: self.cell_cue(Some(take.step)),
                notice: None,
            });
        }
        for (track, scene) in self
            .active_recording_cell()
            .into_iter()
            .chain(self.scene_print())
        {
            new.push(CellFeedback {
                generation: self.project_generation,
                track,
                scene,
                cue: self.cell_cue(None),
                notice: None,
            });
        }
        let queued = self
            .midi_editor
            .recorder
            .next_cell
            .as_ref()
            .zip(self.midi_editor.recorder.target_track())
            .or_else(|| {
                self.recording
                    .audio
                    .next_cell
                    .as_ref()
                    .zip(self.recording.audio.cell().map(|(track, _)| track))
            });
        if let Some(((scene, cut), track)) = queued
            && cut.pending()
        {
            new.push(CellFeedback {
                generation: self.project_generation,
                track,
                scene: *scene,
                cue: Cue::Queued,
                notice: None,
            });
        }
        if *old == new {
            return false;
        }
        self.session_grid.cell_feedback = new;
        true
    }

    fn cell_cue(&self, join: Option<join::Join>) -> Cue {
        let step = self.session_grid.cell_recording.map(|t| t.step);
        if join.is_none() && matches!(step, Some(Step::Begin { .. })) {
            return self.count_remaining().map_or(Cue::Preparing, Cue::Count);
        }
        let Some(audio) = self.audio.as_ref() else {
            return Cue::Fault;
        };
        let Some(status) = audio.control.status() else {
            return Cue::Fault;
        };
        let mut clock = Clock {
            frame: status.performance_frame.load(Acquire),
            rate: audio.sample_rate,
            beat: None,
        };
        let Some(cell) = join
            .map(|j| j.cell)
            .or_else(|| step.and_then(Step::reservation))
        else {
            return if self.cell_take_prepares() {
                clock.start(audio.control.pending_console_punch())
            } else {
                Cue::Recording
            };
        };
        use hex_audio::sample_recording::ConsoleFinish;
        match audio.control.console_finish(cell) {
            ConsoleFinish::Stopping => Cue::Stopping,
            ConsoleFinish::Stopped => Cue::Joining,
            ConsoleFinish::Recording => Cue::Recording,
            ConsoleFinish::Queued => {
                let end = audio.control.console_boundary_for(cell);
                if end.is_some_and(|(cut, _)| clock.frame >= cut)
                    && let Some(position) = self.performance_position()
                {
                    clock.frame = position.frame;
                    clock.beat = Some(position.beat.raw());
                }
                clock.finish(
                    join.map_or_else(|| audio.control.console_punch(), |j| j.punch),
                    end,
                )
            }
        }
    }
}
