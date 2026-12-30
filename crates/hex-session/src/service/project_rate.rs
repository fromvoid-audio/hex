//! Control-side project clock replacement. The existing document media and
//! output admission paths prepare the successor. The saved file handle stays
//! with the caller, and the original Editor keeps every canonical history edge.
use super::{RequestCancellation, WorkerEvents, resident_audio, sampler_export};
use crate::{DocumentAudioMode, Session};
use hex_engine::AudioSourceContext;
use hex_project::{Editor, Project, SampleRateHistoryAction, SampleRateMode};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectSampleRate {
    FollowInterface,
    Fixed(u32),
}

/// Empty Console rows in the built-in blank project. A saved default template
/// replaces the blank project, so its own scene count (including zero) wins.
pub(super) const BLANK_PROJECT_SCENES: usize = 5;

/// Desktop startup and New share this blank project. Seed the scenes before
/// rebuilding the editor so they never become the user's first undo steps.
pub(super) fn new_following_interface(
    mut session: Session,
    history_capacity: usize,
) -> Result<Session, crate::SessionError> {
    for number in 1..=BLANK_PROJECT_SCENES {
        session.editor.execute(hex_project::Command::from(
            hex_project::ClipCommand::AddScene {
                name: format!("scene {number}"),
            },
        ))?;
    }
    let project = session
        .project()
        .clone()
        .with_sample_rate_mode(SampleRateMode::FollowInterface);
    session.editor = Editor::new(project, history_capacity)?;
    Ok(session)
}

pub(super) enum Transition {
    Apply(ProjectSampleRate),
    History { redo: bool },
}

/// Rate and mode edges restore their captured plug-in state. A later history step can also
/// restore an asset that was absent when the new derivative bank was built.
pub(super) fn history_needs_replacement(session: &Session, redo: bool) -> bool {
    session
        .editor
        .inspect_history(redo, |source, target| {
            source.sample_rate() != target.sample_rate()
                || source.sample_rate_mode() != target.sample_rate_mode()
                || target.assets().any(|asset| {
                    let id = asset.id();
                    // An admitted original can be held before its verified
                    // reconstruction facts have been projected for saving.
                    !target.asset_offline(id)
                        && (asset.original_source().is_some()
                            || (!session.media.contains_key(&id)
                                && !session.verified_sources.contains_key(&id)))
                        && !session.native_assets.contains(id)
                        // Retained and superseded references have no engine binding.
                        // Restore through normal verification if the reference changes
                        // ownership or either snapshot uses the asset for playback.
                        && !(source.asset(id) == Some(asset)
                            && !source.asset_offline(id)
                            && source.reference_track().is_some_and(|r| r.asset == id)
                                == target.reference_track().is_some_and(|r| r.asset == id)
                            && super::reference_audio::has_no_playback_binding(target, id)
                            && super::reference_audio::has_no_playback_binding(source, id))
                })
        })
        .unwrap_or(false)
}

/// Borrowed worker/control inputs for [`replace`].
pub(super) struct RateReplaceContext<'a> {
    pub(super) transition: Transition,
    pub(super) history_capacity: usize,
    pub(super) media_base: Option<&'a Path>,
    pub(super) context: AudioSourceContext,
    pub(super) cancellation: &'a RequestCancellation,
    pub(super) current: Option<&'a resident_audio::Snapshot>,
    pub(super) admission: sampler_export::Admission<'a>,
}

pub(super) fn replace(
    session: &mut Session,
    request: RateReplaceContext<'_>,
    events: &mut WorkerEvents,
) -> Result<Option<resident_audio::PreparedDocumentReplacement>, String> {
    let RateReplaceContext {
        transition,
        history_capacity,
        media_base,
        context,
        cancellation,
        current,
        admission,
    } = request;
    let selected = match transition {
        Transition::Apply(ProjectSampleRate::FollowInterface) => Some((
            events
                .default_project_sample_rate()
                .ok_or("interface sample rate is unavailable")?,
            SampleRateMode::FollowInterface,
        )),
        Transition::Apply(ProjectSampleRate::Fixed(rate)) => Some((rate, SampleRateMode::Fixed)),
        Transition::History { .. } => None,
    };
    if selected
        == Some((
            session.project().sample_rate(),
            session.project().sample_rate_mode(),
        ))
    {
        return Ok(None);
    }
    if events.native_audio_requested()
        && session.audio_mode() == DocumentAudioMode::VerifiedStreaming
    {
        return Err("sample rate changes require an ordinary project output; reopen the project in ordinary mode".into());
    }
    let outgoing = capture_outgoing(session.project(), context, cancellation, events)?;
    let action = match (transition, selected) {
        (_, Some((rate, mode))) => SampleRateHistoryAction::Apply { rate, mode },
        (Transition::History { redo: true }, _) => SampleRateHistoryAction::Redo,
        (Transition::History { redo: false }, _) => SampleRateHistoryAction::Undo,
        (Transition::Apply(_), None) => {
            return Err("sample rate choice could not be resolved".into());
        }
    };
    // Preparation borrows the old Session for admission and source limits.
    // Give it the same current project while the original history owner runs
    // its prepare-before-commit transaction. Only this worker sees the swap.
    let temporary =
        Editor::new(session.project().clone(), history_capacity).map_err(|e| e.to_string())?;
    let mut editor = std::mem::replace(&mut session.editor, temporary);
    let prepare = |target: &Project| -> Result<_, PreparationError> {
        let build = |force_file_backed: bool, events: &mut WorkerEvents| {
            resident_audio::prepare_document_media(
                session,
                events,
                current,
                admission,
                |allowance, admission| {
                    super::recovery::prepare_project_with_file_backing(
                        session,
                        target.clone(),
                        media_base.unwrap_or_else(|| Path::new(".")),
                        super::recovery::OpenSourceOptions {
                            history_capacity,
                            mode: session.audio_mode(),
                            reservation: session.source_plan_reservation(),
                            native: session.native_reservation,
                            frame_allowance: allowance,
                            admission,
                            force_file_backed,
                            progress: None,
                            deferred_cache: None,
                        },
                    )
                },
            )
        };
        let candidate = build(false, events)?;
        if cancellation.is_cancelled() {
            return Err("sample rate change cancelled".to_owned().into());
        }
        match resident_audio::prepare_document_replacement(
            &candidate, session, context, events, current, admission,
        ) {
            Ok(prepared) => Ok((candidate, prepared)),
            Err(reason)
                if resident_audio::can_retry_replacement_file_backed(&candidate, &reason) =>
            {
                drop(candidate);
                let candidate = build(true, events)?;
                if cancellation.is_cancelled() {
                    return Err("sample rate change cancelled".to_owned().into());
                }
                let prepared = resident_audio::prepare_document_replacement(
                    &candidate, session, context, events, current, admission,
                )?;
                Ok((candidate, prepared))
            }
            Err(reason) => Err(reason.into()),
        }
    };
    let result = editor.change_sample_rate_prepared(action, outgoing, prepare);
    session.editor = editor;
    match result {
        Ok(Some((mut candidate, prepared))) => {
            std::mem::swap(&mut candidate.editor, &mut session.editor);
            *session = candidate;
            Ok(Some(prepared))
        }
        Ok(None) => Ok(None),
        Err(error) => Err(error.0),
    }
}

fn capture_outgoing(
    project: &Project,
    context: AudioSourceContext,
    cancellation: &RequestCancellation,
    events: &mut WorkerEvents,
) -> Result<Option<Project>, String> {
    if !super::audio_sink::requires_plugin_profile(project) {
        return Ok(None);
    }
    let Some(audio) = events.sampler_edit_audio() else {
        return Ok(None);
    };
    let captures = audio.capture_plugin_states(super::PluginStateCaptureInput {
        project,
        context,
        cancellation,
        flush_idle_editor_input: false,
        device_filter: None,
    })?;
    if cancellation.is_cancelled() {
        return Err("sample rate change cancelled".into());
    }
    if captures.is_empty() {
        return Ok(None);
    }
    super::plugin_state_save::project_with_captures(project.clone(), captures).map(Some)
}

struct PreparationError(String);

impl From<String> for PreparationError {
    fn from(reason: String) -> Self {
        Self(reason)
    }
}

impl From<hex_project::Invalid> for PreparationError {
    fn from(reason: hex_project::Invalid) -> Self {
        Self(reason.to_string())
    }
}
