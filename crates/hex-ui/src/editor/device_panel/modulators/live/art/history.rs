//! A short history of measured levels. The horizontal axis counts observations,
//! not individual audio samples. A stalled transport adds no synthetic motion.
use super::*;
use std::{cell::RefCell, collections::HashMap};

pub(super) type Shared = Rc<RefCell<History>>;

/// Grid and detail elements can be remounted on any editor repaint. Keep
/// their measured levels together for the current project revision only.
#[derive(Default)]
pub(in crate::editor::device_panel) struct Histories {
    project: Option<(u64, u64)>,
    by_source: HashMap<(DeviceId, ModulationSourceId), Shared>,
}

pub(super) fn shared(
    view: &EditorView,
    device: DeviceId,
    source: ModulationSourceId,
) -> Option<Shared> {
    let key = Some((view.project_generation, view.state.as_ref()?.revision));
    let mut histories = view.device_panel.modulation_histories.borrow_mut();
    if histories.project != key {
        histories.by_source.clear();
        histories.project = key;
    }
    Some(Rc::clone(
        histories.by_source.entry((device, source)).or_default(),
    ))
}

const CAPACITY: usize = 48;
pub(super) const TIP: f32 = 0.94;

#[derive(Default)]
pub(super) struct History {
    levels: std::collections::VecDeque<f32>,
    last_frame: Option<u64>,
    pub(super) revision: u64,
}

impl History {
    pub(super) fn observe(&mut self, frame: Option<u64>, value: Option<f32>) -> bool {
        let Some((frame, value)) = frame.zip(value) else {
            let changed = !self.levels.is_empty();
            self.levels.clear();
            self.last_frame = None;
            if changed {
                self.revision = self.revision.wrapping_add(1);
            }
            return changed;
        };
        if let Some(previous) = self.last_frame {
            if previous > frame {
                self.levels.clear();
            } else if previous == frame && self.levels.back() == Some(&value) {
                return false;
            }
        }
        self.last_frame = Some(frame);
        if self.levels.len() == CAPACITY {
            if self.levels.iter().all(|v| *v == value) {
                return false;
            }
            self.levels.pop_front();
        }
        self.levels.push_back(value);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub(super) fn stroke(&self, plot: &Plot, detail: bool, color: u32) -> Option<Div> {
        let len = self.levels.len();
        if len < 2 {
            return None;
        }
        let mut levels = [0.; CAPACITY];
        for (height, value) in levels.iter_mut().zip(&self.levels) {
            *height = 1. - plot.height(*value);
        }
        let width = (2. * TIP - 1.) * (len - 1) as f32 / (CAPACITY - 1) as f32;
        Some(
            div()
                .absolute()
                .h_full()
                .right(relative(1. - TIP))
                .w(relative(width))
                .debug_selector(move || {
                    if detail {
                        "modulation-detail-history".into()
                    } else {
                        "modulation-slot-history".into()
                    }
                })
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let mut line = PathBuilder::stroke(px(if detail { 1.8 } else { 1.3 }));
                            for (i, &height) in levels[..len].iter().enumerate() {
                                let at = bounds.origin
                                    + point(
                                        bounds.size.width * (i as f32 / (len - 1) as f32),
                                        bounds.size.height * height,
                                    );
                                if i == 0 {
                                    line.move_to(at);
                                } else {
                                    line.line_to(at);
                                }
                            }
                            if let Ok(path) = line.build() {
                                window.paint_path(path, rgb(color));
                            }
                        },
                    )
                    .size_full(),
                ),
        )
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    #[test]
    fn history_rolls_only_for_new_observations_and_clears_on_lost_or_rewound_audio() {
        let mut history = History::default();
        for n in 0..=CAPACITY {
            let sample = n as f32 / CAPACITY as f32;
            assert!(history.observe(Some(n as u64), Some(sample)));
            assert!(!history.observe(Some(n as u64), Some(sample)));
        }
        assert_eq!(history.levels.len(), CAPACITY);
        assert_eq!(history.levels.front(), Some(&(1. / CAPACITY as f32)));
        assert!(history.observe(Some(0), Some(0.1)));
        assert_eq!(history.levels.len(), 1);
        assert!(history.observe(None, None));
        assert!(history.levels.is_empty());
        for n in 0..CAPACITY {
            assert!(history.observe(Some(n as u64), Some(0.3)));
        }
        assert!(!history.observe(Some(CAPACITY as u64), Some(0.3)));
    }
}
