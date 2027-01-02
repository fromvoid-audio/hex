//! Bounded sealed device takes become one canonical history command. Storage
//! owns projection/clock semantics; Project owns the atomic splice and history.
//! This control-side conversion grants no SDK, live-source or callback authority.
use super::{
    CompletedAutomationTake, MAX_SPANS_PER_STEP, ProjectedAutomationSpan, SpanReadProgress,
    SpanReadState,
};
use hex_project::{
    BeatTime, DeviceAutomationTouchSpan, DeviceAutomationTouchStep,
    MAX_DEVICE_AUTOMATION_TOUCH_SPANS, MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE,
};
use hex_storage::automation_draft::{
    CompletedGroupedDraft, DraftProvenance, DraftTarget, MAX_APPEND_EVENTS,
};
use std::{ops::Range, sync::Arc};

// Bound one-shot control preparation separately from output density.
// Larger files retain their original reader/recovery custody.
const MAX_ADOPTION_EVENTS: u64 = (hex_storage::MAX_PROJECT_DOCUMENT_BYTES
    / size_of::<hex_storage::automation_draft::AppliedEvent>())
    as u64;

/// Prepare one exact canonical splice from a validated, sealed device take.
/// The edit is committed later through the ordinary prepare-before-commit
/// transaction. On refusal the caller still owns the original sealed file.
pub fn prepare_device_take_adoption_on_control(
    session: &crate::Session,
    document_base: Option<&std::path::Path>,
    take: &mut CompletedAutomationTake,
    expected: hex_storage::automation_draft::DraftProvenance,
) -> Result<hex_project::Command, String> {
    prepare_latched_take(
        session,
        document_base,
        take,
        expected,
        &Default::default(),
        false,
    )?
    .into_command(session.project())
}

/// A continuous punch is relative to the points present at commit time.
/// Keep its validated spans while earlier takes are waiting to be published.
pub(in crate::service) enum TakeEdit {
    Splice(Box<hex_project::Command>),
    Curve {
        device: hex_project::DeviceId,
        target: hex_project::DeviceAutomationTarget,
        base: hex_project::AutomationValue,
        spans: Vec<DeviceAutomationTouchSpan>,
    },
}

impl TakeEdit {
    pub(in crate::service) fn into_command(
        self,
        project: &hex_project::Project,
    ) -> Result<hex_project::Command, String> {
        let (device, target, base, spans) = match self {
            Self::Splice(command) => return Ok(*command),
            Self::Curve {
                device,
                target,
                base,
                spans,
            } => (device, target, base, spans),
        };
        let lane = project
            .device(device)
            .ok_or("recorded device no longer exists")?
            .automation_target(target);
        if lane.is_some_and(|lane| !lane.touch.is_empty()) {
            return Err("recorded automation lane changed to touch playback".into());
        }
        let points = crate::capture_automation::recorded_curve(
            project.tempo_map(),
            lane.map_or(&[], |lane| lane.points.as_slice()),
            base,
            &spans,
        )?;
        Ok(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points,
            }
            .into(),
        )
    }
}

pub(in crate::service) fn prepare_latched_take(
    session: &crate::Session,
    document_base: Option<&std::path::Path>,
    take: &mut CompletedAutomationTake,
    expected: hex_storage::automation_draft::DraftProvenance,
    curve: &super::super::native_automation_recording::LatchCurve,
    followed_loop: bool,
) -> Result<TakeEdit, String> {
    let DraftTarget::Device { device, target } = take.target() else {
        return Err("sealed take does not target a device".into());
    };
    if take.provenance() != expected {
        return Err("sealed take provenance differs from the completed gesture".into());
    }
    let project = super::super::recovery::project_for_save(session, document_base)?;
    if take.source() != project.as_ref()
        && !(followed_loop && take.source().differs_only_by_loop_toggle(&project))
    {
        return Err("sealed take source differs from the current project; retain the draft".into());
    }
    let vst3_class = if matches!(target, hex_project::DeviceAutomationTarget::Vst3 { .. }) {
        // The source retains class identity; SDK capabilities and publication
        // remain the ordinary prepare-before-commit consumer's responsibility.
        take.target()
            .vst3_class_in_source(&project)
            .map_err(|error| error.to_string())?
    } else {
        hex_engine::native_parameter_input_target(&project, device, target)
            .map_err(|error| error.0.to_owned())?;
        None
    };
    if take.event_count() > MAX_ADOPTION_EVENTS {
        return Err(
            "sealed take exceeds the bounded device adoption work; retain the draft".into(),
        );
    }

    let map = Arc::new(project.tempo_map().clone());
    let range = adoption_extent(take.projected_coverage(&map)?)?;
    let mut cursor = take.begin_projected_spans_on_control(Arc::clone(&map), range)?;
    let mut spans = collect_spans(&map, |output| {
        take.read_projected_spans_on_control(&map, &mut cursor, MAX_APPEND_EVENTS, output)
    })?;
    let lane = project
        .device(device)
        .and_then(|device| device.automation_target(target));
    let base = if vst3_class.is_some() {
        curve
            .plugin_base
            .map(|v| hex_project::AutomationValue::new(v.normalized() as f32))
            .transpose()
            .map_err(|e| e.0)?
    } else {
        crate::capture_automation::continuous_base(&project, device, target)?
    };
    if lane.is_none_or(|lane| lane.touch.is_empty())
        && let Some(base) = base
    {
        let resumes = &curve.resumes;
        // A return to a different knob is a new movement. Keep the prior
        // value through the preceding sample without creating a Step node.
        if !resumes.is_empty() {
            for span in &mut spans {
                let mut guarded = Vec::<DeviceAutomationTouchStep>::with_capacity(span.steps.len());
                for step in &span.steps {
                    let frame = map.beat_to_frame(step.beat).map_err(|error| error.0)?;
                    if resumes.contains(&frame)
                        && let Some(previous) = guarded.last()
                        && let Some(before) = frame.checked_sub(1)
                    {
                        let beat = map.frame_to_beat(before).map_err(|error| error.0)?;
                        if previous.beat < beat {
                            guarded.push(DeviceAutomationTouchStep {
                                beat,
                                value: previous.value,
                            });
                        }
                    }
                    guarded.push(*step);
                }
                span.steps = guarded;
            }
        }
        return Ok(TakeEdit::Curve {
            device,
            target,
            base,
            spans,
        });
    }
    Ok(TakeEdit::Splice(Box::new(hex_project::Command::from(
        hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
            vst3_class,
            device,
            target,
            spans,
        },
    ))))
}

/// Prepare all members from one complete grouped file before requesting
/// publication. Project receives a single command; no member can commit alone.
pub fn prepare_group_take_adoption_on_control(
    session: &crate::Session,
    document_base: Option<&std::path::Path>,
    take: &mut CompletedGroupedDraft,
    expected: DraftProvenance,
) -> Result<hex_project::Command, String> {
    if take.provenance() != expected {
        return Err("sealed group provenance differs from the completed gesture".into());
    }
    let project = super::super::recovery::project_for_save(session, document_base)?;
    if take.source() != project.as_ref() {
        return Err(
            "sealed group source differs from the current project; retain the draft".into(),
        );
    }
    let target = take.target();
    let class = DraftTarget::Vst3Group(target)
        .vst3_class_in_source(&project)
        .map_err(|error| error.to_string())?
        .ok_or("sealed group has no vst3 class")?;
    let map = Arc::new(project.tempo_map().clone());
    let members = take.projected_lanes_on_control(MAX_ADOPTION_EVENTS)?;
    let mut lanes = Vec::new();
    lanes
        .try_reserve_exact(members.len())
        .map_err(|_| "could not reserve grouped adoption lanes")?;
    for mut member in members {
        let range = adoption_extent(member.projected_coverage(&map)?)?;
        let mut cursor = member.begin_projected_spans_on_control(Arc::clone(&map), range)?;
        let spans = collect_spans(&map, |output| {
            member.read_projected_spans_on_control(&map, &mut cursor, MAX_APPEND_EVENTS, output)
        })?;
        lanes.push((member.parameter(), spans));
    }
    Ok(hex_project::Command::from(
        hex_project::AutomationCommand::SpliceVst3AutomationTouchGroup {
            device: target.device(),
            class,
            lanes,
        },
    ))
}

fn adoption_extent([first, second]: [Option<Range<u64>>; 2]) -> Result<Range<u64>, String> {
    let first = first
        .or_else(|| second.clone())
        .ok_or("sealed take has no covered time")?;
    let end = second.map_or(first.end, |range| range.end.max(first.end));
    Ok(first.start..end)
}

fn collect_spans(
    map: &hex_project::TempoMap,
    mut read: impl FnMut(&mut [Option<ProjectedAutomationSpan>]) -> Result<SpanReadProgress, String>,
) -> Result<Vec<DeviceAutomationTouchSpan>, String> {
    let mut output = [None; MAX_SPANS_PER_STEP];
    let mut spans = Vec::<DeviceAutomationTouchSpan>::new();
    let mut steps = 0usize;
    let beat_at = |frame: u64| -> Result<BeatTime, String> {
        let beat = map
            .frame_to_beat(frame)
            .map_err(|error| error.0.to_owned())?;
        if map.beat_to_frame(beat).ok() != Some(frame) {
            return Err("sealed take boundary cannot be placed at its exact sample".into());
        }
        Ok(beat)
    };
    loop {
        let progress = read(&mut output)?;
        for row in output.iter().take(progress.written).flatten() {
            let start = beat_at(row.start)?;
            let end = beat_at(row.end)?;
            if start >= end {
                return Err("sealed take span has no exact musical interval".into());
            }
            if spans.last().is_none_or(|span| span.end != start) {
                if spans.len() == MAX_DEVICE_AUTOMATION_TOUCH_SPANS {
                    return Err(
                        "sealed take exceeds the touch span budget; retain the draft".into(),
                    );
                }
                spans
                    .try_reserve(1)
                    .map_err(|_| "could not reserve touch spans")?;
                spans.push(DeviceAutomationTouchSpan {
                    start,
                    end,
                    steps: Vec::new(),
                });
            }
            let span = spans.last_mut().ok_or("missing prepared touch span")?;
            span.end = end;
            if span.steps.last().is_none_or(|step| step.value != row.value) {
                if steps == MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE {
                    return Err(
                        "sealed take exceeds the touch point budget; retain the draft".into(),
                    );
                }
                span.steps
                    .try_reserve(1)
                    .map_err(|_| "could not reserve touch steps")?;
                span.steps.push(DeviceAutomationTouchStep {
                    beat: start,
                    value: row.value,
                });
                steps += 1;
            }
        }
        if progress.state == SpanReadState::Finished {
            break;
        }
    }
    if spans.is_empty() {
        return Err("sealed take has no covered time".into());
    }
    Ok(spans)
}

#[cfg(test)]
mod tests;
