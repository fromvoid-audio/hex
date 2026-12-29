//! Test-support inspection view and synthetic catalog fixtures for plugin
//! effect insertion tests.

use super::*;
use hex_session::service::PluginEffectSelection;

pub(crate) fn fixture_view(
    window: gpui::AnyWindowHandle,
    cx: &gpui::App,
) -> Result<crate::PluginEffectTestView, String> {
    window
        .read(cx, |view: gpui::Entity<EditorView>, cx| {
            let view = view.read(cx);
            let (parameter_controls, parameter_query_pending) =
                device_panel::vst3_parameters::test_state(view);
            let devices: std::collections::BTreeSet<_> = parameter_controls
                .iter()
                .map(|(device, _, _)| *device)
                .collect();
            let parameter_touches = devices
                .into_iter()
                .filter_map(|device| {
                    let (row, control, lane) =
                        device_panel::vst3_parameters::test_touch_state(view, device, cx);
                    row.map(|(parameter, normalized)| {
                        (device, parameter, normalized, control, lane)
                    })
                })
                .collect();
            crate::PluginEffectTestView {
                state: view.state.clone(),
                pending: view.device_panel.pending_plugin_effect.is_some(),
                queued_requests: view.worker_requests_pending
                    + view.pending_requests.len()
                    + view.device_panel.gesture_barriers.len(),
                parameter_controls,
                parameter_query_pending,
                parameter_touches,
                latched_parameters: view
                    .recording
                    .native_automation
                    .acknowledged_plugin_latches(),
                parameter_gesture: view
                    .device_panel
                    .gesture
                    .snapshot()
                    .and_then(|snapshot| snapshot.plugin_value)
                    .map(|value| value.normalized()),
                operation: view
                    .device_panel
                    .pending_plugin_effect
                    .as_ref()
                    .map(|pending| Arc::downgrade(&pending.control)),
                error: view.error.as_ref().map(ToString::to_string),
                selected_owner: view
                    .state
                    .as_ref()
                    .and_then(|state| device_panel::selected_owner(view, state))
                    .map(|owner| match owner {
                        device_panel::DevicePanelOwner::Track(id) => {
                            PluginEffectDestination::Track(id)
                        }
                        device_panel::DevicePanelOwner::Return(id) => {
                            PluginEffectDestination::Return(id)
                        }
                        device_panel::DevicePanelOwner::Main => PluginEffectDestination::Main,
                    }),
                status: view.status.clone(),
                applied: view
                    .audio
                    .as_ref()
                    .and_then(|audio| audio.status())
                    .and_then(|status| status.native_effect_source()),
                transport: view
                    .audio
                    .as_ref()
                    .and_then(|audio| audio.status())
                    .map(|status| {
                        use std::sync::atomic::Ordering::Acquire;
                        (status.position.load(Acquire), status.playing.load(Acquire))
                    }),
            }
        })
        .map_err(|error| error.to_string())
}

// Catalog transport receipts below are synthetic fixture metadata only. Actual
// source revalidation and all native preparation/ACK remain with the worker.
pub(crate) fn fixture_catalog(
    root: &std::path::Path,
    selected: &PluginEffectSelection,
    subcategories: &str,
    factory_flags: u32,
) -> Result<(), String> {
    selected.validate()?;
    let root = root.canonicalize().map_err(|error| error.to_string())?;
    let temporary = std::env::temp_dir()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    if !root.starts_with(&temporary) {
        return Err("plugin fixture requires an owned temporary root".into());
    }
    let report = serde_json::from_value(serde_json::json!({
        "profile":"explicit-user-trusted-macos-factory-only","request":1,"generation":1,
        "receipt_sha256":"a".repeat(64),"helper_sha256":"b".repeat(64),
        "bundle":{"supplied_path":selected.module,"canonical_path":selected.module.canonicalize().map_err(|error| error.to_string())?,"info_sha256":selected.info_sha256},
        "executable":{"relative_path":selected.executable,"sha256":selected.executable_sha256,"image":"thin_arm64"},
        "bundle_identifier":"org.hex.original","interruption":null,"error":null,"stdout":"","stderr":"",
        "cleanup":{"direct_reaped":true,"direct_exit_code":0,"direct_exit_signal":null,"custody_lost":false,"cleanup_unconfirmed":false,
          "exit_observed_before_signals":true,"original_group_term":{"status":"absent"},"original_group_kill":{"status":"absent"},"direct_kill":null,"descendants":"unknown","pending":false},
        "discovery":{"request":1,"sdk":"3cdf9ca5d1f5b1b21e0a86832aa4abe55607bd96","public_sdk":"586dc5e6c8012c3e4b01c79389375cbe96bdb1da","platform":"darwin-arm64",
          "factory_flags":factory_flags,"vendor":"original fixture","url":"","email":"","classes":[{"cid":selected.cid,"cardinality":1,"category":"Audio Module Class","name":"original processor","class_flags":0,"subcategories":subcategories,"class_vendor":"original fixture","class_version":"1","class_sdk_version":"3.8"}]}
    })).map_err(|error| error.to_string())?;
    hex_plugin_catalog::storage::update(&root.join("plugin-catalog.json"), |catalog| {
        catalog.record(selected.module.clone(), Ok((report, "e".repeat(40))))
    })
    .map(|_| ())
}
