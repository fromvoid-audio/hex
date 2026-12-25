//! Exhaustive privacy-safe projection of `crate::service::Request`.

use super::{
    super::{Description, FirstIds, Parameter},
    command::command,
    device_drop_source, effect_bus_destination, gain_lane,
    gesture::gesture,
    track_clipboard, tuning_gesture, tuning_library,
};
use crate::service::Request;

pub(in super::super) fn request(value: &Request) -> Description {
    match value {
        Request::CreateRetainedNativeSource {
            project_generation,
            revision,
            type_id,
            name,
        } => {
            describe!("create_retained_native_source"; ["project_generation" => project_generation, "revision" => revision, "type_id" => type_id.as_str(), "name_redacted_bytes" => name.len()]; omitted="source name")
        }
        Request::RenameRetainedSource {
            project_generation,
            revision,
            source,
            name,
        } => {
            describe!("rename_retained_source"; ["project_generation" => project_generation, "revision" => revision, "source" => source.value(), "name_redacted_bytes" => name.len()]; omitted="source name")
        }
        Request::DeleteRetainedSource {
            project_generation,
            revision,
            source,
        } => {
            describe!("delete_retained_source"; ["project_generation" => project_generation, "revision" => revision, "source" => source.value()]; omitted="")
        }
        Request::ChooseNativeSourceReceiver {
            project_generation,
            revision,
            source,
            expected_receiver,
            track,
        } => {
            describe!("choose_native_source_receiver"; ["project_generation" => project_generation, "revision" => revision, "source" => source.value(), "expected_receiver" => expected_receiver.map(|id| id.value()), "track" => track.value()]; omitted="")
        }
        Request::MoveSourceUtility {
            project_generation,
            revision,
            track,
            source,
            instrument,
            effect,
            neighbor,
            direction,
        } => {
            describe!("move_source_utility"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value(), "source" => source.value(), "instrument" => instrument.value(), "effect" => effect.value(), "neighbor" => neighbor.value(), "direction" => format!("{direction:?}")]; omitted="")
        }
        Request::RemoveSourceUtility {
            project_generation,
            revision,
            track,
            source,
            instrument,
            effect,
        } => {
            describe!("remove_source_utility"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value(), "source" => source.value(), "instrument" => instrument.value(), "effect" => effect.value()]; omitted="")
        }
        Request::AppendSourceUtility {
            project_generation,
            revision,
            track,
            source,
            instrument,
        } => {
            describe!("append_source_utility"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value(), "source" => source.value(), "instrument" => instrument.value()]; omitted="")
        }
        Request::RebindNativeSource {
            project_generation,
            revision,
            track,
            expected_source,
            source,
        } => {
            describe!("rebind_native_source"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value(), "expected_source" => expected_source.map(|id| id.value()), "source" => source.map(|id| id.value())]; omitted="")
        }
        Request::BindUnassignedNativeSource {
            project_generation,
            revision,
            track,
            source,
        } => {
            describe!("bind_unassigned_native_source"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value(), "source" => source.value()]; omitted="")
        }
        Request::ReplaceDeviceModulation {
            project_generation,
            revision,
            device,
            modulation,
        } => {
            describe!("replace_device_modulation"; ["project_generation" => project_generation, "revision" => revision, "device" => device.value(), "sources" => modulation.sources().len(), "routes" => modulation.routes().len()]; omitted="modulator payloads")
        }
        Request::PaintMidiClip(intent) => {
            describe!("paint_midi_clip"; ["project_generation" => intent.project_generation, "revision" => intent.revision, "track" => intent.track.value(), "start" => intent.start.raw(), "length" => intent.length.raw()]; omitted="")
        }
        Request::DeviceClipboard {
            project_generation,
            revision,
            ..
        } => {
            describe!("device_clipboard"; ["project_generation" => project_generation, "revision" => revision]; omitted="action")
        }
        Request::ReorderDevices {
            project_generation,
            revision,
            selected,
            before,
            ..
        } => {
            describe!("reorder_devices"; ["project_generation" => project_generation, "revision" => revision, "devices" => selected.ids().len(), "before" => before.map(|id| id.value())]; omitted="owner,device ids")
        }
        Request::ReorderDevicesInSection {
            project_generation,
            revision,
            selected,
            before,
            ..
        } => {
            describe!("reorder_devices_in_section"; ["project_generation" => project_generation, "revision" => revision, "devices" => selected.ids().len(), "before" => before.map(|id| id.value())]; omitted="owner,section,device ids")
        }
        Request::MoveTrackDevices {
            project_generation,
            revision,
            source,
            selected,
            destination,
        } => {
            describe!("move_track_devices"; ["project_generation" => project_generation, "revision" => revision, "source" => source.value(), "destination" => destination.value(), "devices" => selected.ids().len()]; omitted="device ids")
        }
        Request::TrackClipboard {
            project_generation,
            revision,
            action,
        } => {
            let mut description = describe!("track_clipboard"; ["project_generation" => project_generation, "revision" => revision]; omitted="");
            description.nested("action", self::track_clipboard(action));
            description
        }
        Request::ReplaceClipSampleFile {
            project_generation,
            revision,
            clip,
            expected_asset,
            ..
        } => {
            describe!("replace_clip_sample_file"; ["project_generation" => project_generation, "revision" => revision, "clip" => clip.value(), "expected_asset" => expected_asset.value()]; omitted="path")
        }
        Request::InsertProjectSample {
            project_generation,
            revision,
            asset,
            destination,
            new_track_gain,
            warp,
            audition_timing,
        } => {
            describe!("insert_project_sample"; ["project_generation" => project_generation, "revision" => revision, "asset" => asset.value(), "destination" => format!("{destination:?}"), "new_track_gain" => new_track_gain, "warp" => format!("{warp:?}"), "audition_timing_present" => audition_timing.is_some()]; omitted="audition_timing")
        }
        Request::ReorderTracks {
            project_generation,
            revision,
            tracks,
            before,
        } => {
            describe!("reorder_tracks"; ["project_generation" => project_generation, "revision" => revision, "tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids()), "before" => before.map(|id| id.value())]; omitted="")
        }
        Request::ReparentTracks {
            project_generation,
            revision,
            tracks,
            destination,
        } => {
            describe!("reparent_tracks"; ["project_generation" => project_generation, "revision" => revision, "tracks_count" => tracks.ids().len(), "tracks_first_ids" => FirstIds(tracks.ids()), "parent" => destination.parent_group.map(|id| id.value()), "before" => destination.before.map(|id| id.value())]; omitted="")
        }
        Request::EditArrangementSection {
            project_generation,
            revision,
            command,
        } => {
            let mut description = describe!("edit_arrangement_section"; ["project_generation" => project_generation, "revision" => revision]; omitted="");
            description.nested("command", self::command(command));
            description
        }
        Request::MoveExistingClips {
            project_generation,
            revision,
            command,
        } => {
            let mut description = describe!("move_existing_clips"; ["project_generation" => project_generation, "revision" => revision]; omitted="");
            description.nested("command", self::command(command));
            description
        }
        Request::DuplicateClips {
            project_generation,
            revision,
            clips,
        } => {
            describe!("duplicate_clips"; ["project_generation" => project_generation, "revision" => revision, "clips_count" => clips.len()]; omitted="")
        }
        Request::DuplicateAliasClips {
            project_generation,
            revision,
            clips,
        } => {
            describe!("duplicate_alias_clips"; ["project_generation" => project_generation, "revision" => revision, "clips_count" => clips.len()]; omitted="")
        }
        Request::DuplicateSessionCell {
            project_generation,
            revision,
            track,
            scene,
            alias,
        } => {
            describe!("duplicate_session_cell"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value(), "scene" => scene.value(), "alias" => alias]; omitted="")
        }
        Request::GroupClips {
            project_generation,
            revision,
            clips,
        } => {
            describe!("group_clips"; ["project_generation" => project_generation, "revision" => revision, "clips_count" => clips.len()]; omitted="")
        }
        Request::GroupTimeRange {
            project_generation,
            revision,
            ..
        } => {
            describe!("group_time_range"; ["project_generation" => project_generation, "revision" => revision]; omitted="range")
        }
        Request::NormalizeAudio {
            project_generation,
            revision,
            clip,
            event,
        } => {
            describe!("normalize_audio"; ["project_generation" => project_generation, "revision" => revision, "clip" => clip.value(), "event" => event]; omitted="")
        }
        Request::GroupAudioEvents {
            project_generation,
            revision,
            clip,
            start,
            end,
        } => {
            describe!("group_audio_events"; ["project_generation" => project_generation, "revision" => revision, "clip" => clip.value(), "start" => start, "end" => end]; omitted="")
        }
        Request::RestartRecovery(_) => describe!("restart_recovery"; []; omitted="value0"),
        Request::ResidentArrangementSeek(_) => {
            describe!("resident_arrangement_seek"; []; omitted="value0")
        }
        Request::PrepareTuningAudition { revision, .. } => {
            describe!("prepare_tuning_audition"; ["revision" => revision]; omitted="input")
        }
        Request::PrepareLiveExpression { revision, .. } => {
            describe!("prepare_live_expression"; ["revision" => revision]; omitted="input")
        }
        Request::RestartAudio {
            project_generation,
            request_id,
        } => {
            describe!("restart_audio"; ["project_generation" => project_generation, "request_id" => request_id]; omitted="")
        }
        Request::PrepareComputerKeyboard {
            project_generation,
            revision,
            request_id,
            track,
            ..
        } => {
            describe!("prepare_computer_keyboard"; ["project_generation" => project_generation, "revision" => revision, "request_id" => request_id, "track" => track.value()]; omitted="input")
        }
        Request::SaveDevicePreset { path, .. } => {
            describe!("save_device_preset"; ["path_redacted_bytes" => path.as_os_str().len()]; omitted="owner")
        }
        Request::SaveTrackDefault { root, .. } => {
            describe!("save_track_default"; ["root_redacted_bytes" => root.as_os_str().len()]; omitted="track")
        }
        Request::SaveDeviceDefault { root, .. } => {
            describe!("save_device_default"; ["root_redacted_bytes" => root.as_os_str().len()]; omitted="owner")
        }
        Request::SaveChainPreset { path, selected, .. } => {
            describe!("save_chain_preset"; ["selected" => selected.ids().len(),"path_redacted_bytes" => path.as_os_str().len()]; omitted="owner")
        }
        Request::AppendChainPreset { path, .. } => {
            describe!("append_chain_preset";["path_redacted_bytes"=>path.as_os_str().len()];omitted="owner")
        }
        Request::SaveDeviceUnitPreset { path, .. } => {
            describe!("save_device_unit_preset"; ["path_redacted_bytes" => path.as_os_str().len()]; omitted="owner")
        }
        Request::SaveDeviceUnitDefault { root, .. } => {
            describe!("save_device_unit_default"; ["root_redacted_bytes" => root.as_os_str().len()]; omitted="owner")
        }
        Request::LoadPackagePreset { index, .. } => {
            describe!("load_package_preset"; ["index" => index]; omitted="owner")
        }
        Request::LoadDevicePreset { path, .. } => {
            describe!("load_device_preset"; ["path_redacted_bytes" => path.as_os_str().len()]; omitted="owner")
        }
        Request::InsertBrowserInstrumentTrack {
            project_generation,
            revision,
            type_id,
            new_track_gain,
            ..
        } => {
            describe!("insert_browser_instrument_track"; ["project_generation" => project_generation, "revision" => revision, "type_id" => type_id.as_str(), "new_track_gain" => new_track_gain]; omitted="class")
        }
        Request::InsertPluginEffect(_) => describe!("insert_plugin_effect"; []; omitted="value0"),
        Request::ContinuePluginEffect => describe!("continue_plugin_effect"; []; omitted=""),
        Request::ContinueDeviceInsert => describe!("continue_device_insert"; []; omitted=""),
        Request::ContinueRecovery => describe!("continue_recovery"; []; omitted=""),
        Request::TogglePluginEditor {
            project_generation,
            device,
        } => {
            describe!("toggle_plugin_editor"; ["project_generation" => project_generation, "device" => device.value()]; omitted="")
        }
        Request::ReloadPlugin {
            project_generation,
            device,
        } => {
            describe!("reload_plugin"; ["project_generation" => project_generation, "device" => device.value()]; omitted="")
        }
        Request::ContinuePluginEditor => describe!("continue_plugin_editor"; []; omitted=""),
        Request::QueryPluginParameters(query) => {
            describe!("query_plugin_parameters"; ["device" => query.device.value(), "request_id" => query.request_id]; omitted="")
        }
        Request::ContinueRetiringEditorReplay => {
            describe!("continue_retiring_editor_replay"; []; omitted="")
        }
        Request::ContinuePluginParameters => {
            describe!("continue_plugin_parameters"; []; omitted="")
        }
        Request::QueryPluginParameterConversion(query) => {
            describe!("query_plugin_parameter_conversion"; ["device" => query.device.value(), "request_id" => query.request_id]; omitted="operation")
        }
        Request::ContinuePluginParameterConversion => {
            describe!("continue_plugin_parameter_conversion"; []; omitted="")
        }
        Request::ContinuePluginStateRestore => {
            describe!("continue_plugin_state_restore"; []; omitted="")
        }
        Request::InsertEffectBusDevice {
            project_generation,
            revision,
            destination,
            type_id,
            before,
            ..
        } => {
            let mut description = describe!("insert_effect_bus_device"; ["project_generation" => project_generation, "revision" => revision, "type_id" => type_id.as_str(), "before" => before.map(|id| id.value())]; omitted="class");
            description.nested("destination", self::effect_bus_destination(destination));
            description
        }
        Request::InsertNestedCatalogDevice {
            project_generation,
            revision,
            parent,
            type_id,
            ..
        } => {
            describe!("insert_nested_catalog_device"; ["project_generation" => project_generation, "revision" => revision, "parent" => parent.value(), "type_id" => type_id.as_str()]; omitted="class")
        }
        Request::LoadTrackCatalogDevice {
            project_generation,
            revision,
            track,
            type_id,
            ..
        } => {
            describe!("load_track_catalog_device"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value(), "type_id" => type_id.as_str()]; omitted="class,placement")
        }
        Request::DropBrowserDeviceOnArrangement {
            project_generation,
            revision,
            source,
            new_track_gain,
            ..
        } => match source {
            crate::service::ArrangementDeviceSource::Preset(_) => {
                describe!("drop_arrangement_preset"; ["project_generation" => project_generation, "revision" => revision, "new_track_gain" => new_track_gain]; omitted="path,destination")
            }
            crate::service::ArrangementDeviceSource::Catalog { type_id, .. } => {
                describe!("drop_browser_device_on_arrangement"; ["project_generation" => project_generation, "revision" => revision, "type_id" => type_id.as_str(), "new_track_gain" => new_track_gain]; omitted="class,destination")
            }
        },
        Request::CopyArrangementClipToConsoleTrack {
            project_generation,
            revision,
            source,
            before_track,
            initial_gain,
            ..
        } => {
            describe!("copy_arrangement_clip_to_console_track"; ["project_generation" => project_generation, "revision" => revision, "source" => source.value(), "before_track" => before_track.map(|id| id.value()), "initial_gain" => initial_gain]; omitted="scene")
        }
        Request::CommitMidiTake {
            request_id,
            project_generation,
            revision,
            notes,
            stop_frame,
            ..
        } => {
            describe!("commit_midi_take"; ["request_id" => request_id, "project_generation" => project_generation, "revision" => revision, "notes_count" => notes.len(), "stop_frame" => stop_frame]; omitted="binding")
        }
        Request::DeviceAutomationTake {
            request_id,
            scope,
            action,
        } => {
            use crate::service::DeviceAutomationTakeAction as Take;
            let mut description = describe!("device_automation_take"; ["request_id" => request_id, "gesture_serial" => scope.stamp.gesture_serial]; omitted="delivery data");
            description.operation = Some(match action {
                Take::Begin => "begin",
                Take::BeginLatch => "begin_latch",
                Take::BeginPluginLatch(_) => "begin_plugin_latch",
                Take::ChangePluginLatch(_) => "change_plugin_latch",
                Take::ReleasePluginLatch => "release_plugin_latch",
                #[cfg(feature = "recording-fault-test-support")]
                Take::InjectWriterFailure => "inject_writer_failure",
                Take::Append(_) => "append",
                Take::Finish(_) => "finish",
                Take::AppendVst3(_) => "append_vst3",
                Take::FinishVst3(_) => "finish_vst3",
                Take::AppendVst3Group(_) => "append_vst3_group",
                Take::FinishVst3Group(_) => "finish_vst3_group",
                Take::PluginObservation(_) => "plugin_observation",
                Take::Abort(_) => "abort",
                Take::Interrupt => "interrupt",
                Take::Poll => "poll",
                Take::PollDeferred => "poll_deferred",
                Take::CommitDeferred => "commit_deferred",
                Take::CopyFailed { .. } => "copy_failed",
                Take::CopyFailedPlugin { .. } => "copy_failed_plugin",
                Take::PollFailedCopy => "poll_failed_copy",
                Take::InspectFailedPluginCopy => "inspect_failed_plugin_copy",
                Take::AdoptFailedPluginCopy { .. } => "adopt_failed_plugin_copy",
                Take::KeepFailedPluginCopy { .. } => "keep_failed_plugin_copy",
                Take::PrepareNativeRecovery => "prepare_native_recovery",
                Take::CopyNativeRecovery { .. } => "copy_native_recovery",
                Take::KeepNativeRecoveryCopy { .. } => "keep_native_recovery_copy",
            });
            description
        }
        Request::StartPluginEditorRecording { request_id, input } => match input.target {
            crate::service::PluginEditorRecordingTarget::Single {
                device, parameter, ..
            } => {
                describe!("start_plugin_editor_recording"; ["request_id" => request_id, "project_generation" => input.context.project_generation, "revision" => input.context.editor_revision, "device" => device.value(), "parameter" => parameter]; omitted="binding")
            }
            crate::service::PluginEditorRecordingTarget::Group(target) => {
                describe!("start_plugin_editor_group_recording"; ["request_id" => request_id, "project_generation" => input.context.project_generation, "revision" => input.context.editor_revision, "device" => target.device().value(), "parameters" => target.ids().len()]; omitted="binding")
            }
        },
        Request::StopPluginEditorRecording { request_id, .. } => {
            describe!("stop_plugin_editor_recording"; ["request_id" => request_id]; omitted="gesture")
        }
        Request::ContinuePluginEditorRecording { request_id } => {
            describe!("continue_plugin_editor_recording"; ["request_id" => request_id]; omitted="none")
        }
        Request::InspectSealedAutomationRecovery { request_id, .. } => {
            describe!("inspect_sealed_automation_recovery"; ["request_id" => request_id]; omitted="path")
        }
        Request::QueryFailedPluginAutomation { request_id } => {
            describe!("query_failed_plugin_automation"; ["request_id" => request_id]; omitted="none")
        }
        Request::QueryDeviceAutomationCloseSafety { request_id } => {
            describe!("query_device_automation_close_safety"; ["request_id" => request_id]; omitted="none")
        }
        Request::PreparePluginEditorClose {
            request_id,
            context,
            ..
        } => {
            describe!("prepare_plugin_editor_close"; ["request_id" => request_id, "project_generation" => context.project_generation, "revision" => context.editor_revision]; omitted="attempt")
        }
        Request::RecoverDeviceAutomationTake {
            request_id,
            context,
            expected,
            ..
        } => {
            describe!("recover_device_automation_take"; ["request_id" => request_id, "project_generation" => context.project_generation, "revision" => context.editor_revision, "gesture_serial" => expected.gesture_serial]; omitted="path and captured source")
        }
        Request::ArmNativeParameterRecording {
            project_generation,
            revision,
            target,
        } => {
            describe!("arm_native_parameter_recording"; ["project_generation" => project_generation, "revision" => revision, "armed" => target.is_some()]; omitted="")
        }
        Request::FlushAutomationPass {
            project_generation,
            revision,
        } => {
            describe!("flush_automation_pass"; ["project_generation" => project_generation, "revision" => revision]; omitted="")
        }
        Request::FlushOwnerAutomation {
            project_generation,
            revision,
            ..
        } => {
            describe!("flush_owner_automation"; ["project_generation" => project_generation, "revision" => revision]; omitted="owner")
        }
        Request::CommitAutomationPass {
            project_generation,
            revision,
            pass,
        } => {
            describe!("commit_automation_pass"; ["project_generation" => project_generation, "revision" => revision, "command_count" => pass.automation_commands.len(), "mode_downgrade" => pass.mode_downgrade.is_some()]; omitted="pass")
        }
        Request::PreparePausedInputMonitor { request, .. } => {
            describe!("prepare_paused_input_monitor"; ["project_generation" => request.source.context.project_generation, "revision" => request.source.context.editor_revision, "audio_revision" => request.source.audio_revision, "transport_epoch" => request.transport_epoch, "track" => request.track.value()]; omitted="reply channel")
        }
        Request::ArmGainRecording {
            project_generation,
            revision,
            track,
        } => {
            describe!("arm_gain_recording"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value()]; omitted="")
        }
        Request::GainLane {
            project_generation,
            revision,
            track,
            edit,
        } => {
            let mut description = describe!("gain_lane"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value()]; omitted="");
            description.nested("edit", self::gain_lane(edit));
            description
        }
        Request::DeviceAutomation {
            project_generation,
            revision,
            device,
            target,
            points,
            ..
        } => {
            describe!("device_automation"; ["project_generation" => project_generation, "revision" => revision, "device" => device.value(), "target" => target, "points_count" => points.len()]; omitted="")
        }
        Request::DeviceAutomationControl {
            project_generation,
            revision,
            edit,
        } => {
            describe!("device_automation_control"; ["project_generation" => project_generation, "revision" => revision, "edit" => format!("{edit:?}")]; omitted="")
        }
        Request::DeviceGesture(value0) => {
            let mut description = describe!("device_gesture"; []; omitted="");
            description.nested("value0", gesture(value0));
            description
        }
        Request::TuningGesture(value0) => {
            let mut description = describe!("tuning_gesture"; []; omitted="");
            description.nested("value0", self::tuning_gesture(value0));
            description
        }
        Request::TuningLibrary {
            project_generation,
            revision,
            operation_id,
            operation,
        } => {
            let mut description = describe!("tuning_library"; ["project_generation" => project_generation, "revision" => revision, "operation_id" => operation_id]; omitted="");
            description.nested("operation", self::tuning_library(operation));
            description
        }
        Request::DropNativeDevice {
            project_generation,
            revision,
            source,
            track,
            before,
            replace,
            ..
        } => {
            let mut description = describe!("drop_native_device"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value(), "before" => before.map(|id| id.value()), "replace" => replace.map(|id| id.value())]; omitted="");
            description.nested("source", self::device_drop_source(source));
            description
        }
        Request::AddNativeDevice {
            track,
            type_id,
            before,
            ..
        } => {
            describe!("add_native_device"; ["track" => track.value(), "type_id" => type_id.as_str(), "before" => before.map(|id| id.value())]; omitted="class")
        }
        Request::ReplaceNativeDevice {
            device, type_id, ..
        } => {
            describe!("replace_native_device"; ["device" => device.value(), "type_id" => type_id.as_str()]; omitted="class")
        }
        Request::CompareDevice { .. } => {
            describe!("compare_device"; []; omitted="owner,expected,action")
        }
        Request::SamplerEdit(edit) => {
            let mut description = Description::new("sampler_edit");
            let (generation, revision) = match edit {
                crate::service::SamplerEdit::Parameter(e) => {
                    description.operation = Some("parameter");
                    match e.owner {
                        crate::service::SamplerParameterOwner::Track(track) => {
                            description.field("track", format_args!("{}", track.value()))
                        }
                        crate::service::SamplerParameterOwner::Source(source) => {
                            description.field("source", format_args!("{}", source.value()))
                        }
                    }
                    description.field("device", format_args!("{}", e.device.value()));
                    description.field("parameter", format_args!("{:?}", e.parameter));
                    description.field("value", format_args!("{}", e.value));
                    (e.project_generation, e.revision)
                }
                crate::service::SamplerEdit::Slice(e) => {
                    description.operation = Some("slice");
                    match e.owner {
                        crate::service::SamplerParameterOwner::Track(track) => {
                            description.field("track", format_args!("{}", track.value()))
                        }
                        crate::service::SamplerParameterOwner::Source(source) => {
                            description.field("source", format_args!("{}", source.value()))
                        }
                    }
                    description.field("device", format_args!("{}", e.device.value()));
                    (e.project_generation, e.revision)
                }
                crate::service::SamplerEdit::LoopRegion(e) => {
                    description.operation = Some("loop_region");
                    description.field("device", format_args!("{}", e.device.value()));
                    description.field("loop_start", format_args!("{}", e.loop_start));
                    description.field("loop_end", format_args!("{}", e.loop_end));
                    (e.project_generation, e.revision)
                }
                crate::service::SamplerEdit::Clear(e) => {
                    description.operation = Some("clear");
                    description.field("device", format_args!("{}", e.device.value()));
                    (e.project_generation, e.revision)
                }
                crate::service::SamplerEdit::Replacement(e) => {
                    description.operation = Some("replacement");
                    match e.owner {
                        hex_project::InstrumentAssetOwner::Track(track) => {
                            description.field("track", format_args!("{}", track.value()))
                        }
                        hex_project::InstrumentAssetOwner::Source(source) => {
                            description.field("source", format_args!("{}", source.value()))
                        }
                    }
                    description.field("device", format_args!("{}", e.device.value()));
                    description.field(
                        "path_redacted_bytes",
                        format_args!("{}", e.path.as_os_str().len()),
                    );
                    (e.project_generation, e.revision)
                }
                crate::service::SamplerEdit::Midi(e) => {
                    description.nested("command", self::command(&e.command));
                    (e.project_generation, e.revision)
                }
                crate::service::SamplerEdit::History(e) => {
                    description.operation = Some("history");
                    description.field("redo", format_args!("{}", e.redo));
                    (e.project_generation, e.revision)
                }
            };
            description.field("request_id", format_args!("{}", edit.request_id()));
            description.field("generation", format_args!("{generation}"));
            description.field("revision", format_args!("{revision}"));
            description.field(
                "cancelled",
                format_args!(
                    "{}",
                    edit.cancel().load(std::sync::atomic::Ordering::Acquire)
                ),
            );
            description
        }
        Request::ContinueSamplerEdit => describe!("continue_sampler_edit"; []; omitted=""),
        Request::SetDeviceParameter {
            device,
            parameter,
            value,
        } => {
            describe!("set_device_parameter"; ["device" => device.value(), "parameter" => parameter.value(), "value" => Parameter(value)]; omitted="")
        }
        Request::RelinkMedia(relinks) => {
            describe!("relink_media"; ["count" => relinks.len()]; omitted="paths")
        }
        Request::RecoverTruncatedImport(_) => {
            describe!("recover_truncated_import"; []; omitted="request")
        }
        Request::Import(value0) => {
            describe!("import"; ["value0_redacted_bytes" => value0.as_os_str().len()]; omitted="")
        }
        Request::ImportReferenceTrack { path } => {
            describe!("import_reference_track"; ["path_redacted_bytes" => path.as_os_str().len()]; omitted="")
        }
        Request::ImportDeviceAsset { path, .. } => {
            describe!("import_device_asset"; ["path_redacted_bytes" => path.as_os_str().len()]; omitted="cancel")
        }
        Request::LoadFirstSampler {
            request_id,
            project_generation,
            revision,
            target,
            path,
            ..
        } => {
            describe!("load_first_sampler"; ["request_id" => request_id, "project_generation" => project_generation, "revision" => revision, "track" => target.track().map(hex_project::TrackId::value), "existing_sampler" => matches!(target, crate::service::SamplerLoadTarget::Track { slot: crate::service::SamplerLoadSlot::Existing { .. }, .. }), "path_redacted_bytes" => path.as_os_str().len()]; omitted="cancel,target")
        }
        Request::AssignSampler { track, asset } => {
            describe!("assign_sampler"; ["track" => track.value(), "asset" => asset.value()]; omitted="")
        }
        Request::ImportAudioBatch { paths, .. } => {
            describe!("import_audio_batch"; ["paths_count" => paths.len()]; omitted="destination,context,control,options")
        }
        Request::ImportToTrack { path, track, start } => {
            describe!("import_to_track"; ["path_redacted_bytes" => path.as_os_str().len(), "track" => track.value(), "start" => start]; omitted="")
        }
        Request::ImportToTrackWithOverwrite { path, track, start } => {
            describe!("import_to_track_with_overwrite"; ["path_redacted_bytes" => path.as_os_str().len(), "track" => track.value(), "start" => start]; omitted="")
        }
        Request::ImportToNewTrack {
            path,
            before_track,
            start,
        } => {
            describe!("import_to_new_track"; ["path_redacted_bytes" => path.as_os_str().len(), "before_track" => before_track.map(|id| id.value()), "start" => start]; omitted="")
        }
        Request::ImportToNewTrackWithGain {
            path,
            before_track,
            start,
            gain,
        } => {
            describe!("import_to_new_track_with_gain"; ["path_redacted_bytes" => path.as_os_str().len(), "before_track" => before_track.map(|id| id.value()), "start" => start, "gain" => gain]; omitted="")
        }
        Request::ImportToSession { path, track, scene } => {
            describe!("import_to_session"; ["path_redacted_bytes" => path.as_os_str().len(), "track" => track.value(), "scene" => scene.value()]; omitted="")
        }
        Request::ChangeProjectSampleRate {
            project_generation,
            revision,
            choice,
        } => {
            let fixed = match choice {
                crate::service::ProjectSampleRate::Fixed(rate) => Some(rate),
                crate::service::ProjectSampleRate::FollowInterface => None,
            };
            describe!("change_project_sample_rate"; ["project_generation" => project_generation, "revision" => revision, "fixed_rate" => fixed]; omitted="")
        }
        Request::NewWithAudioMode { reservation, .. } => {
            describe!("new_with_audio_mode"; ["reservation_present" => reservation.is_some()]; omitted="mode")
        }
        Request::OpenWithAudioMode { reservation, .. } => {
            describe!("open_with_audio_mode"; ["reservation_present" => reservation.is_some()]; omitted="source,relinks,mode")
        }
        Request::Open(value0) => {
            describe!("open"; ["value0_redacted_bytes" => value0.as_os_str().len()]; omitted="")
        }
        Request::OpenWith { .. } => describe!("open_with"; []; omitted="source,relinks"),
        Request::Edit(value0) => {
            let mut description = describe!("edit"; []; omitted="");
            description.nested("value0", self::command(value0));
            description
        }
        Request::BounceArrangement {
            project_generation,
            revision,
            in_place,
            adoption,
            ..
        } => {
            describe!("bounce_arrangement"; ["project_generation" => project_generation, "revision" => revision, "in_place" => in_place, "adoption" => adoption]; omitted="target,control")
        }
        Request::CollectBouncedSamples {
            project_generation,
            revision,
            ..
        } => {
            describe!("collect_bounced_samples"; ["project_generation" => project_generation, "revision" => revision]; omitted="clips,directory,control")
        }
        Request::ConvertClip {
            project_generation,
            revision,
            clip,
            to_audio,
        } => {
            describe!("convert_clip"; ["project_generation" => project_generation, "revision" => revision, "clip" => clip.value(), "to_audio" => to_audio]; omitted="")
        }
        Request::PreviewArrangementRange {
            project_generation,
            revision,
            start,
            end,
            ..
        } => {
            describe!("preview_arrangement_range"; ["project_generation"=>project_generation,"revision"=>revision,"start"=>start,"end"=>end]; omitted="cancel,reply")
        }
        Request::RemoveClipSilence {
            project_generation,
            revision,
            clips,
            time_range,
            config,
            action,
        } => {
            let preview = matches!(action, crate::remove_silence::SilenceAction::Preview { .. });
            describe!("remove_clip_silence"; ["project_generation" => project_generation, "revision" => revision, "clips_count" => clips.len(), "has_time_range" => time_range.is_some(), "threshold_dbfs" => config.threshold_dbfs, "min_silence_ms" => config.min_silence_ms, "preview" => preview]; omitted="")
        }
        Request::CopyTimeRange(_) => describe!("copy_time_range"; []; omitted="value0"),
        Request::CopyClips(value0) => {
            describe!("copy_clips"; ["value0_count" => value0.len()]; omitted="")
        }
        Request::CutClips(value0) => {
            describe!("cut_clips"; ["value0_count" => value0.len()]; omitted="")
        }
        Request::CutTimeRange(_) => describe!("cut_time_range"; []; omitted="value0"),
        Request::PasteTimeRange { track, frame } => {
            describe!("paste_time_range"; ["track" => track.value(), "frame" => frame]; omitted="")
        }
        Request::PasteBounce {
            project_generation,
            revision,
            track,
            frame,
            ..
        } => {
            describe!("paste_bounce"; ["project_generation" => project_generation, "revision" => revision, "track" => track.value(), "frame" => frame]; omitted="control")
        }
        Request::PasteInPlace {
            track,
            frame,
            audition_timing,
        } => {
            describe!("paste_in_place"; ["track" => track.value(), "frame" => frame, "audition_timing" => audition_timing.is_some()]; omitted="")
        }
        Request::PasteTimeRangeInto(range) => {
            describe!("paste_time_range_into"; ["track_count" => range.tracks().len(), "start" => range.start(), "end" => range.end()]; omitted="")
        }
        Request::InsertTimeRange { track, frame } => {
            describe!("insert_time_range"; ["track" => track.value(), "frame" => frame]; omitted="")
        }
        Request::Undo => describe!("undo"; []; omitted=""),
        Request::Redo => describe!("redo"; []; omitted=""),
        Request::TakeBackSplit {
            project_generation,
            revision,
        } => {
            describe!("take_back_split"; ["project_generation" => project_generation, "revision" => revision]; omitted="")
        }
        Request::SaveNew(value0) => {
            describe!("save_new"; ["value0_redacted_bytes" => value0.as_os_str().len()]; omitted="")
        }
        Request::CollectSamples(path) => {
            describe!("collect_samples"; ["first" => path.chosen.is_some(), "include_bpm" => path.include_bpm]; omitted="path")
        }
        Request::SaveVersion(path) => {
            describe!("save_version"; ["first" => path.chosen.is_some(), "include_bpm" => path.include_bpm]; omitted="path")
        }
        Request::SaveProjectAs {
            path,
            extension_added,
            include_bpm,
        } => {
            describe!("save_project_as"; ["path_redacted_bytes" => path.as_os_str().len(), "extension_added" => extension_added, "include_bpm" => include_bpm]; omitted="")
        }
        Request::SaveCommittedParameterCopy {
            path,
            revision,
            key,
            sequence,
            ..
        } => {
            describe!("save_committed_parameter_copy"; ["project_generation" => key.generation, "revision" => revision, "gesture_token" => key.token, "sequence" => sequence, "path_redacted_bytes" => path.as_os_str().len()]; omitted="reply")
        }
        Request::SaveCurrent => describe!("save_current"; []; omitted=""),
        Request::SaveCurrentWithFormatUpgrade {
            project_generation,
            path,
        } => {
            describe!("save_current_with_format_upgrade"; ["project_generation" => project_generation, "path_redacted_bytes" => path.as_os_str().len()]; omitted="")
        }
        Request::SetAutomationWriteStyle {
            project_generation,
            style,
        } => {
            describe!("set_automation_write_style"; ["project_generation" => project_generation, "style" => style.label()]; omitted="")
        }
        Request::SaveDefaultTemplate => describe!("save_default_template"; []; omitted=""),
        Request::ResetDefaultTemplate => describe!("reset_default_template"; []; omitted=""),
        Request::RestorePlayback { generation } => {
            describe!("restore_playback"; ["generation" => generation]; omitted="")
        }
        Request::RepublishPausedPlayback => describe!("republish_paused_playback"; []; omitted=""),
        Request::RestoreStoppedPlayback => describe!("restore_stopped_playback"; []; omitted=""),
        Request::ContinueStoppedPlaybackRestore => {
            describe!("continue_stopped_playback_restore"; []; omitted="")
        }
        Request::Export(value0) => {
            describe!("export"; ["value0_redacted_bytes" => value0.as_os_str().len()]; omitted="")
        }
        Request::ExportRange {
            path,
            start,
            frames,
            format,
            publication,
            ..
        } => {
            let overwrite = matches!(publication, hex_export::Publication::Replace(_));
            describe!("export_range"; ["path_redacted_bytes" => path.as_os_str().len(), "start" => start, "frames" => frames, "format" => format, "overwrite" => overwrite]; omitted="signal,control")
        }
    }
}
