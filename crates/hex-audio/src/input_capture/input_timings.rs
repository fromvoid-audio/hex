//! Retain the exact device stamps, sharing only identical callback layouts.
//! Keep the newest callback separate until its last split packet arrives.
use super::{InputTakeEnd, InputTiming};
use std::io;

pub(super) const MAX_TIMING: usize = 8_388_608;
const MAX_LAYOUTS: usize = 1_048_576;

struct Layout {
    first: usize,
    start: u64,
    frames: u32,
    offset: u32,
}

/// Original callback stamps with shared frame and offset metadata.
/// New callbacks can be added up to the device-time and layout budgets.
pub struct InputTimings<T = cpal::StreamInstant> {
    stamps: crate::timing_pages::TimingPages<T>,
    layouts: Vec<Layout>,
    last: Option<InputTiming<T>>,
}

impl<T> Default for InputTimings<T> {
    fn default() -> Self {
        Self {
            stamps: Default::default(),
            layouts: Vec::new(),
            last: None,
        }
    }
}

impl<T: Copy> InputTimings<T> {
    pub fn len(&self) -> usize {
        self.stamps.len() + usize::from(self.last.is_some())
    }
    pub fn is_empty(&self) -> bool {
        self.last.is_none()
    }
    pub fn last(&self) -> Option<&InputTiming<T>> {
        self.last.as_ref()
    }
    pub fn iter(&self) -> impl Iterator<Item = InputTiming<T>> + '_ {
        let mut layout = 0;
        self.stamps
            .iter()
            .copied()
            .enumerate()
            .map(move |(i, captured_at)| {
                if self
                    .layouts
                    .get(layout + 1)
                    .is_some_and(|next| next.first == i)
                {
                    layout += 1;
                }
                let run = &self.layouts[layout];
                InputTiming {
                    captured_at,
                    frames: run.frames,
                    offset_frames: run.offset,
                    take_start: run.start + (i - run.first) as u64 * u64::from(run.frames),
                }
            })
            .chain(self.last)
    }

    #[cfg(test)]
    pub(super) fn allocated_bytes(&self) -> usize {
        self.stamps.allocated_bytes() + self.layouts.capacity() * size_of::<Layout>()
    }

    pub(super) fn last_mut(&mut self) -> Option<&mut InputTiming<T>> {
        self.last.as_mut()
    }

    pub fn push(&mut self, next: InputTiming<T>) -> Result<(), InputTakeEnd> {
        if self.len() >= MAX_TIMING {
            return Err(InputTakeEnd::TimingLimit);
        }
        if let Some(item) = self.last {
            let first = self.stamps.len();
            let common = self.layouts.last().is_some_and(|run| {
                run.frames == item.frames
                    && run.offset == item.offset_frames
                    && run
                        .start
                        .checked_add((first - run.first) as u64 * u64::from(run.frames))
                        == Some(item.take_start)
            });
            let storage =
                |_| InputTakeEnd::Storage(io::Error::other("could not reserve input timing index"));
            if !common {
                if self.layouts.len() >= MAX_LAYOUTS {
                    return Err(InputTakeEnd::TimingLimit);
                }
                self.layouts.try_reserve(1).map_err(storage)?;
            }
            self.stamps.try_push(item.captured_at).map_err(storage)?;
            if !common {
                self.layouts.push(Layout {
                    first,
                    start: item.take_start,
                    frames: item.frames,
                    offset: item.offset_frames,
                });
            }
        }
        self.last = Some(next);
        Ok(())
    }

    // A writer fault can leave the file inside any previously queued block.
    pub(super) fn truncate(&mut self, frames: u64) {
        let kept = self
            .iter()
            .take_while(|span| span.take_start < frames)
            .enumerate()
            .last();
        let Some((i, mut last)) = kept else {
            *self = Self::default();
            return;
        };
        last.frames = u64::from(last.frames).min(frames - last.take_start) as u32;
        self.last = Some(last);
        self.stamps.truncate(i);
        self.layouts.retain(|run| run.first < i);
    }
}

#[cfg(test)]
impl<T: Copy> From<Vec<InputTiming<T>>> for InputTimings<T> {
    fn from(value: Vec<InputTiming<T>>) -> Self {
        let mut index = Self::default();
        for entry in value {
            index.push(entry).unwrap();
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_failure_keeps_a_partial_callback_across_clock_pages() {
        let mut history = InputTimings::default();
        for n in 0..9000 {
            history
                .push(InputTiming {
                    take_start: n * 64,
                    frames: 64,
                    captured_at: n * 97,
                    offset_frames: 0,
                })
                .unwrap();
        }
        for kept in [8193, 8192, 4096, 1] {
            history.truncate(kept * 64 + 13);
            let last = history.iter().last().unwrap();
            assert_eq!(history.len(), kept as usize + 1);
            assert_eq!(
                (last.take_start, last.frames, last.captured_at),
                (kept * 64, 13, kept * 97)
            );
        }
        history.truncate(0);
        assert!(history.is_empty());
    }
}
