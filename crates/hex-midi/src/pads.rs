//! Pads that trigger actions instead of playing the instrument.
//!
//! The editor writes a fixed table of pads. Every port callback compares its
//! messages with that table, wait-free, and keeps mapped ones from the
//! instrument. Presses are counted per pad, so a full queue cannot lose one.
use crate::framing::Decoder;
use std::sync::atomic::{AtomicU64, Ordering};

/// Most pads that can be mapped at once.
pub const MAX_PADS: usize = 64;

/// What a pad sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadControl {
    Note(u8),
    Controller(u8),
}

/// One pad of one connected port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pad {
    pub port: u32,
    /// Zero-based channel.
    pub channel: u8,
    pub control: PadControl,
}

const USED: u64 = 1 << 63;

impl Pad {
    fn pack(self) -> u64 {
        let (kind, number) = match self.control {
            PadControl::Note(number) => (0, number),
            PadControl::Controller(number) => (1, number),
        };
        USED | (u64::from(self.port) << 16)
            | (kind << 12)
            | (u64::from(self.channel & 15) << 8)
            | u64::from(number & 127)
    }

    fn unpack(word: u64) -> Option<Self> {
        let number = (word & 127) as u8;
        (word & USED != 0).then_some(Self {
            port: (word >> 16) as u32,
            channel: (word >> 8) as u8 & 15,
            control: if word & (1 << 12) == 0 {
                PadControl::Note(number)
            } else {
                PadControl::Controller(number)
            },
        })
    }
}

/// `learned` while the next pressed pad is awaited.
const ARMED: u64 = 1;

pub(crate) struct Pads {
    slots: [AtomicU64; MAX_PADS],
    /// Order of the latest press of each slot.
    pressed: [AtomicU64; MAX_PADS],
    order: AtomicU64,
    learned: AtomicU64,
}

impl Default for Pads {
    fn default() -> Self {
        Self {
            slots: [const { AtomicU64::new(0) }; MAX_PADS],
            pressed: [const { AtomicU64::new(0) }; MAX_PADS],
            order: AtomicU64::new(0),
            learned: AtomicU64::new(0),
        }
    }
}

impl Pads {
    /// Replace the table. Presses of the previous one are forgotten.
    pub fn configure(&self, pads: &[Pad]) {
        for slot in &self.slots {
            slot.store(0, Ordering::Release);
        }
        for pressed in &self.pressed {
            pressed.store(0, Ordering::Release);
        }
        for (slot, pad) in self.slots.iter().zip(pads) {
            slot.store(pad.pack(), Ordering::Release);
        }
    }

    /// Wait for the next pressed pad, or stop waiting.
    pub fn learn(&self, on: bool) {
        let word = if on { ARMED } else { 0 };
        self.learned.store(word, Ordering::Release);
    }

    pub fn take_learned(&self) -> Option<Pad> {
        let pad = Pad::unpack(self.learned.load(Ordering::Acquire))?;
        self.learned.store(0, Ordering::Release);
        Some(pad)
    }

    /// Pads pressed since the last call, in the order of their latest press.
    pub fn take_pressed(&self) -> Vec<Pad> {
        let mut pressed: Vec<_> = self
            .pressed
            .iter()
            .zip(&self.slots)
            .filter_map(|(pressed, slot)| {
                if pressed.load(Ordering::Relaxed) == 0 {
                    return None;
                }
                let order = pressed.swap(0, Ordering::AcqRel);
                Some((order, Pad::unpack(slot.load(Ordering::Acquire))?))
            })
            .collect();
        pressed.sort_unstable_by_key(|(order, _)| *order);
        pressed.into_iter().map(|(_, pad)| pad).collect()
    }

    #[cfg(any(test, target_os = "macos"))]
    fn slot(&self, word: u64) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.load(Ordering::Acquire) == word)
    }

    #[cfg(any(test, target_os = "macos"))]
    fn press(&self, slot: usize) {
        let order = self.order.fetch_add(1, Ordering::Relaxed) + 1;
        self.pressed[slot].store(order, Ordering::Release);
    }

    #[cfg(any(test, target_os = "macos"))]
    fn active(&self) -> bool {
        self.learned.load(Ordering::Acquire) == ARMED
            || self
                .slots
                .iter()
                .any(|slot| slot.load(Ordering::Acquire) != 0)
    }
}

/// Bytes handed on at a time. Whole messages only.
#[cfg(any(test, target_os = "macos"))]
const CHUNK: usize = 192;

/// One port's view of the table.
#[cfg(any(test, target_os = "macos"))]
pub(crate) struct Reader {
    port: u32,
    decoder: Decoder,
    /// Notes the instrument heard start, per channel. Their ends are passed on
    /// even when the pad was mapped in between.
    sounding: [u128; 16],
    /// Whether each controller is down, per channel.
    down: [u128; 16],
}

#[cfg(any(test, target_os = "macos"))]
impl Reader {
    pub fn new(port: u32) -> Self {
        Self {
            port,
            decoder: Decoder::default(),
            sounding: [0; 16],
            down: [0; 16],
        }
    }

    /// Count presses and give everything else to `pass`, in whole messages.
    /// Without any pads, `data` is passed as it is.
    pub fn observe(&mut self, pads: &Pads, data: &[u8], mut pass: impl FnMut(&[u8])) {
        let active = pads.active();
        let mut kept = [0; CHUNK];
        let mut used = 0;
        for &byte in data {
            if byte == 0xff && active {
                kept[used] = byte;
                used += 1;
            }
            if let Some((message, len)) = self.decoder.whole_message(byte)
                && !self.consume(pads, message)
                && active
            {
                kept[used..used + len].copy_from_slice(&message[..len]);
                used += len;
            }
            if used + 3 > CHUNK {
                pass(&kept[..used]);
                used = 0;
            }
        }
        if !active {
            pass(data);
        } else if used > 0 {
            pass(&kept[..used]);
        }
    }

    /// Whether the message belongs to a pad and not to the instrument.
    fn consume(&mut self, pads: &Pads, [status, number, value]: [u8; 3]) -> bool {
        let channel = status & 15;
        let row = usize::from(channel);
        let bit = 1_u128 << (number & 127);
        let (control, pressed) = match status & 0xf0 {
            0x90 if value > 0 => (PadControl::Note(number), true),
            0x80 | 0x90 => (PadControl::Note(number), false),
            // Pressure on a mapped pad.
            0xa0 => {
                let control = PadControl::Note(number);
                let port = self.port;
                return pads
                    .slot(
                        Pad {
                            port,
                            channel,
                            control,
                        }
                        .pack(),
                    )
                    .is_some();
            }
            // Bank select, sustain pedals and channel mode are not pads.
            0xb0 if !matches!(number, 0 | 32 | 64..=69 | 96..=101 | 120..=127) => {
                let was_down = self.down[row] & bit != 0;
                if value >= 64 {
                    self.down[row] |= bit;
                } else {
                    self.down[row] &= !bit;
                }
                (PadControl::Controller(number), value >= 64 && !was_down)
            }
            _ => return false,
        };
        let word = Pad {
            port: self.port,
            channel,
            control,
        }
        .pack();
        let note = matches!(control, PadControl::Note(_));
        if pressed
            && pads
                .learned
                .compare_exchange(ARMED, word, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            return true;
        }
        let slot = pads.slot(word);
        if let Some(slot) = slot
            && pressed
        {
            pads.press(slot);
            return true;
        }
        if note && pressed {
            self.sounding[row] |= bit;
        } else if note {
            let sounded = self.sounding[row] & bit != 0;
            self.sounding[row] &= !bit;
            return slot.is_some() && !sounded;
        }
        slot.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(control: PadControl) -> Pad {
        Pad {
            port: 7,
            channel: 1,
            control,
        }
    }

    fn passed(reader: &mut Reader, pads: &Pads, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        reader.observe(pads, data, |bytes| out.extend_from_slice(bytes));
        out
    }

    #[test]
    fn mapped_pads_are_counted_and_kept_from_the_instrument() {
        let pads = Pads::default();
        let mut reader = Reader::new(7);
        // Without pads every byte passes, also running status.
        let raw = [0x91, 36, 100, 38, 100, 0xf8];
        assert_eq!(passed(&mut reader, &pads, &raw), raw);
        let (launch, stop) = (PadControl::Note(36), PadControl::Controller(20));
        pads.configure(&[pad(launch), pad(stop)]);
        // The held note started before its pad was mapped, so it still ends.
        assert_eq!(passed(&mut reader, &pads, &[0x81, 36, 0]), [0x81, 36, 0]);
        let data = [
            0xb1, 20, 127, 20, 0, 0x91, 36, 100, 40, 90, 36, 0, 0x90, 36, 80, 0xe1, 0, 64,
        ];
        assert_eq!(
            passed(&mut reader, &pads, &data),
            [0x91, 40, 90, 0x90, 36, 80, 0xe1, 0, 64]
        );
        assert_eq!(pads.take_pressed(), [pad(stop), pad(launch)]);
        assert!(pads.take_pressed().is_empty());
        // The same pad of another port is another pad.
        let mut other = Reader::new(8);
        assert_eq!(passed(&mut other, &pads, &[0x91, 36, 1]), [0x91, 36, 1]);
        assert!(pads.take_pressed().is_empty());
    }

    #[test]
    fn a_controller_presses_once_until_it_is_released() {
        let pads = Pads::default();
        let mut reader = Reader::new(7);
        let control = PadControl::Controller(20);
        pads.configure(&[pad(control)]);
        for (value, pressed) in [(90, 1), (127, 0), (10, 0), (64, 1)] {
            assert!(passed(&mut reader, &pads, &[0xb1, 20, value]).is_empty());
            assert_eq!(pads.take_pressed().len(), pressed, "{value}");
        }
    }

    #[test]
    fn learning_takes_one_press_and_reconfiguring_forgets_old_presses() {
        let pads = Pads::default();
        let mut reader = Reader::new(7);
        pads.learn(true);
        // Releases, pedals and bend are not presses.
        let ignored = [0x81, 36, 0, 0xb1, 64, 127, 0xe1, 0, 64];
        assert_eq!(passed(&mut reader, &pads, &ignored), ignored);
        assert_eq!(pads.take_learned(), None);
        assert!(passed(&mut reader, &pads, &[0x91, 36, 100]).is_empty());
        assert_eq!(pads.take_learned(), Some(pad(PadControl::Note(36))));
        assert_eq!(pads.take_learned(), None);
        assert_eq!(
            passed(&mut reader, &pads, &[0x91, 36, 100]),
            [0x91, 36, 100]
        );
        pads.configure(&[pad(PadControl::Note(38))]);
        passed(&mut reader, &pads, &[0x91, 38, 100]);
        pads.configure(&[pad(PadControl::Note(38)), pad(PadControl::Note(40))]);
        assert!(pads.take_pressed().is_empty());
    }

    #[test]
    fn long_packets_pass_in_whole_messages() {
        let pads = Pads::default();
        let mut reader = Reader::new(7);
        pads.configure(&[pad(PadControl::Note(1))]);
        let data: Vec<u8> = (0..200).flat_map(|_| [0x90, 60, 100]).collect();
        let mut out = Vec::new();
        reader.observe(&pads, &data, |bytes| {
            assert_eq!(bytes.len() % 3, 0);
            out.extend_from_slice(bytes);
        });
        assert_eq!(out, data);
    }
}
