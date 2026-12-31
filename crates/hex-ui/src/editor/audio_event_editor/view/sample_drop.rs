//! Project the browser sample onto the editor's signed, clip-local timeline.
use super::*;
use crate::editor::drag::{BrowserAudioDrag, BrowserDropDestination};
use gpui::{Window, point, px};
use hex_project::{AudioEventSampleTarget, ClipCommand};
use hex_session::service::Request;

impl EditorView {
    pub(in crate::editor) fn browser_event_target(
        &self,
        drag: &BrowserAudioDrag,
        x: f32,
        y: f32,
    ) -> Option<BrowserDropDestination> {
        let editor = &self.audio_detail.event;
        let bounds = editor.bounds?;
        if !self.audio_detail.clip_view_open
            || self.device_panel.active
            || editor.source_view
            || editor.gesture.is_some()
            || editor.pending.is_some()
            || !bounds.contains(&point(px(x), px(y)))
            || y < f32::from(bounds.top()) + EVENT_TOP
            || editor.owner != Some((self.detail_clip_id()?, self.project_generation))
            || editor.revision != drag.revision
        {
            return None;
        }
        let state = self.state.as_ref()?;
        let clip = state.project.editable_audio_clip(self.detail_clip_id()?)?;
        if !clip.supports_event_sample_replacement()
            || state.project.clip_alias(clip.id()).is_some()
        {
            return None;
        }
        let root = clip.audio_event_root();
        let limit = clip.audio_event_placement_limit()?;
        let (raw, _) = self.event_pointer_frame(self.event_root_window(&root)?, x)?;
        let snapped = self.free_event_snap(&root, raw, drag.snap_modifier.get())?;
        // Sample replacement is frame-based, so root time is the event position.
        let start = i64::try_from(snapped).ok()?;
        if start.unsigned_abs() >= limit {
            return None;
        }
        if let Some(meta) = drag.waveform_slot.metadata()
            && (meta.sample_rate != drag.sample_rate
                || meta.playback_frames == 0
                || (start.max(0) as u64).checked_add(meta.playback_frames)? > limit)
        {
            return None;
        }
        Some(BrowserDropDestination::AudioEvent {
            clip: clip.id(),
            start,
        })
    }

    fn drop_browser_event(
        &mut self,
        drag: &BrowserAudioDrag,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        drag.snap_modifier.set(window.modifiers().secondary());
        let pointer = window.mouse_position();
        let target = self.browser_event_target(drag, f32::from(pointer.x), f32::from(pointer.y));
        if let Some(destination @ BrowserDropDestination::AudioEvent { clip, start }) = target
            && matches!(drag.destination.get(), Some(BrowserDropDestination::AudioEvent { clip: hovered, .. }) if hovered == clip)
            && self.can_commit_browser_audio_drop(drag, cx)
            && let Some(source) = self
                .state
                .as_ref()
                .and_then(|state| state.project.editable_audio_clip(clip))
        {
            let expected_asset = source.asset();
            let event = Some(AudioEventSampleTarget::Place { start });
            let request = match drag.project_asset {
                Some(asset) => Request::Edit(
                    ClipCommand::ReplaceAudioClipAsset {
                        clip,
                        event,
                        expected_asset,
                        asset,
                    }
                    .into(),
                ),
                None => Request::ReplaceClipSampleFile {
                    project_generation: drag.project_generation,
                    revision: drag.revision,
                    clip,
                    event,
                    expected_asset,
                    path: drag.path.clone(),
                },
            };
            self.advance_audio_event_selection_intent();
            if self.enqueue_sample_drop(request, drag, destination) {
                self.stop_browser_preview_for_drop();
                self.status = "adding audio event".into();
            }
        }
        self.clear_browser_audio_drag(drag);
        cx.notify();
    }
}

pub(super) fn attach(
    body: gpui::Stateful<Div>,
    view: &EditorView,
    frame: &RenderFrame<'_>,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let preview = sample_preview(view, frame, cx);
    body.children(preview)
        .on_drop(cx.listener(|view, drag: &BrowserAudioDrag, window, cx| {
            view.drop_browser_event(drag, window, cx);
            cx.stop_propagation();
        }))
}

fn sample_preview(
    view: &EditorView,
    frame: &RenderFrame<'_>,
    cx: &Context<EditorView>,
) -> Option<Div> {
    let BrowserDropDestination::AudioEvent { clip, start } = view.sample_drop_target()? else {
        return None;
    };
    if clip != frame.clip_id {
        return None;
    }
    let metadata = match &view.browser.pending_sample_drop {
        Some(drop) => drop.metadata.clone(),
        None => view
            .displayed_browser_audio_drag()?
            .waveform_slot
            .metadata(),
    };
    let window = frame.root_window;
    let first = i128::from(start);
    let end = first.checked_add(i128::from(
        metadata.as_ref().map_or(1, |m| m.playback_frames),
    ))?;
    let left = first.max(window.start);
    let right = end.min(window.end()?);
    if right <= left {
        return None;
    }
    let x = window.fraction(left)? as f32 * frame.width;
    let width = window.fraction(right)? as f32 * frame.width - x;
    let theme = theme::ActiveTheme::get(cx);
    let waveform = metadata.map(|m| {
        crate::editor::waveform::waveform_source_segment_view_cached(
            std::sync::Arc::clone(&m.waveform),
            0,
            (left - first) as u64,
            (right - first) as u64,
            std::rc::Rc::clone(&view.timeline_caches.waveform_geometry_cache),
            theme.color(theme::PaletteRole::Waveform),
        )
        .debug_selector(|| "audio-event-drop-waveform".into())
    });
    Some(
        div()
            .debug_selector(|| "audio-event-sample-drop".into())
            .absolute()
            .left(px(x))
            .top(px(EVENT_TOP))
            .bottom_0()
            .w(px(width.max(2.)))
            .overflow_hidden()
            .bg(rgb(theme.color(theme::PaletteRole::Primary)))
            .opacity(0.82)
            .children(waveform),
    )
}
