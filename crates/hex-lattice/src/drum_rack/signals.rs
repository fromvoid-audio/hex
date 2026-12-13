//! One visible pad per rack. Capture before summing, in control-allocated
//! storage sized for the widest insert chain. Never retain a host observer.
use super::*;

#[derive(Clone)]
struct Insert {
    identity: Option<(u8, DeviceTypeId)>,
    input: [StereoFrame; DRUM_RACK_CHUNK_FRAMES],
    output: [StereoFrame; DRUM_RACK_CHUNK_FRAMES],
}

pub struct PadSignals {
    note: Option<u8>,
    frames: usize,
    inserts: Box<[Insert]>,
}

impl PadSignals {
    pub(super) fn bytes(count: usize) -> usize {
        count * size_of::<Insert>()
    }

    pub(super) fn new(count: usize) -> Self {
        Self {
            note: None,
            frames: 0,
            inserts: vec![
                Insert {
                    identity: None,
                    input: [[0.; 2]; DRUM_RACK_CHUNK_FRAMES],
                    output: [[0.; 2]; DRUM_RACK_CHUNK_FRAMES],
                };
                count
            ]
            .into_boxed_slice(),
        }
    }

    pub(super) fn storage(&self) -> usize {
        Self::bytes(self.inserts.len())
    }

    pub fn begin(&mut self, note: Option<u8>) {
        self.note = note;
        self.frames = 0;
        for insert in &mut self.inserts {
            insert.identity = None;
        }
    }

    pub(super) fn process(
        &mut self,
        note: u8,
        effects: &mut [effects::Effect],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
    ) {
        let end = self.frames.saturating_add(frames.len());
        if self.note != Some(note) || end > DRUM_RACK_CHUNK_FRAMES {
            if self.note == Some(note) {
                self.note = None;
            }
            for effect in effects {
                effect.process(frames, clock);
            }
            return;
        }
        let mut taps = self.inserts.iter_mut();
        for effect in effects {
            let (id, kind) = effect.id;
            let tap = if kind.as_str() == Ok("hex.filter") {
                taps.next()
            } else {
                None
            };
            if let Some(tap) = tap {
                tap.identity = Some((id.get(), kind));
                tap.input[self.frames..end].copy_from_slice(frames);
                effect.process(frames, clock);
                tap.output[self.frames..end].copy_from_slice(frames);
            } else {
                effect.process(frames, clock);
            }
        }
        self.frames = end;
    }

    pub fn visit(
        &mut self,
        expected: usize,
        mut send: impl FnMut(u8, u8, DeviceTypeId, &[StereoFrame], &[StereoFrame]),
    ) {
        if let Some(note) = self.note.take()
            && self.frames == expected
        {
            for tap in &self.inserts {
                if let Some((id, kind)) = tap.identity {
                    send(
                        note,
                        id,
                        kind,
                        &tap.input[..expected],
                        &tap.output[..expected],
                    );
                }
            }
        }
    }
}
