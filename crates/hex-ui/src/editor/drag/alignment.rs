//! Per-gesture arrangement landmarks. The pointer path only searches the
//! sorted frames. Analysis is confined to visible, unprocessed resident audio.
use super::ClipDrag;
use crate::editor::EditorView;
use gpui::Context;
use std::{
    collections::HashSet,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct Region {
    waveform: Arc<hex_session::CachedWaveform>,
    source: std::ops::Range<usize>,
    start: u64,
}

fn attacks(regions: Vec<Region>, cancel: &AtomicBool) -> Vec<u64> {
    let mut frames = Vec::new();
    for region in regions {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let Some(pcm) = region.waveform.resident_source_pcm() else {
            continue;
        };
        let Some(samples) = pcm.frames().get(region.source) else {
            continue;
        };
        if let Ok(onsets) = hex_engine::detect_transients(samples, pcm.sample_rate(), &mut || {
            cancel.load(Ordering::Acquire)
        }) {
            frames.extend(
                onsets
                    .into_iter()
                    .filter_map(|offset| region.start.checked_add(offset)),
            );
        }
    }
    frames
}

impl EditorView {
    pub(in crate::editor) fn capture_alignment(&self, drag: &ClipDrag, cx: &mut Context<Self>) {
        if drag.snap_grid.is_off() {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let project = &state.project;
        let viewport = drag.viewport();
        let Some(end) = viewport.end() else {
            return;
        };
        let moving = drag
            .group
            .borrow()
            .ids
            .iter()
            .copied()
            .collect::<HashSet<_>>();
        let mut frames = project
            .arrangement_locators()
            .iter()
            .map(|l| l.frame())
            .collect::<Vec<_>>();
        let mut regions = Vec::new();
        let time = |beat| project.tempo_map().beat_to_frame(beat).ok();
        for track in project.tracks().iter().filter(|t| {
            self.timeline_caches.drag_lanes.contains_key(&t.id())
                && self.arrangement_track_visible(t.id())
        }) {
            for clip in track.clips() {
                if moving.contains(&clip.id()) || !self.arrangement_clip_visible(clip.id()) {
                    continue;
                }
                let Some(right) = clip.start().checked_add(clip.duration()) else {
                    continue;
                };
                frames.extend([clip.start(), right]);
                if clip.audio_edit().is_some()
                    || clip.looping()
                    || clip.source_phase() != 0
                    || right <= viewport.start
                    || clip.start() >= end
                {
                    continue;
                }
                let Some(waveform) = state.waveforms.get(&clip.asset()) else {
                    continue;
                };
                let Some(pcm) = waveform.resident_source_pcm() else {
                    continue;
                };
                if pcm.sample_rate() != project.sample_rate() {
                    continue;
                }
                let start = clip.start().max(viewport.start);
                let Some(source) = clip.source_offset().checked_add(start - clip.start()) else {
                    continue;
                };
                let Some(limit) = source.checked_add(right.min(end) - start) else {
                    continue;
                };
                if let (Ok(first), Ok(last)) = (usize::try_from(source), usize::try_from(limit)) {
                    regions.push(Region {
                        waveform: Arc::clone(waveform),
                        source: first..last,
                        start,
                    });
                }
            }
            for clip in track.midi_clips() {
                if moving.contains(&clip.id()) || !self.arrangement_clip_visible(clip.id()) {
                    continue;
                }
                frames.extend(time(clip.start()));
                if let Some(right) = clip.start().raw().checked_add(clip.length().raw()) {
                    frames.extend(time(hex_project::BeatTime::from_raw(right)));
                }
            }
            frames.extend(track.gain_envelope().iter().filter_map(|p| time(p.beat)));
            for lane in track.devices().iter().flat_map(|d| d.automation()) {
                frames.extend(lane.points.iter().filter_map(|p| time(p.beat)));
            }
        }
        drag.group.borrow_mut().landmarks.extend(frames);
        if regions.is_empty() {
            return;
        }
        let group = Rc::downgrade(&drag.group);
        let cancel = Arc::clone(&drag.group.borrow().landmarks.cancel);
        let task = cx
            .background_executor()
            .spawn(async move { attacks(regions, &cancel) });
        cx.spawn(async move |this, cx| {
            let onsets = task.await;
            if onsets.is_empty() {
                return;
            }
            let _ = this.update(cx, |view, cx| {
                let Some(group) = group.upgrade() else {
                    return;
                };
                let Some(active) = view
                    .interaction
                    .active_clip_drag
                    .clone()
                    .filter(|d| Rc::ptr_eq(&d.group, &group) && view.drag_start_is_current(d))
                else {
                    return;
                };
                group.borrow_mut().landmarks.extend(onsets);
                if let Some((x, y)) = active.last_pointer.get() {
                    let (preview, hovered) = view.clip_drag_drop_position(&active, x, y);
                    active.preview.set(preview);
                    active.lane_hovered.set(hovered);
                    view.sync_held_clip_move_audition();
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    #[test]
    fn detected_attack_is_relative_to_the_cropped_timeline_region_and_cancellable() {
        let mut frames = vec![[0.0; 2]; 96_000];
        frames[24_000] = [0.7, -0.7];
        let waveform = Arc::new(
            hex_media::waveform::summarize(&hex_engine::Audio::new(48_000, frames).unwrap(), 256)
                .unwrap(),
        );
        let region = || Region {
            waveform: Arc::clone(&waveform),
            source: 12_000..60_000,
            start: 40_000,
        };
        let found = attacks(vec![region()], &AtomicBool::new(false));
        assert!(found.iter().any(|frame| frame.abs_diff(52_000) < 128));
        assert!(attacks(vec![region()], &AtomicBool::new(true)).is_empty());
    }
}
