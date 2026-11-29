//! Per-pad latency compensation delay ring with O(1) quiescence tracking.

use super::*;

pub(super) struct DrumCompensationDelay {
    frames: Vec<StereoFrame>,
    next: usize,
    non_zero_remaining: usize,
}

impl DrumCompensationDelay {
    pub(super) fn new_on_control(len: usize) -> Self {
        Self {
            frames: vec![[0.0; 2]; len],
            next: 0,
            non_zero_remaining: 0,
        }
    }

    pub(super) fn process(&mut self, samples: &mut [StereoFrame]) {
        let len = self.frames.len();
        if len == 0 || samples.is_empty() {
            return;
        }
        let n = samples.len();
        if self.non_zero_remaining == 0 && samples.iter().all(|s| s[0] == 0.0 && s[1] == 0.0) {
            self.next = (self.next + n) % len;
            return;
        }
        let mut next = self.next;
        let mut last_nonzero_from_end = 0_usize;
        for (i, sample) in samples.iter_mut().enumerate() {
            let input = *sample;
            if input[0] != 0.0 || input[1] != 0.0 {
                last_nonzero_from_end = n - i;
            }
            let out = self.frames[next];
            self.frames[next] = input;
            next += 1;
            if next == len {
                next = 0;
            }
            *sample = out;
        }
        self.next = next;
        let decayed = self.non_zero_remaining.saturating_sub(n);
        if last_nonzero_from_end > 0 {
            let from_input = len.saturating_sub(last_nonzero_from_end - 1);
            self.non_zero_remaining = decayed.max(from_input);
        } else {
            self.non_zero_remaining = decayed;
        }
    }

    pub(super) fn reset(&mut self) {
        if self.non_zero_remaining > 0 {
            self.frames.fill([0.0; 2]);
            self.non_zero_remaining = 0;
        }
        self.next = 0;
    }

    #[inline]
    pub(super) fn is_quiet(&self) -> bool {
        self.non_zero_remaining == 0
    }

    pub(super) fn copy_from(&mut self, other: &Self) {
        if self.frames.len() == other.frames.len() {
            if self.non_zero_remaining > 0 || other.non_zero_remaining > 0 {
                self.frames.copy_from_slice(&other.frames);
            }
            self.next = other.next;
            self.non_zero_remaining = other.non_zero_remaining;
        }
    }

    pub(super) fn storage_bytes(&self) -> usize {
        self.frames
            .capacity()
            .saturating_mul(std::mem::size_of::<StereoFrame>())
    }
}
