//! Preserve each lane's point type and stage the whole selection as one undo step.
use super::*;
use hex_project::{AutomationCommand, Command};
use hex_session::automation_pass::AutomationPassCommit;

#[derive(Clone, PartialEq)]
pub(in super::super) enum Curve {
    Device(Target, Vec<AutomationPoint>),
    Volume(TrackId, Vec<GainPoint>),
}

impl Curve {
    pub(super) fn read(
        lane: Lane,
        project: &Project,
        generation: u64,
    ) -> Result<Self, &'static str> {
        match lane {
            Lane::Device(target) => {
                target
                    .current(project, generation)
                    .ok_or("automation lane has changed")?;
                let data = target.lane(project);
                if data.is_some_and(|lane| !lane.touch.is_empty()) {
                    return Err("clear recorded automation before editing this selection");
                }
                Ok(Self::Device(
                    target,
                    data.map(|lane| lane.points.clone()).unwrap_or_default(),
                ))
            }
            Lane::Volume(id) => {
                let track = project.track(id).ok_or("volume lane has changed")?;
                if !track.gain_lane().spans().is_empty() {
                    return Err("clear recorded volume before editing this selection");
                }
                Ok(Self::Volume(id, track.gain_envelope().to_vec()))
            }
        }
    }

    fn command(&self) -> Command {
        match self {
            Self::Device(target, points) => match target.inside {
                Some(track) => AutomationCommand::ReplaceGroupDeviceAutomation {
                    track,
                    device: target.device,
                    target: target.kind,
                    points: points.clone(),
                },
                None => AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: target.device,
                    target: target.kind,
                    points: points.clone(),
                },
            },
            Self::Volume(track, points) => AutomationCommand::ReplaceTrackGainEnvelope {
                track: *track,
                points: points.clone(),
            },
        }
        .into()
    }

    pub(super) fn retain(&mut self, keep: impl Fn(BeatTime) -> bool) {
        match self {
            Self::Device(_, points) => points.retain(|p| keep(p.beat)),
            Self::Volume(_, points) => points.retain(|p| keep(p.beat)),
        }
    }

    pub(super) fn empty(&self) -> bool {
        match self {
            Self::Device(_, points) => points.is_empty(),
            Self::Volume(_, points) => points.is_empty(),
        }
    }

    fn paste(
        &mut self,
        copied: &Self,
        source: &Span,
        dest: &Span,
        insert: bool,
    ) -> Result<(), &'static str> {
        if !insert {
            self.retain(|beat| !dest.contains(beat));
        }
        let offset = |beat: BeatTime, delta| {
            beat.raw()
                .checked_add(delta)
                .map(BeatTime::from_raw)
                .ok_or("automation range exceeds the timeline")
        };
        let shift = |beat: &mut BeatTime| -> Result<(), &'static str> {
            if insert && *beat >= dest.start {
                *beat = offset(*beat, dest.duration())?;
            }
            Ok(())
        };
        match (self, copied) {
            (Self::Device(_, points), Self::Device(_, copy)) => {
                for p in points.iter_mut() {
                    shift(&mut p.beat)?;
                }
                for p in copy {
                    points.push(AutomationPoint {
                        beat: offset(dest.start, p.beat.raw() - source.start.raw())?,
                        ..*p
                    });
                }
                points.sort_by_key(|p| p.beat);
            }
            (Self::Volume(_, points), Self::Volume(_, copy)) => {
                for p in points.iter_mut() {
                    shift(&mut p.beat)?;
                }
                for p in copy {
                    points.push(GainPoint {
                        beat: offset(dest.start, p.beat.raw() - source.start.raw())?,
                        ..*p
                    });
                }
                points.sort_by_key(|p| p.beat);
            }
            _ => return Err("automation clipboard belongs to different lanes"),
        }
        Ok(())
    }
}

pub(in super::super) struct CopyBuffer {
    span: Span,
    curves: Vec<Curve>,
}

pub(in super::super) struct PendingGroup {
    pub(in super::super) receipt: Receipt,
    generation: u64,
    revision: u64,
    pub(super) curves: Vec<Curve>,
    cut: Option<CopyBuffer>,
    destination: Option<Span>,
}

impl PendingGroup {
    pub(in super::super) fn matches(&self, request: &Request) -> bool {
        let Request::CommitAutomationPass {
            project_generation,
            revision,
            pass,
        } = request
        else {
            return false;
        };
        self.receipt.is_queued()
            && *project_generation == self.generation
            && *revision == self.revision
            && pass.mode_downgrade.is_none()
            && pass.automation_commands.len() == self.curves.len()
            && pass
                .automation_commands
                .iter()
                .zip(&self.curves)
                .all(|(command, curve)| curve.matches(command))
    }
}

impl Curve {
    fn matches(&self, command: &Command) -> bool {
        match (command.as_automation(), self) {
            (
                Some(AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target,
                    points,
                }),
                Curve::Device(t, p),
            ) => t.inside.is_none() && *device == t.device && *target == t.kind && points == p,
            (
                Some(AutomationCommand::ReplaceGroupDeviceAutomation {
                    track,
                    device,
                    target,
                    points,
                }),
                Curve::Device(t, p),
            ) => {
                t.inside == Some(*track) && *device == t.device && *target == t.kind && points == p
            }
            (
                Some(AutomationCommand::ReplaceTrackGainEnvelope { track, points }),
                Curve::Volume(id, p),
            ) => track == id && points == p,
            _ => false,
        }
    }
}

impl Lanes {
    pub(in super::super) fn complete_group(&mut self, event: &Event, generation: u64) {
        let Some(pending) = &mut self.group.pending else {
            return;
        };
        let disposition =
            pending
                .receipt
                .observe(generation, event.project_replaced, event.request_complete);
        if disposition == Disposition::Waiting {
            return;
        }
        if let Some(pending) = self.group.pending.take()
            && disposition == Disposition::Terminal
            && event.state.revision > pending.revision
            && pending.curves.iter().all(|curve| {
                let project = &event.state.project;
                match curve {
                    Curve::Device(t, points) => {
                        t.current(project, generation).is_some()
                            && t.lane(project).map_or(points.is_empty(), |lane| {
                                lane.points == *points && lane.touch.is_empty()
                            })
                    }
                    Curve::Volume(id, points) => project.track(*id).is_some_and(|track| {
                        track.gain_envelope() == points.as_slice()
                            && track.gain_lane().spans().is_empty()
                    }),
                }
            })
        {
            if let Some(copy) = pending.cut {
                self.group.clipboard = Some(copy);
                self.clipboard = None;
            }
            self.range = None;
            self.selected = None;
            self.group.span = pending.destination;
        }
    }
}

impl EditorView {
    pub(in super::super) fn commit_group(
        &mut self,
        curves: Vec<Curve>,
        destination: Option<Span>,
        cut: Option<CopyBuffer>,
    ) -> Result<(), &'static str> {
        let state = self
            .state
            .as_ref()
            .ok_or("automation project unavailable")?;
        let generation = self.project_generation;
        let revision = state.revision;
        let pass = AutomationPassCommit {
            automation_commands: curves.iter().map(Curve::command).collect(),
            mode_downgrade: None,
        };
        self.tracks.automation_view.devices.group.pending = Some(PendingGroup {
            generation,
            revision,
            curves,
            destination,
            cut,
            receipt: Receipt::new(generation),
        });
        if !self.enqueue(Request::CommitAutomationPass {
            project_generation: generation,
            revision,
            pass,
        }) {
            self.tracks.automation_view.devices.group.pending = None;
            return Err("automation edit was not submitted");
        }
        Ok(())
    }

    /// None means delete. Clipboard edits address the original lanes at the
    /// new time, including when a single cursor replaces the range.
    pub(in super::super) fn edit_group(
        &mut self,
        edit: Option<RangeEdit>,
    ) -> Result<(), &'static str> {
        let lanes = &self.tracks.automation_view.devices;
        if self.edit_pending()
            || lanes.pointer_active()
            || lanes.group.pending.is_some()
            || self.tracks.gain_lane.pointer_is_active()
        {
            return Err("wait for the current automation edit");
        }
        let state = self
            .state
            .as_ref()
            .ok_or("automation project unavailable")?;
        let read = |span: &Span| {
            span.lanes
                .iter()
                .map(|lane| Curve::read(*lane, &state.project, self.project_generation))
                .collect::<Result<Vec<_>, _>>()
        };
        if matches!(edit, Some(RangeEdit::Paste | RangeEdit::Insert)) {
            let copy = lanes
                .group
                .clipboard
                .as_ref()
                .ok_or("copy a selection across lanes first")?;
            let at = lanes
                .group
                .span
                .as_ref()
                .filter(|s| s.lanes.iter().any(|lane| copy.span.lanes.contains(lane)))
                .map(|s| s.start)
                .or_else(|| {
                    lanes
                        .range
                        .filter(|r| copy.span.lanes.contains(&Lane::Device(r.target)))
                        .map(|r| r.start)
                })
                .ok_or("select a destination on one of the copied lanes")?;
            let dest = copy
                .span
                .at(at)
                .ok_or("automation range exceeds the timeline")?;
            let mut curves = read(&copy.span)?;
            for (curve, copied) in curves.iter_mut().zip(&copy.curves) {
                curve.paste(
                    copied,
                    &copy.span,
                    &dest,
                    matches!(edit, Some(RangeEdit::Insert)),
                )?;
            }
            return self.commit_group(curves, Some(dest), None);
        }
        let Some(span) = lanes.group.span.clone() else {
            return Ok(());
        };
        let mut curves = read(&span)?;
        let mut selected = curves.clone();
        for curve in &mut selected {
            curve.retain(|beat| span.contains(beat));
        }
        if selected.iter().all(Curve::empty) {
            return Ok(());
        }
        match edit {
            Some(RangeEdit::Copy) => {
                let lanes = &mut self.tracks.automation_view.devices;
                lanes.group.clipboard = Some(CopyBuffer {
                    span,
                    curves: selected,
                });
                lanes.clipboard = None;
                Ok(())
            }
            Some(RangeEdit::Cut) | None => {
                for curve in &mut curves {
                    curve.retain(|beat| !span.contains(beat));
                }
                let cut = edit.is_some().then(|| CopyBuffer {
                    span: span.clone(),
                    curves: selected,
                });
                self.commit_group(curves, edit.is_some().then_some(span), cut)
            }
            Some(RangeEdit::Duplicate) => {
                let dest = span
                    .at(span.end)
                    .ok_or("automation range exceeds the timeline")?;
                for (curve, copied) in curves.iter_mut().zip(&selected) {
                    curve.paste(copied, &span, &dest, false)?;
                }
                self.commit_group(curves, Some(dest), None)
            }
            _ => Err("select one lane to simplify automation"),
        }
    }
}
