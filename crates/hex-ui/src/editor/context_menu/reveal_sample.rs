use super::*;
use hex_project::{AssetId, Clip};
use std::path::PathBuf;

pub(in crate::editor) fn sample_path(state: &ViewState, asset: AssetId) -> Option<PathBuf> {
    Some(
        hex_session::service::reference_audio::resolve_reference_asset_path(
            state.project.asset(asset)?,
            state.document_path.as_deref(),
        ),
    )
}

// A grouped clip can contain different files. Only offer a single-file
// command when the clicked event or the entire clip has one unambiguous source.
fn source_asset(clip: &Clip, event: Option<u64>) -> Option<AssetId> {
    let Some(events) = clip
        .audio_edit()
        .and_then(|edit| edit.domain.events.as_deref())
    else {
        return Some(clip.asset());
    };
    if events.sources.is_empty() {
        return Some(clip.asset());
    }
    if let Some(id) = event {
        let source = events.events.iter().find(|e| e.id == id)?.source;
        return source_asset(&events.retained_source(source)?.clip, None);
    }
    let mut assets = events
        .sources
        .iter()
        .map(|root| source_asset(&root.clip, None));
    let first = assets.next()??;
    assets.all(|asset| asset == Some(first)).then_some(first)
}

pub(super) fn clip_item(
    state: &ViewState,
    id: ClipId,
    event: Option<u64>,
) -> Option<MenuItem<EditorContextAction>> {
    let asset = match state.project.clip(id) {
        Some(clip) => source_asset(clip, event)?,
        None => state.project.session_audio_clip(id)?.asset(),
    };
    Some(reveal_path_item(sample_path(state, asset)?))
}

pub(in crate::editor) fn reveal_path_item(path: PathBuf) -> MenuItem<EditorContextAction> {
    MenuItem {
        label: if cfg!(target_os = "macos") {
            "open in finder"
        } else {
            "show in folder"
        },
        swatch: None,
        checked: false,
        action: EditorContextAction::RevealPath(path),
    }
}

impl EditorView {
    pub(super) fn reveal_browser_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let available = cx
                .background_executor()
                .spawn(async move { std::path::absolute(path).ok().filter(|path| path.exists()) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if let Some(path) = available {
                    cx.reveal_path(&path);
                } else {
                    view.error = Some("file or folder is missing or unavailable".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
