//! Store selected PCM once. A release tail grows independently so short
//! clips need no speculative 30-second allocation or repeated body copies.
use super::{BlockRenderer, ExportControl, ExportError};
use hex_engine::Frame;

const ALLOCATION: &str = "could not reserve bounce samples";
const INCOMPLETE: &str = "bounce samples are incomplete";

pub(super) struct Samples<'a> {
    body: Vec<Frame>,
    tail: Vec<Frame>,
    selected: usize,
    maximum: usize,
    cursor: usize,
    control: &'a ExportControl,
}

impl<'a> Samples<'a> {
    pub(super) fn new(
        selected: u64,
        maximum: u64,
        control: &'a ExportControl,
    ) -> Result<Self, ExportError> {
        let maximum = usize::try_from(maximum).map_err(|_| ExportError::Invalid(ALLOCATION))?;
        let selected = usize::try_from(selected)
            .ok()
            .filter(|&n| n <= maximum)
            .ok_or(ExportError::Invalid(ALLOCATION))?;
        let mut body = Vec::new();
        body.try_reserve_exact(selected)
            .map_err(|_| ExportError::Invalid(ALLOCATION))?;
        Ok(Self {
            body,
            tail: Vec::new(),
            selected,
            maximum,
            cursor: 0,
            control,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.body.len() + self.tail.len()
    }

    /// The bounce loop splits its render exactly at the end of the selection.
    pub(super) fn append(&mut self, block: &[Frame]) -> Result<(), ExportError> {
        if self.body.len() < self.selected {
            if block.len() > self.selected - self.body.len() {
                return Err(ExportError::Invalid("bounce block exceeds selection"));
            }
            self.body.extend_from_slice(block);
        } else {
            if block.len() > self.maximum - self.len() {
                return Err(ExportError::Invalid("bounce tail exceeds frame budget"));
            }
            let needed = self.tail.len() + block.len();
            if needed > self.tail.capacity() {
                let capacity = needed
                    .max(self.tail.capacity().saturating_mul(2))
                    .min(self.maximum - self.selected);
                self.tail
                    .try_reserve_exact(capacity - self.tail.len())
                    .map_err(|_| ExportError::Invalid(ALLOCATION))?;
            }
            self.tail.extend_from_slice(block);
        }
        Ok(())
    }

    pub(super) fn truncate(&mut self, len: usize) {
        // Trimming cannot shorten the selected content.
        let tail = len.saturating_sub(self.selected);
        if tail == 0 {
            self.tail = Vec::new();
        } else {
            self.tail.truncate(tail);
        }
    }

    /// Apply a short linear de-click fade-out to the end of a cap-truncated
    /// tail without touching the selected `[0..selected)` region.
    pub(super) fn fade_out_tail(&mut self, fade_frames: usize) {
        let count = fade_frames.min(self.tail.len());
        if count == 0 {
            return;
        }
        let start = self.tail.len() - count;
        let denom = count as f32;
        for (i, frame) in self.tail[start..].iter_mut().enumerate() {
            let gain = (count - 1 - i) as f32 / denom;
            frame[0] *= gain;
            frame[1] *= gain;
        }
    }
}

impl BlockRenderer for Samples<'_> {
    fn render_block(&mut self, output: &mut [Frame]) -> Result<(), ExportError> {
        self.control.check()?;
        let end = self
            .cursor
            .checked_add(output.len())
            .filter(|&n| n <= self.len())
            .ok_or(ExportError::Invalid(INCOMPLETE))?;
        let body_count = self
            .body
            .len()
            .saturating_sub(self.cursor)
            .min(output.len());
        let (body, tail) = output.split_at_mut(body_count);
        if !body.is_empty() {
            body.copy_from_slice(&self.body[self.cursor..self.cursor + body_count]);
        }
        if !tail.is_empty() {
            let tail_end = end - self.body.len();
            tail.copy_from_slice(&self.tail[tail_end - tail.len()..tail_end]);
        }
        self.cursor = end;
        Ok(())
    }

    fn before_publication(&mut self) -> Result<(), ExportError> {
        self.control.check()?;
        if self.body.len() != self.selected || self.cursor != self.len() {
            return Err(ExportError::Invalid(INCOMPLETE));
        }
        Ok(())
    }
}

#[test]
fn tail_storage_is_lazy_bounded_and_readable_across_the_selection() {
    let control = ExportControl::default();
    let mut audio = Samples::new(3, 10, &control).unwrap();
    audio.append(&[[1.; 2]; 3]).unwrap();
    assert_eq!(audio.tail.capacity(), 0);
    let body = audio.body.as_ptr();
    for n in 2..=8 {
        audio.append(&[[n as f32; 2]]).unwrap();
    }
    assert_eq!(audio.body.as_ptr(), body);
    assert!(audio.append(&[[9.; 2]]).is_err());
    audio.truncate(8);
    let mut output = [[0.; 2]; 8];
    audio.render_block(&mut output[..2]).unwrap();
    audio.render_block(&mut output[2..6]).unwrap();
    audio.render_block(&mut output[6..]).unwrap();
    assert_eq!(output.map(|s| s[0]), [1., 1., 1., 2., 3., 4., 5., 6.]);
    audio.before_publication().unwrap();
    assert!(audio.render_block(&mut output[..1]).is_err());
}
