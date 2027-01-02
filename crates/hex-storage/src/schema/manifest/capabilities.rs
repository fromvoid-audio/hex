//! Capability presence predicates and declared-capability validation.
use super::features::{SCHEMA_FEATURES, SUPPORTED_CAPABILITIES};
use crate::{Project, StorageError};

fn any_midi_source(project: &Project, matches: impl Fn(&hex_project::MidiSource) -> bool) -> bool {
    project
        .tracks()
        .iter()
        .flat_map(|track| track.midi_clips())
        .any(|clip| matches(clip.source()))
        || project
            .session_cells()
            .iter()
            .any(|cell| match cell.content() {
                hex_project::SessionCellContent::Midi(clip) => matches(clip.source()),
                _ => false,
            })
}

pub(crate) fn contains_midi_generators(project: &Project) -> bool {
    any_midi_source(project, |source| source.generator().is_some())
        || project
            .scenes()
            .iter()
            .filter_map(|s| s.timeline())
            .flat_map(|t| t.lanes())
            .any(|(_, lane)| {
                lane.midi_clips()
                    .iter()
                    .any(|clip| clip.generator().is_some())
            })
}

pub(crate) fn contains_midi_pattern_lengths(project: &Project) -> bool {
    any_midi_source(project, |source| !source.pattern_lengths().is_empty())
}

pub(crate) fn contains_midi_pattern_mode(project: &Project) -> bool {
    any_midi_source(project, hex_project::MidiSource::pattern_mode)
}

/// True when `project` carries any clip MIDI CC/pitch-bend lanes or non-default
/// per-note MPE expression, requiring schema 127 (`midi_expression`).
pub(crate) fn contains_midi_expression(project: &Project) -> bool {
    let source_has_expr = |source: &hex_project::MidiSource| {
        !source.expression_lanes().is_empty()
            || source
                .notes()
                .iter()
                .any(|n| !n.expression().is_default() || !n.expression_points().is_empty())
    };
    any_midi_source(project, source_has_expr)
}

/// True when `project` carries curved device automation, canonical mixer
/// pan/mute/send automation lanes, or persisted reversible track freeze,
/// requiring schema 128 (`automation_curves_and_freeze`).
pub(crate) fn contains_automation_curves_and_freeze(project: &Project) -> bool {
    project.has_curved_device_automation()
        || project.has_mixer_automation()
        || project.has_frozen_tracks()
}

/// True when `project` carries non-default per-track exclusive output routing or
/// input monitoring, requiring schema 129 (`track_io_routing`).
pub(crate) fn contains_track_io_routing(project: &Project) -> bool {
    project.has_custom_track_io()
}

/// True when any Arrangement section carries a Console scene link, requiring
/// schema 131 (`linked_scene_placements`).
pub(crate) fn contains_linked_scene_placements(project: &Project) -> bool {
    project
        .arrangement_sections()
        .iter()
        .any(|section| section.linked_scene().is_some())
}

/// True when any ordinary track carries a pre-instrument native MIDI processor,
/// requiring schema 132 (`midi_processor`).
pub(crate) fn contains_midi_processor(project: &Project) -> bool {
    project
        .tracks()
        .iter()
        .any(|track| !track.midi_processors().is_empty())
}

/// True when any ordinary track chains more than one pre-instrument native MIDI
/// processor, requiring schema 163 (`midi_processor_chain`).
pub(crate) fn contains_midi_processor_chain(project: &Project) -> bool {
    project
        .tracks()
        .iter()
        .any(|track| track.midi_processors().len() > 1)
}

/// True when `project` carries any multi-output device bus routes, requiring
/// schema 133 (`device_output_routes`).
pub(crate) fn contains_device_output_routes(project: &Project) -> bool {
    !project.device_output_routes().is_empty()
}

/// True when `project` carries an armed or active automatic first section,
/// requiring schema 134 (`auto_first_section`).
pub(crate) fn contains_auto_first_section(project: &Project) -> bool {
    project.auto_first_section() != hex_project::AutoFirstSection::Manual
}

/// True when `project` carries any project-defined visual mark types,
/// requiring schema 137 (`track_mark_types`).
pub(crate) fn contains_track_mark_types(project: &Project) -> bool {
    !project.mark_types().is_empty()
}

/// True when any track in `project` carries visual Arrangement focal ranges,
/// requiring schema 135 (`track_focal_ranges`).
pub(crate) fn contains_track_focal_ranges(project: &Project) -> bool {
    project
        .tracks()
        .iter()
        .any(|track| !track.focal_ranges().is_empty())
}

fn clip_has_fade_endpoint_floors(clip: &hex_project::Clip) -> bool {
    clip.fade().has_endpoint_floors()
        || clip.retained_fade().has_endpoint_floors()
        || clip.audio_edit().is_some_and(|edit| {
            edit.domain.fade.has_endpoint_floors()
                || edit.domain.events.as_ref().is_some_and(|sequence| {
                    sequence.events.iter().any(|event| {
                        event
                            .fade
                            .is_some_and(|fade| fade.shape().has_endpoint_floors())
                    })
                })
        })
}

/// True when any clip, domain, event, or retained audio root in `project`
/// carries a non-zero vertical fade endpoint floor, requiring schema 136
/// (`fade_endpoint_floors`).
pub(crate) fn contains_fade_endpoint_floors(project: &Project) -> bool {
    project
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .chain(project.session_audio_placements())
        .any(|clip| {
            clip_has_fade_endpoint_floors(clip)
                || clip
                    .retained_audio_roots()
                    .any(|root| clip_has_fade_endpoint_floors(&root.clip))
        })
}

/// True when `project` should be saved directly as unified schema 126..=136
/// rather than stacking historical post-112 `RawValue` wrappers.
/// Projects with zero post-112 features retain their oldest compatible format;
/// historical schemas `1..=125` remain readable via explicit versioned decoders.
/// True when any device in `project` carries a `hex.clap` opaque state envelope,
/// requiring schema 139 (`clap_device_state`).
pub(crate) fn contains_clap_device_state(project: &Project) -> bool {
    project
        .devices()
        .any(|device| device.state().type_id() == hex_lattice_contract::CLAP_DEVICE_TYPE_ID)
}

/// True when any device in `project` carries a `HostBypass` automation lane,
/// requiring schema 140 (`device_bypass_automation`).
pub(crate) fn contains_device_bypass_automation(project: &Project) -> bool {
    project.automation_devices().any(|device| {
        device
            .automation()
            .iter()
            .any(|lane| lane.target == hex_lattice_contract::DeviceAutomationTarget::HostBypass)
    })
}

/// True when `project` holds released automation until Stop, requiring schema 178
/// (`automation_write_style`).
pub(crate) fn contains_automation_write_style(project: &Project) -> bool {
    project.automation_write_style() != hex_project::AutomationWriteStyle::default()
}

/// True when `project` carries a project-wide meter target gain (`target_gain_db`),
/// requiring schema 141 (`project_target_gain`).
pub(crate) fn contains_project_target_gain(project: &Project) -> bool {
    project.target_gain_db().is_some()
}

/// True when any track, return track, or Main chain holds at least one device
/// in its far-right `out` section, requiring schema 142 (`device_chain_out_section`).
pub(crate) fn contains_device_chain_out_section(project: &Project) -> bool {
    project.has_out_section_devices()
}

/// True when any group track carries a visual track-count warning limit,
/// requiring schema 143 (`group_track_limit`).
pub(crate) fn contains_group_track_limit(project: &Project) -> bool {
    project.has_group_track_limits()
}

/// True when any track or group carries a locked solo flag, requiring schema
/// 145 (`solo_lock`).
pub(crate) fn contains_solo_lock(project: &Project) -> bool {
    project.has_solo_locked_tracks()
}

/// True when any track or the Main track has processing bypassed, requiring
/// schema 146 (`processing_bypass`).
pub(crate) fn contains_processing_bypass(project: &Project) -> bool {
    project.has_processing_bypass()
}

/// True when the Main track sums stereo output to mono, requiring schema 147
/// (`main_mono`).
pub(crate) fn contains_main_mono(project: &Project) -> bool {
    project.main_mono()
}

/// True when any track, return bus, or Main carries a non-`Read` console
/// automation mode, requiring schema 159 (`automation_modes`).
pub(crate) fn contains_automation_modes(project: &Project) -> bool {
    project.has_non_default_automation_modes()
}

/// True when `project` carries a stored reference track, requiring schema 160
/// (`reference_track`).
pub(crate) fn contains_reference_track(project: &Project) -> bool {
    project.reference_track().is_some()
}

fn audio_clips(project: &Project) -> impl Iterator<Item = &hex_project::Clip> {
    let scenes = project
        .scenes()
        .iter()
        .filter_map(|scene| scene.timeline())
        .flat_map(|timeline| timeline.lanes())
        .flat_map(|(_, content)| content.audio_clips());
    project
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .chain(scenes)
        .chain(project.session_audio_placements())
}

/// Older readers count every child, including ordinary nested groups.
pub(crate) fn requires_audio_loop_capacity(project: &Project) -> bool {
    audio_clips(project)
        .flat_map(hex_project::Clip::retained_audio_roots)
        .nth(hex_project::MAX_CLIPS)
        .is_some()
}

pub(crate) fn requires_audio_loop_repeat(project: &Project) -> bool {
    fn extended(clip: &hex_project::Clip) -> bool {
        clip.repeats()
            && clip.audio_sections().is_some_and(|parts| {
                parts.len() > hex_project::MAX_AUDIO_EVENTS
                    || clip.audio_edit().is_some_and(|edit| {
                        edit.domain.clock.length() > hex_project::MAX_AUDIO_DOMAIN_FRAMES
                    })
            })
    }
    audio_clips(project)
        .any(|clip| extended(clip) || clip.retained_audio_roots().any(|root| extended(&root.clip)))
}

pub(crate) fn requires_audio_loop_splice(project: &Project) -> bool {
    fn extended(clip: &hex_project::Clip) -> bool {
        if clip.repeats() {
            return false;
        }
        let Some(mut parts) = clip.audio_section_placements() else {
            return false;
        };
        parts.len() > hex_project::MAX_CLIPS
            || ((parts.len() > hex_project::MAX_AUDIO_EVENTS
                || clip.duration() > hex_project::MAX_AUDIO_DOMAIN_FRAMES)
                && parts.any(|(start, part)| start != part.clip.start()))
    }
    audio_clips(project)
        .any(|clip| extended(clip) || clip.retained_audio_roots().any(|root| extended(&root.clip)))
}

pub(crate) fn contains_audio_loop_sections(project: &Project) -> bool {
    fn large(clip: &hex_project::Clip) -> bool {
        clip.audio_edit()
            .and_then(|edit| edit.domain.events.as_deref())
            .is_some_and(|events| events.events.len() > hex_project::MAX_AUDIO_EVENTS)
    }
    audio_clips(project)
        .any(|clip| large(clip) || clip.retained_audio_roots().any(|root| large(&root.clip)))
}

fn clip_has_audio_clip_loop_lead_in(clip: &hex_project::Clip) -> bool {
    clip.audio_edit()
        .is_some_and(|edit| edit.loop_range.is_some() || edit.repeat_lead_in.is_some())
}

/// True when any clip or retained audio root in `project` carries a retained
/// unlooped `loop_range` or a looped `repeat_lead_in`, requiring schema 144
/// (`audio_clip_loop_lead_in`).
pub(crate) fn contains_audio_clip_loop_lead_in(project: &Project) -> bool {
    project
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .chain(project.session_audio_placements())
        .any(|clip| {
            clip_has_audio_clip_loop_lead_in(clip)
                || clip
                    .retained_audio_roots()
                    .any(|root| clip_has_audio_clip_loop_lead_in(&root.clip))
        })
}

/// Deterministic, strictly sorted capability manifest for `project`.
pub(crate) fn capabilities_for(project: &Project) -> Vec<&'static str> {
    SCHEMA_FEATURES
        .iter()
        .filter(|feature| (feature.present)(project))
        .map(|feature| feature.capability)
        .collect()
}

pub(super) fn contains_session_follow_action(project: &Project) -> bool {
    project
        .scenes()
        .iter()
        .any(|scene| scene.follow_action() != hex_project::SceneFollowAction::None)
}

pub(super) fn validate_declared_capabilities(capabilities: &[String]) -> Result<(), StorageError> {
    for window in capabilities.windows(2) {
        if window[0] >= window[1] {
            return Err(StorageError::Invalid(
                "project capability manifest must be strictly sorted and unique",
            ));
        }
    }
    for cap in capabilities {
        if SUPPORTED_CAPABILITIES.binary_search(&cap.as_str()).is_err() {
            return Err(StorageError::Invalid(
                "project requires a newer hex capability; open it with a newer hex version; original file unchanged",
            ));
        }
    }
    Ok(())
}
