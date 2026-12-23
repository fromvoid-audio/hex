//! Resolve a CLAP descriptor against the current catalog on the audio control
//! worker. Root independently checks bundle bytes and owns the live instance.
use super::*;
use hex_audio::{
    plugin_effects::{InstalledClapSource, clap_state},
    prepared::{NativeControlError, PublicationControl},
};
use hex_plugin_catalog::{Catalog, ClapEffectSelection};

pub(super) fn selected(
    catalog: &Catalog,
    module: &std::path::Path,
    id: &str,
    executable: &str,
    info: Option<&str>,
) -> Result<ClapEffectSelection, String> {
    let choice = catalog.select_clap_effect(module, id)?;
    if choice.bundle.executable_sha256 != executable
        || choice.bundle.info_plist_sha256.as_deref() != info
    {
        return Err("clap source changed · rescan and select it again".into());
    }
    Ok(choice)
}

pub(super) fn saved(
    catalog: &Catalog,
    state: &NativeDeviceState,
) -> Result<ClapEffectSelection, String> {
    let identity = clap_state::decode(state)
        .map_err(|e| e.to_string())?
        .identity;
    let helper = hex_plugin_catalog::worker::clap_helper_path()?;
    for entry in &catalog.clap_entries {
        if !entry.descriptors.iter().any(|d| d.id == identity.plugin_id) {
            continue;
        }
        let Ok(choice) = catalog.select_clap_effect(&entry.path, identity.plugin_id) else {
            continue;
        };
        let source = InstalledClapSource {
            helper: &helper,
            bundle: &choice.bundle,
            plugin_id: &choice.plugin_id,
        };
        if source.identity()? == identity {
            return Ok(choice);
        }
    }
    Err("saved clap effect unavailable · rescan the original plug-in".into())
}

pub(super) fn begin(
    control: &mut PublicationControl,
    selection: &ClapEffectSelection,
    owner: ProcessorChainOwner,
    device: u64,
    graph: u64,
    state: Option<hex_audio::plugin_effects::ClapRestore<'_>>,
) -> Result<Binding, NativeControlError> {
    let identity = NativeProcessorIdentity::new(owner, device)
        .map_err(|_| NativeControlError::failed("invalid clap device identity"))?;
    let helper =
        hex_plugin_catalog::worker::clap_helper_path().map_err(NativeControlError::failed)?;
    control
        .prepare_clap_source(
            identity,
            graph,
            InstalledClapSource {
                helper: &helper,
                bundle: &selection.bundle,
                plugin_id: &selection.plugin_id,
            },
            state,
        )
        .map(|(binding, _)| binding)
}

pub(super) fn editor_progress(
    control: &PublicationControl,
    op: &mut editor::EditorPending,
) -> Result<hex_audio::plugin_worker::NativeWorkerControllerProgress, NativeControlError> {
    use editor::EditorAction;
    use hex_audio::plugin_worker::{
        ClapEditorStatus as Status, NativeWorkerControllerProgress as Progress, PluginEditorState,
    };
    let mut status = control.clap_editor_on_control(op.binding, None)?;
    if !op.clap_pending && status != Status::Pending && op.action != EditorAction::Observe {
        let show = match op.action {
            EditorAction::Toggle => status != Status::Open,
            EditorAction::Open | EditorAction::Reopen(_) => true,
            EditorAction::Close | EditorAction::Detach | EditorAction::Observe => false,
        };
        status = control.clap_editor_on_control(op.binding, Some(show))?;
        op.clap_pending = true;
    }
    Ok(match status {
        Status::Pending => Progress::Pending,
        Status::Failed => return Err(NativeControlError::failed("clap editor unavailable")),
        Status::Closed => Progress::Editor(PluginEditorState::Closed),
        Status::Open => Progress::Editor(PluginEditorState::Open),
    })
}
