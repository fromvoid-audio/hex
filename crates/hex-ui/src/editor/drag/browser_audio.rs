//! Browser audio drag lifecycle, Arrangement projection, and drop execution.

use super::logic::DropPreview;
use super::payloads::{
    BrowserAudioDrag, BrowserDropCandidate, BrowserDropDestination, browser_candidate,
    browser_start,
};
use crate::editor::{EditorMode, EditorView};
use gpui::{Context, Window};
use hex_session::service::{AudioPreview, Request};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

impl EditorView {
    pub(in crate::editor) fn audio_file_drag_payload(
        &self,
        path: std::path::PathBuf,
        label: String,
        browser_generation: Option<u64>,
        metadata: Rc<RefCell<Option<Rc<AudioPreview>>>>,
        metadata_error: Rc<RefCell<Option<String>>>,
    ) -> Option<BrowserAudioDrag> {
        let state = self.state.as_ref()?;
        let viewport = self.visible_viewport(state.timeline_frames);
        Some(BrowserAudioDrag {
            project_generation: self.project_generation,
            revision: state.revision,
            browser_generation,
            sample_rate: state.project.sample_rate(),
            path,
            project_asset: None,
            label,
            viewport_start: viewport.start,
            viewport_length: viewport.length,
            scroll: Default::default(),
            snap_grid: self.snap_grid,
            snap_modifier: Rc::new(Cell::new(false)),
            copy_modifier: Rc::new(Cell::new(false)),
            metadata,
            metadata_error,
            preview: Rc::new(Cell::new(None)),
            destination: Rc::new(Cell::new(None)),
            insertion_line_y: Rc::new(Cell::new(None)),
            lane_hovered: Rc::new(Cell::new(false)),
            last_pointer: Rc::new(Cell::new(None)),
        })
    }

    pub(in crate::editor) fn begin_browser_audio_drag(&mut self, drag: &BrowserAudioDrag) {
        self.retire_active_clip_drag();
        self.device_panel.active_native_drag = None;
        self.device_panel.sampler_load.header_insertion_line_y = None;
        self.browser.active_audio_drag = Some(drag.clone());
    }

    pub(in crate::editor) fn browser_audio_drag_is_current(&self, drag: &BrowserAudioDrag) -> bool {
        if !self
            .browser
            .active_audio_drag
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(&active.destination, &drag.destination))
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || drag
                .browser_generation
                .is_some_and(|generation| self.browser.scan_generation() != generation)
        {
            return false;
        }
        self.state.as_ref().is_some_and(|state| {
            let viewport = self.visible_viewport(state.timeline_frames);
            self.project_generation == drag.project_generation
                && state.revision == drag.revision
                && drag.project_asset.is_none_or(|asset| {
                    self.browser.section == crate::editor::browser::BrowserSection::ProjectSamples
                        && state.project.existing_import_frames(asset).is_ok()
                })
                && state.project.sample_rate() == drag.sample_rate
                && viewport.start == drag.viewport().start
                && viewport.length == drag.viewport().length
                && self.snap_grid == drag.snap_grid
        })
    }

    pub(in crate::editor) fn browser_audio_drop_position(
        &mut self,
        drag: &BrowserAudioDrag,
        pointer_x: f32,
        pointer_y: f32,
    ) -> (Option<DropPreview>, bool) {
        self.device_panel.sampler_load.header_insertion_line_y = if drag.project_asset.is_none() {
            self.painted_sampler_track_gap(gpui::point(gpui::px(pointer_x), gpui::px(pointer_y)))
                .map(|(_, line)| line)
        } else {
            None
        };
        if !self.browser_audio_drag_is_current(drag) {
            drag.destination.set(None);
            drag.insertion_line_y.set(None);
            return (None, false);
        }
        if self.mode == EditorMode::Session {
            // Console receivers own their stable cell/scene target. Browser
            // row moves must not project into retained Arrangement geometry.
            drag.insertion_line_y.set(None);
            return (None, false);
        }
        let Some(state) = self.state.as_ref() else {
            drag.destination.set(None);
            drag.insertion_line_y.set(None);
            return (None, true);
        };
        if let Some((before_track, timeline, line_y)) =
            self.painted_track_insertion_target(pointer_x, pointer_y)
        {
            let Some(start) = browser_start(
                &state.project,
                drag.viewport().start,
                drag.viewport().length,
                drag.snap_grid
                    .with_platform_modifier(drag.snap_modifier.get()),
                pointer_x,
                timeline,
            ) else {
                drag.destination.set(None);
                drag.insertion_line_y.set(None);
                return (None, true);
            };
            drag.destination.set(Some(BrowserDropDestination::NewTrack {
                before_track,
                start,
            }));
            drag.insertion_line_y.set(Some(line_y));
            return (None, true);
        }
        if let Some((target, lane)) = self.hovered_drag_target(pointer_x, pointer_y) {
            let Some(start) = browser_start(
                &state.project,
                drag.viewport().start,
                drag.viewport().length,
                drag.snap_grid
                    .with_platform_modifier(drag.snap_modifier.get()),
                pointer_x,
                lane,
            ) else {
                drag.destination.set(None);
                drag.insertion_line_y.set(None);
                return (None, true);
            };
            drag.destination
                .set(Some(BrowserDropDestination::ExistingTrack {
                    track: target,
                    start,
                }));
            drag.insertion_line_y.set(None);
            let preview = drag
                .metadata
                .borrow()
                .clone()
                .filter(|metadata| metadata.sample_rate == state.project.sample_rate())
                .and_then(|metadata| {
                    browser_candidate(BrowserDropCandidate {
                        project: &state.project,
                        viewport_start: drag.viewport().start,
                        viewport_length: drag.viewport().length,
                        snap_grid: drag.snap_grid,
                        snap_modifier: drag.snap_modifier.get(),
                        pointer_x,
                        lane,
                        duration: metadata.playback_frames,
                        target_track: target,
                    })
                });
            return (preview, true);
        }
        drag.destination.set(None);
        drag.insertion_line_y.set(None);
        (None, false)
    }

    pub(in crate::editor) fn refresh_browser_audio_drag(&mut self, drag: &BrowserAudioDrag) {
        if !self.browser_audio_drag_is_current(drag) {
            drag.preview.set(None);
            drag.destination.set(None);
            drag.insertion_line_y.set(None);
            drag.lane_hovered.set(false);
            return;
        }
        if self.mode == EditorMode::Session {
            if let Some(BrowserDropDestination::Console(target)) = drag.destination.get()
                && !self.console_target_exists(target)
            {
                drag.destination.set(None);
            }
            return;
        }
        let Some((pointer_x, pointer_y)) = drag.last_pointer.get() else {
            return;
        };
        let (preview, lane_hovered) = self.browser_audio_drop_position(drag, pointer_x, pointer_y);
        drag.preview.set(preview);
        drag.lane_hovered.set(lane_hovered);
    }

    pub(in crate::editor) fn clear_browser_audio_drag(&mut self, drag: &BrowserAudioDrag) {
        if self
            .browser
            .active_audio_drag
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(&active.destination, &drag.destination))
        {
            self.browser.active_audio_drag = None;
            self.device_panel.sampler_load.header_insertion_line_y = None;
        }
        drag.preview.set(None);
        drag.destination.set(None);
        drag.insertion_line_y.set(None);
        drag.lane_hovered.set(false);
        drag.last_pointer.set(None);
        drag.scroll.set(Default::default());
    }

    pub(in crate::editor) fn cancel_active_browser_audio_drag(&mut self) -> bool {
        let Some(drag) = self.browser.active_audio_drag.clone() else {
            return false;
        };
        self.clear_browser_audio_drag(&drag);
        true
    }

    pub(in crate::editor) fn drop_browser_audio(
        &mut self,
        drag: &BrowserAudioDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        drag.snap_modifier.set(window.modifiers().platform);
        drag.copy_modifier.set(window.modifiers().alt);
        let current = self.browser_audio_drag_is_current(drag);
        let (preview, lane_hovered) = self.browser_audio_drop_position(
            drag,
            f32::from(window.mouse_position().x),
            f32::from(window.mouse_position().y),
        );
        drag.preview.set(preview);
        drag.lane_hovered.set(lane_hovered);
        if !current {
            self.browser.active_audio_drag = None;
            cx.notify();
            return;
        }
        let destination = drag.destination.get();
        if destination.is_none() {
            self.browser.active_audio_drag = None;
            cx.notify();
            return;
        }
        let metadata_valid = drag.metadata.borrow().as_ref().is_none_or(|metadata| {
            metadata.sample_rate == drag.sample_rate
                && match destination {
                    Some(BrowserDropDestination::ExistingTrack { .. }) => preview.is_some(),
                    Some(BrowserDropDestination::NewTrack { start, .. }) => {
                        metadata.playback_frames > 0
                            && start.checked_add(metadata.playback_frames).is_some()
                    }
                    Some(BrowserDropDestination::Console(_)) | None => false,
                }
        });
        if !metadata_valid {
            self.browser.active_audio_drag = None;
            self.error = Some("audio drop canceled · preview duration is invalid".into());
            cx.notify();
            return;
        }
        let Some(destination) = destination else {
            self.browser.active_audio_drag = None;
            cx.notify();
            return;
        };
        let request = if let Some(asset) = drag.project_asset {
            let destination = match destination {
                BrowserDropDestination::ExistingTrack { track, start } => {
                    hex_session::import_batch::AudioBatchDestination::Track { track, start }
                }
                BrowserDropDestination::NewTrack {
                    before_track,
                    start,
                } => hex_session::import_batch::AudioBatchDestination::NewTracks {
                    before_track,
                    start,
                },
                BrowserDropDestination::Console(_) => {
                    self.clear_browser_audio_drag(drag);
                    return;
                }
            };
            Request::InsertProjectSample {
                project_generation: drag.project_generation,
                revision: drag.revision,
                asset,
                destination,
                new_track_gain: None,
                warp: hex_project::AudioImportWarp::Off,
                audition_timing: None,
            }
        } else {
            match destination {
                BrowserDropDestination::Console(_) => {
                    self.clear_browser_audio_drag(drag);
                    self.error = Some("sample drop canceled · choose a console cell".into());
                    cx.notify();
                    return;
                }
                BrowserDropDestination::ExistingTrack { track, start } => {
                    Request::ImportToTrackWithOverwrite {
                        path: drag.path.clone(),
                        track,
                        start,
                    }
                }
                BrowserDropDestination::NewTrack {
                    before_track,
                    start,
                } => Request::ImportToNewTrack {
                    path: drag.path.clone(),
                    before_track,
                    start,
                },
            }
        };
        if self.enqueue_sample_drop(request, drag, destination) {
            self.stop_browser_preview_for_drop();
            if self.audio_pub.recovery.deferred_edit.is_none() {
                self.status = "importing sample to arrangement".into();
            }
        }
        self.clear_browser_audio_drag(drag);
        cx.notify();
    }
}
