//! A released sample drop keeps its paint until the matching import receipt.
//! Input cancellation and browser scan changes only affect the held payload.
use super::{
    EditorView,
    drag::{BrowserAudioDrag, BrowserDropDestination, DropPreview},
    pending_edit::{Disposition, Receipt},
};
use hex_session::service::{AudioPreview, Event, Request};
use std::{path::PathBuf, rc::Rc};

pub(super) struct PendingSampleDrop {
    receipt: Receipt,
    path: PathBuf,
    project_asset: Option<hex_project::AssetId>,
    destination: BrowserDropDestination,
    pub(super) preview: Option<DropPreview>,
    pub(super) insertion_line_y: Option<f32>,
    pub(super) metadata: Option<Rc<AudioPreview>>,
}

impl EditorView {
    pub(super) fn enqueue_sample_drop(
        &mut self,
        request: Request,
        drag: &BrowserAudioDrag,
        destination: BrowserDropDestination,
    ) -> bool {
        if self.browser.pending_sample_drop.is_some() {
            return false;
        }
        self.browser.pending_sample_drop = Some(PendingSampleDrop {
            receipt: Receipt::new(self.project_generation),
            path: drag.path.clone(),
            project_asset: drag.project_asset,
            destination,
            preview: drag.preview.get(),
            insertion_line_y: drag.insertion_line_y.get(),
            metadata: drag.waveform_slot.metadata(),
        });
        if self.enqueue(request) {
            true
        } else {
            self.browser.pending_sample_drop = None;
            false
        }
    }

    pub(super) fn pending_sample_drop_matches(&self, request: &Request) -> bool {
        use hex_session::import_batch::AudioBatchDestination;
        let Some(drop) = &self.browser.pending_sample_drop else {
            return false;
        };
        drop.receipt.is_queued()
            && match (drop.destination, request) {
                (
                    destination,
                    Request::InsertProjectSample {
                        asset,
                        destination: target,
                        ..
                    },
                ) => {
                    let matches_destination = match (destination, target) {
                        (
                            BrowserDropDestination::ExistingTrack { track, start },
                            AudioBatchDestination::Track { track: t, start: s },
                        ) => (track, start) == (*t, *s),
                        (
                            BrowserDropDestination::NewTrack {
                                before_track,
                                start,
                            },
                            AudioBatchDestination::NewTracks {
                                before_track: t,
                                start: s,
                            },
                        ) => (before_track, start) == (*t, *s),
                        (BrowserDropDestination::Console(a), AudioBatchDestination::Console(b)) => {
                            a == *b
                        }
                        _ => false,
                    };
                    drop.project_asset == Some(*asset) && matches_destination
                }
                (
                    BrowserDropDestination::ExistingTrack { track, start },
                    Request::ImportToTrackWithOverwrite {
                        path,
                        track: t,
                        start: s,
                    },
                ) => drop.path == *path && (track, start) == (*t, *s),
                (
                    BrowserDropDestination::NewTrack {
                        before_track,
                        start,
                    },
                    Request::ImportToNewTrack {
                        path,
                        before_track: t,
                        start: s,
                    }
                    | Request::ImportToNewTrackWithGain {
                        path,
                        before_track: t,
                        start: s,
                        ..
                    },
                ) => drop.path == *path && (before_track, start) == (*t, *s),
                (
                    BrowserDropDestination::ExistingTrack { track, start },
                    Request::ImportAudioBatch {
                        paths,
                        destination: AudioBatchDestination::Track { track: t, start: s },
                        ..
                    },
                ) => {
                    paths.as_slice() == std::slice::from_ref(&drop.path)
                        && (track, start) == (*t, *s)
                }
                (
                    BrowserDropDestination::NewTrack {
                        before_track,
                        start,
                    },
                    Request::ImportAudioBatch {
                        paths,
                        destination:
                            AudioBatchDestination::NewTracks {
                                before_track: t,
                                start: s,
                            },
                        ..
                    },
                ) => {
                    paths.as_slice() == std::slice::from_ref(&drop.path)
                        && (before_track, start) == (*t, *s)
                }
                (
                    BrowserDropDestination::Console(target),
                    Request::ImportAudioBatch {
                        paths,
                        destination: AudioBatchDestination::Console(t),
                        ..
                    },
                ) => target == *t && paths.as_slice() == std::slice::from_ref(&drop.path),
                _ => false,
            }
    }

    pub(super) fn sample_drop_submitted(&mut self) {
        if let Some(drop) = &mut self.browser.pending_sample_drop {
            drop.receipt.submitted(self.worker_requests_pending);
        }
    }

    pub(super) fn sample_drop_complete(&mut self, event: &Event) {
        let Some(drop) = &mut self.browser.pending_sample_drop else {
            return;
        };
        let disposition = drop.receipt.observe(
            self.project_generation,
            event.project_replaced,
            event.request_complete,
        );
        if disposition == Disposition::Waiting {
            return;
        }
        // A single gap drop mints one track, but file imports do not always
        // return a Created value. Compare the receipt with the pre-install
        // identity frontier rather than guessing from filtered row indices.
        if disposition == Disposition::Terminal
            && event.error.is_none()
            && matches!(drop.destination, BrowserDropDestination::NewTrack { .. })
            && let Some(previous) = &self.state
            && let Some(track) = event
                .state
                .project
                .tracks()
                .iter()
                .find(|track| track.id().value() >= previous.project.next_identity())
        {
            self.timeline_nav
                .arrangement_focus
                .reveal_created_track(track.id());
            if self.mode == super::EditorMode::Arrangement {
                self.tracks.layout.pending_reveal_track = Some(track.id());
            }
        }
        self.browser.pending_sample_drop = None;
    }

    pub(super) fn sample_drop_target(&self) -> Option<BrowserDropDestination> {
        self.browser
            .pending_sample_drop
            .as_ref()
            .map(|drop| drop.destination)
            .or_else(|| self.displayed_browser_audio_drag()?.destination.get())
    }

    pub(super) fn displayed_browser_audio_drag(&self) -> Option<&BrowserAudioDrag> {
        self.browser
            .active_audio_drag
            .as_ref()
            .filter(|drag| self.browser_audio_drag_is_current(drag))
    }
}
