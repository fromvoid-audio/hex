//! An effect consumes the instrument's already ordered segment in sample order.
//! Each stage owns its scratch, so worker dispatch and bypass splits borrow
//! neither the engine's next track nor the instrument's event storage.
use crate::NativeInstrumentEvent;

/// A full note query plus the initial three channel expression values.
pub struct EffectNoteInput {
    events: [NativeInstrumentEvent; Self::CAPACITY],
    next: usize,
    end: usize,
    frame: usize,
    frames: usize,
}

impl Default for EffectNoteInput {
    fn default() -> Self {
        Self {
            events: [NativeInstrumentEvent::PitchBend {
                frame_offset: 0,
                value: 0,
            }; Self::CAPACITY],
            next: 0,
            end: 0,
            frame: 0,
            frames: 0,
        }
    }
}

impl EffectNoteInput {
    pub const CAPACITY: usize = 259;

    pub fn clear(&mut self) {
        self.next = 0;
        self.end = 0;
        self.frame = 0;
        self.frames = 0;
    }

    pub(crate) fn stage(&mut self, events: &[NativeInstrumentEvent], frames: usize) {
        self.clear();
        self.events[..events.len()].copy_from_slice(events);
        self.end = events.len();
        self.frames = frames;
    }

    /// An empty slice means notes may still be held. None means there is no
    /// active input for this sample, including after a routing change.
    pub fn next_frame(&mut self) -> Option<&[NativeInstrumentEvent]> {
        if self.frame == self.frames {
            return None;
        }
        let start = self.next;
        while self.next < self.end && self.events[self.next].frame_offset() == self.frame {
            self.next += 1;
        }
        self.frame += 1;
        Some(&self.events[start..self.next])
    }
}
