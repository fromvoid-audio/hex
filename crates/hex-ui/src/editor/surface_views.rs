//! Dedicated child GPUI `Entity` views for the major workspace surfaces of
//! [`EditorView`]:
//! - [`TransportSurfaceView`]: top transport bar
//! - [`BrowserSurfaceView`]: left browser pane and resize-release boundary
//! - [`TimelineSurfaceView`]: main Arrangement or Console/Session panel
//! - [`DevicePanelSurfaceView`]: bottom Device Panel surface
//! - [`ClipDetailSurfaceView`]: bottom Piano Roll / Audio Clip Detail surface
//!
//! Each surface is mounted directly as a child GPUI `Entity<...>` inside
//! `EditorView`'s element tree. Because GPUI's `Element for Entity<V>` forwards
//! layout directly to the child's returned element without introducing an extra
//! style box, existing flex geometry, debug selectors, and event bubbling stay
//! identical while allowing each surface to own its own GPUI `EntityId`, render
//! isolation, and targeted repaint notifications.

use super::{EditorMode, EditorView};
use crate::theme;
use gpui::{
    AnyElement, Context, Entity, IntoElement, MouseUpEvent, Render, WeakEntity, Window, div,
    prelude::*,
};

/// Planned clip-detail/device-panel frame geometry computed during pre-render
/// reconciliation in [`EditorView::render`] and consumed by
/// [`DevicePanelSurfaceView`] and [`ClipDetailSurfaceView`].
#[derive(Clone, Copy, Default)]
pub(in crate::editor) struct DetailSurfacePlan {
    pub(in crate::editor) open: bool,
    pub(in crate::editor) device_panel_active: bool,
    pub(in crate::editor) has_session_audio: bool,
    pub(in crate::editor) selected_midi: bool,
    pub(in crate::editor) chrome: f32,
}

/// Collection of dedicated child GPUI surface entities owned by [`EditorView`].
pub(in crate::editor) struct EditorSurfaces {
    pub(in crate::editor) transport: Entity<TransportSurfaceView>,
    pub(in crate::editor) browser: Entity<BrowserSurfaceView>,
    pub(in crate::editor) timeline: Entity<TimelineSurfaceView>,
    pub(in crate::editor) device_panel: Entity<DevicePanelSurfaceView>,
    pub(in crate::editor) clip_detail: Entity<ClipDetailSurfaceView>,
    pub(in crate::editor) detail_plan: DetailSurfacePlan,
}

impl EditorSurfaces {
    pub(in crate::editor) fn new(
        editor: WeakEntity<EditorView>,
        cx: &mut Context<EditorView>,
    ) -> Self {
        Self {
            transport: cx.new(|_| TransportSurfaceView::new(editor.clone())),
            browser: cx.new(|_| BrowserSurfaceView::new(editor.clone())),
            timeline: cx.new(|_| TimelineSurfaceView::new(editor.clone())),
            device_panel: cx.new(|_| DevicePanelSurfaceView::new(editor.clone())),
            clip_detail: cx.new(|_| ClipDetailSurfaceView::new(editor)),
            detail_plan: DetailSurfacePlan::default(),
        }
    }
}

/// Child GPUI view for the top transport bar surface.
pub(in crate::editor) struct TransportSurfaceView {
    editor: WeakEntity<EditorView>,
    #[cfg(all(test, feature = "ui-test-support"))]
    render_count: usize,
}

impl TransportSurfaceView {
    fn new(editor: WeakEntity<EditorView>) -> Self {
        Self {
            editor,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn render_count(&self) -> usize {
        self.render_count
    }
}

impl Render for TransportSurfaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let Some(editor) = self.editor.upgrade() else {
            return div().into_any_element();
        };
        editor.update(cx, |view, cx| view.transport(window, cx).into_any_element())
    }
}

/// Child GPUI view for the left Browser sidebar surface.
pub(in crate::editor) struct BrowserSurfaceView {
    editor: WeakEntity<EditorView>,
    #[cfg(all(test, feature = "ui-test-support"))]
    render_count: usize,
}

impl BrowserSurfaceView {
    fn new(editor: WeakEntity<EditorView>) -> Self {
        Self {
            editor,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn render_count(&self) -> usize {
        self.render_count
    }
}

impl Render for BrowserSurfaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let Some(editor) = self.editor.upgrade() else {
            return div().into_any_element();
        };
        editor.update(cx, |view, cx| {
            view.browser_view(window, cx)
                .debug_selector(|| "resize-browser-hit-region".to_owned())
                .capture_any_mouse_up(cx.listener(|view, event: &MouseUpEvent, window, cx| {
                    if view.finish_trim_pointer_release(event, true, window, cx) {
                        cx.stop_active_drag(window);
                        cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                        cx.stop_propagation();
                    }
                }))
                .into_any_element()
        })
    }
}

/// Child GPUI view for the main Arrangement Timeline / Console Session workspace surface.
pub(in crate::editor) struct TimelineSurfaceView {
    editor: WeakEntity<EditorView>,
    #[cfg(all(test, feature = "ui-test-support"))]
    render_count: usize,
}

impl TimelineSurfaceView {
    fn new(editor: WeakEntity<EditorView>) -> Self {
        Self {
            editor,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn render_count(&self) -> usize {
        self.render_count
    }
}

impl Render for TimelineSurfaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let Some(editor) = self.editor.upgrade() else {
            return div().into_any_element();
        };
        editor.update(cx, |view, cx| {
            let main = if view.mode == EditorMode::Session {
                view.session_grid(window, cx)
            } else {
                view.arrangement(window, cx)
            };
            view.sync_waveform_detail_windows(window, cx);
            hex_widgets::panel_frame(theme::workspace_panel_style(), main)
                .debug_selector(|| "workspace-main-panel".into())
                .flex_1()
                .min_h_0()
                .into_any_element()
        })
    }
}

/// Child GPUI view for the bottom Device Panel surface.
pub(in crate::editor) struct DevicePanelSurfaceView {
    editor: WeakEntity<EditorView>,
    #[cfg(all(test, feature = "ui-test-support"))]
    render_count: usize,
}

impl DevicePanelSurfaceView {
    fn new(editor: WeakEntity<EditorView>) -> Self {
        Self {
            editor,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn render_count(&self) -> usize {
        self.render_count
    }
}

impl Render for DevicePanelSurfaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let Some(editor) = self.editor.upgrade() else {
            return div().into_any_element();
        };
        editor.update(cx, |view, cx| {
            let plan = view.surfaces.detail_plan;
            render_detail_surface(view, plan, true, window, cx)
        })
    }
}

/// Child GPUI view for the bottom Piano Roll / Audio Clip Detail surface.
pub(in crate::editor) struct ClipDetailSurfaceView {
    editor: WeakEntity<EditorView>,
    #[cfg(all(test, feature = "ui-test-support"))]
    render_count: usize,
}

impl ClipDetailSurfaceView {
    fn new(editor: WeakEntity<EditorView>) -> Self {
        Self {
            editor,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn render_count(&self) -> usize {
        self.render_count
    }
}

impl Render for ClipDetailSurfaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let Some(editor) = self.editor.upgrade() else {
            return div().into_any_element();
        };
        editor.update(cx, |view, cx| {
            let plan = view.surfaces.detail_plan;
            let element = render_detail_surface(view, plan, false, window, cx);
            view.restore_clip_control_focus(window, cx);
            element
        })
    }
}

fn render_detail_surface(
    view: &mut EditorView,
    plan: DetailSurfacePlan,
    device_panel: bool,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) -> AnyElement {
    let clip_view = view.render_clip_detail_surface(plan, device_panel, window, cx);
    if plan.open {
        hex_widgets::panel_frame(theme::workspace_panel_style(), clip_view)
            .debug_selector(|| "workspace-editor-panel".into())
            .flex_shrink_0()
            .into_any_element()
    } else {
        clip_view.into_any_element()
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use crate::editor::{
        clip_drag_ui_test::{audio_project, editor_window},
        playback_subviews::EditorWindowRoot,
    };
    use gpui::{TestAppContext, VisualTestContext};

    #[gpui::test]
    fn major_surfaces_mount_as_distinct_child_gpui_entities_and_repaint_independently(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        // Wrap EditorView in EditorWindowRoot (production cached shell) to verify
        // child surface notifications repaint without re-running EditorView::render.
        let _ = window.update(cx, |_, window, cx| {
            let editor = editor.clone();
            window.replace_root(cx, move |_, cx| EditorWindowRoot::new(editor, cx));
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();

        let (
            editor_id,
            browser_id,
            timeline_id,
            transport_id,
            detail_id,
            device_id,
            before_browser_renders,
            before_timeline_renders,
            before_transport_renders,
            before_detail_renders,
            before_device_renders,
            browser_entity,
        ) = editor.read_with(&visual, |view, cx| {
            (
                editor.entity_id(),
                view.surfaces.browser.entity_id(),
                view.surfaces.timeline.entity_id(),
                view.surfaces.transport.entity_id(),
                view.surfaces.clip_detail.entity_id(),
                view.surfaces.device_panel.entity_id(),
                view.surfaces.browser.read(cx).render_count(),
                view.surfaces.timeline.read(cx).render_count(),
                view.surfaces.transport.read(cx).render_count(),
                view.surfaces.clip_detail.read(cx).render_count(),
                view.surfaces.device_panel.read(cx).render_count(),
                view.surfaces.browser.clone(),
            )
        });

        let ids = [
            editor_id,
            browser_id,
            timeline_id,
            transport_id,
            detail_id,
            device_id,
        ];
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                assert_ne!(ids[i], ids[j], "child surface entities must be distinct");
            }
        }
        assert!(before_browser_renders >= 1);
        assert!(before_timeline_renders >= 1);
        assert!(before_transport_renders >= 1);
        assert!(before_detail_renders >= 1);
        assert_eq!(before_device_renders, 0);
        assert!(visual.debug_bounds("workspace-main-panel").is_some());
        assert!(visual.debug_bounds("resize-browser-hit-region").is_some());

        // Notifying the Browser child entity directly repaints BrowserSurfaceView.
        browser_entity.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        editor.read_with(&visual, |view, cx| {
            assert!(
                view.surfaces.browser.read(cx).render_count() > before_browser_renders,
                "BrowserSurfaceView must repaint when notified"
            );
        });

        // Switching the bottom pane to Device Panel mounts and renders DevicePanelSurfaceView
        // without re-rendering ClipDetailSurfaceView.
        let detail_renders_before_switch = editor.read_with(&visual, |view, cx| {
            view.surfaces.clip_detail.read(cx).render_count()
        });
        editor.update(&mut visual, |view, cx| {
            view.device_panel.active = true;
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, cx| {
            assert!(
                view.surfaces.device_panel.read(cx).render_count() >= 1,
                "DevicePanelSurfaceView must render when active"
            );
            assert_eq!(
                view.surfaces.clip_detail.read(cx).render_count(),
                detail_renders_before_switch,
                "ClipDetailSurfaceView must not render while DevicePanelSurfaceView is active"
            );
        });
    }
}
