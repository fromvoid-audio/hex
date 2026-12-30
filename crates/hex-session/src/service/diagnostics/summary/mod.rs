//! Exhaustive privacy-safe projections of canonical request/command kinds.
//! New variants require an explicit projection. Text/paths/blob contents are
//! never Debug-formatted; unsupported fields are named as omitted. Collections
//! report counts, with at most eight IDs where the typed selection allows it.

use super::{Description, FirstIds};

macro_rules! describe {
    ($kind:literal; [$($key:literal => $value:expr),*]; omitted=$omitted:literal) => {{
        let mut description = Description::new($kind);
        $(description.field($key, format_args!("{:?}", $value));)*
        description.omitted($omitted);
        description
    }};
}

mod command;
mod gesture;
mod request;
#[cfg(test)]
mod tests;

pub(super) use request::request;

pub(super) fn clip_edit(value: &hex_project::ClipEdit) -> Description {
    match value {
        hex_project::ClipEdit::Active { active } => {
            describe!("active"; ["active" => active]; omitted="")
        }
        hex_project::ClipEdit::Gain { millidb } => {
            describe!("gain"; ["millidb" => millidb]; omitted="")
        }
        hex_project::ClipEdit::PitchAndGain { cents, millidb } => {
            describe!("pitch_and_gain"; ["cents" => cents,"millidb"=>millidb]; omitted="")
        }
        hex_project::ClipEdit::Pitch { cents } => {
            describe!("pitch"; ["cents" => cents]; omitted="")
        }
        hex_project::ClipEdit::GainBy { millidb } => {
            describe!("gain_by"; ["millidb" => millidb]; omitted="")
        }
        hex_project::ClipEdit::PitchBy { cents } => {
            describe!("pitch_by"; ["cents" => cents]; omitted="")
        }
        hex_project::ClipEdit::Musical { enabled } => {
            describe!("musical"; ["enabled" => enabled]; omitted="")
        }
        hex_project::ClipEdit::SampleBpm { .. } => describe!("sample_bpm"; []; omitted="tempo"),
        hex_project::ClipEdit::WarpEnabled { enabled } => {
            describe!("warp_enabled"; ["enabled" => enabled]; omitted="")
        }
        hex_project::ClipEdit::WarpMode { .. } => describe!("warp_mode"; []; omitted="mode"),
        hex_project::ClipEdit::WarpAdjust { .. } => {
            describe!("warp_adjust"; []; omitted="adjustment")
        }
        hex_project::ClipEdit::RepeatEdge(repeat) => {
            describe!("repeat_edge"; ["repeat" => repeat]; omitted="")
        }
        hex_project::ClipEdit::LoopDuplicate(steps) => {
            describe!("loop_duplicate"; ["clip_count" => steps.len()]; omitted="steps")
        }
        hex_project::ClipEdit::Looping { looping } => {
            describe!("looping"; ["looping" => looping]; omitted="")
        }
        hex_project::ClipEdit::Fade(fade) => match fade {
            hex_project::ClipFadeEdit::FadeIn { frames } => {
                describe!("fade_in"; ["frames" => frames]; omitted="")
            }
            hex_project::ClipFadeEdit::FadeOut { frames } => {
                describe!("fade_out"; ["frames" => frames]; omitted="")
            }
            hex_project::ClipFadeEdit::InCurve {
                curve, position, ..
            } => {
                describe!("fade_in_curve"; ["curve" => curve, "position" => position]; omitted="law")
            }
            hex_project::ClipFadeEdit::OutCurve {
                curve, position, ..
            } => {
                describe!("fade_out_curve"; ["curve" => curve, "position" => position]; omitted="law")
            }
            hex_project::ClipFadeEdit::InFloor { floor } => {
                describe!("fade_in_floor"; ["floor" => floor]; omitted="")
            }
            hex_project::ClipFadeEdit::OutFloor { floor } => {
                describe!("fade_out_floor"; ["floor" => floor]; omitted="")
            }
            hex_project::ClipFadeEdit::ResetIn => describe!("fade_reset_in"; []; omitted=""),
            hex_project::ClipFadeEdit::ResetOut => describe!("fade_reset_out"; []; omitted=""),
            hex_project::ClipFadeEdit::ResetBoth => describe!("fade_reset_both"; []; omitted=""),
        },
        hex_project::ClipEdit::Flavor { .. } => describe!("flavor"; []; omitted="flavor"),
        hex_project::ClipEdit::Rename { name } => {
            describe!("rename"; ["name_redacted_bytes" => name.len()]; omitted="")
        }
        hex_project::ClipEdit::Delete => describe!("delete"; []; omitted=""),
    }
}

pub(super) fn track_clipboard(value: &crate::service::TrackClipboardAction) -> Description {
    match value {
        crate::service::TrackClipboardAction::Import { source, before } => {
            describe!("import_track"; ["track" => source.id().value(), "before" => before.map(|id| id.value())]; omitted="source")
        }
        crate::service::TrackClipboardAction::Copy(value0) => {
            describe!("copy"; ["value0_count" => value0.ids().len(), "value0_first_ids" => FirstIds(value0.ids())]; omitted="")
        }
        crate::service::TrackClipboardAction::Cut(value0) => {
            describe!("cut"; ["value0_count" => value0.ids().len(), "value0_first_ids" => FirstIds(value0.ids())]; omitted="")
        }
        crate::service::TrackClipboardAction::Duplicate {
            tracks,
            without_clips,
        } => {
            describe!("duplicate"; ["tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids()), "without_clips" => without_clips]; omitted="")
        }
        crate::service::TrackClipboardAction::Paste { before } => {
            describe!("paste"; ["before" => before.map(|id| id.value())]; omitted="")
        }
    }
}

pub(super) fn gain_lane(value: &crate::service::GainLaneEdit) -> Description {
    match value {
        crate::service::GainLaneEdit::SpliceTake {
            expected_epoch,
            spans,
        } => {
            describe!("splice_take"; ["expected_epoch" => expected_epoch, "spans_count" => spans.len()]; omitted="")
        }
        crate::service::GainLaneEdit::Replace(value0) => {
            describe!("replace"; ["value0_count" => value0.len()]; omitted="")
        }
        crate::service::GainLaneEdit::Upsert(_) => describe!("upsert"; []; omitted="value0"),
        crate::service::GainLaneEdit::Move { from, to } => {
            describe!("move"; ["from_beats_q32" => from.raw(), "to_beats_q32" => to.raw()]; omitted="")
        }
        crate::service::GainLaneEdit::Remove(value0) => {
            describe!("remove"; ["value0_beats_q32" => value0.raw()]; omitted="")
        }
        crate::service::GainLaneEdit::Clear => describe!("clear"; []; omitted=""),
    }
}

pub(super) fn tuning_gesture(value: &crate::tuning_gesture::TuningGestureRequest) -> Description {
    match value {
        crate::tuning_gesture::TuningGestureRequest::Begin { key } => {
            describe!("begin"; ["key_generation" => key.generation, "key_token" => key.token]; omitted="")
        }
        crate::tuning_gesture::TuningGestureRequest::Change { key, sequence, .. } => {
            describe!("change"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence]; omitted="tuning")
        }
        crate::tuning_gesture::TuningGestureRequest::Commit { key, sequence, .. } => {
            describe!("commit"; ["key_generation" => key.generation, "key_token" => key.token, "sequence" => sequence]; omitted="tuning")
        }
        crate::tuning_gesture::TuningGestureRequest::Cancel { key } => {
            describe!("cancel"; ["key_generation" => key.generation, "key_token" => key.token]; omitted="")
        }
    }
}

pub(super) fn tuning_library(value: &crate::tuning_gesture::TuningLibraryOperation) -> Description {
    match value {
        crate::tuning_gesture::TuningLibraryOperation::List => describe!("list"; []; omitted=""),
        crate::tuning_gesture::TuningLibraryOperation::Save { slot, name } => {
            describe!("save"; ["slot" => slot, "name_redacted_bytes" => name.len()]; omitted="")
        }
        crate::tuning_gesture::TuningLibraryOperation::Load { slot } => {
            describe!("load"; ["slot" => slot]; omitted="")
        }
        crate::tuning_gesture::TuningLibraryOperation::Rename { slot, name } => {
            describe!("rename"; ["slot" => slot, "name_redacted_bytes" => name.len()]; omitted="")
        }
        crate::tuning_gesture::TuningLibraryOperation::Duplicate { slot } => {
            describe!("duplicate"; ["slot" => slot]; omitted="")
        }
        crate::tuning_gesture::TuningLibraryOperation::Import { path } => {
            describe!("import"; ["path_redacted_bytes" => path.as_os_str().len()]; omitted="")
        }
        crate::tuning_gesture::TuningLibraryOperation::Export { path, name } => {
            describe!("export"; ["path_redacted_bytes" => path.as_os_str().len(), "name_redacted_bytes" => name.len()]; omitted="")
        }
    }
}

pub(super) fn device_drop_source(value: &crate::service::NativeDeviceDropSource) -> Description {
    match value {
        crate::service::NativeDeviceDropSource::Browser { type_id, .. } => {
            describe!("browser"; ["type_id" => type_id.as_str()]; omitted="class")
        }
        crate::service::NativeDeviceDropSource::Existing {
            device, type_id, ..
        } => {
            describe!("existing"; ["device" => device.value(), "type_id" => type_id.as_str()]; omitted="class")
        }
    }
}

pub(super) fn effect_bus_destination(value: &crate::service::EffectBusDestination) -> Description {
    match value {
        crate::service::EffectBusDestination::Main => describe!("main"; []; omitted=""),
        crate::service::EffectBusDestination::MainOut => describe!("main_out"; []; omitted=""),
        crate::service::EffectBusDestination::Return(value0) => {
            describe!("return"; ["value0" => value0.value()]; omitted="")
        }
        crate::service::EffectBusDestination::ReturnOut(value0) => {
            describe!("return_out"; ["value0" => value0.value()]; omitted="")
        }
    }
}

pub(super) fn created(value: &hex_project::Created) -> Description {
    match value {
        hex_project::Created::NativeSource(value0) => {
            describe!("native_source"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::ArrangementLocator(locator) => {
            describe!("arrangement_locator"; ["locator" => locator.value()]; omitted="")
        }
        hex_project::Created::MarkType(mark_type) => {
            describe!("mark_type"; ["mark_type" => mark_type.value()]; omitted="")
        }
        hex_project::Created::ArrangementSection(value0) => {
            describe!("arrangement_section"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::Track(value0) => {
            describe!("track"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::Tracks { first, last } => {
            describe!("tracks"; ["first" => first.value(), "last" => last.value()]; omitted="")
        }
        hex_project::Created::ReturnTrack(value0) => {
            describe!("return_track"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::Device(value0) => {
            describe!("device"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::Asset(value0) => {
            describe!("asset"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::Clip(value0) => {
            describe!("clip"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::Clips { first, last } => {
            describe!("clips"; ["first" => first.value(), "last" => last.value()]; omitted="")
        }
        hex_project::Created::Note(value0) => {
            describe!("note"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::Scene(value0) => {
            describe!("scene"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::SessionClip(value0) => {
            describe!("session_clip"; ["value0" => value0.value()]; omitted="")
        }
        hex_project::Created::SessionCells { scene } => {
            describe!("session_cells"; ["scene" => scene.value()]; omitted="")
        }
        hex_project::Created::Notes { clip, first, last } => {
            describe!("notes"; ["clip" => clip.value(), "first" => first.value(), "last" => last.value()]; omitted="")
        }
        hex_project::Created::Imported { track, asset, clip } => {
            describe!("imported"; ["track" => track.value(), "asset" => asset.value(), "clip" => clip.value()]; omitted="")
        }
        hex_project::Created::None => describe!("none"; []; omitted=""),
    }
}
