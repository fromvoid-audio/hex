//! External hardware audio/MIDI device I/O half of the loopback router.

use super::callback::RetiredLoopbackDeviceIo;
use super::pool::{HardwareAudioBlock, HardwareLoopbackShared};
use super::types::HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES;
use rtrb::{Consumer, Producer, PushError};
use std::sync::{Arc, atomic::Ordering};

/// Hardware I/O half of the bounded loopback bridge.
///
/// Consumes send blocks from `to_hardware`, returns them to `free_send`, pops free return
/// blocks from `free_return`, and publishes hardware ADC captures into `from_hardware`
/// without allocating or dropping blocks.
pub struct HardwareLoopbackDeviceIo {
    pub(super) free_send: Producer<Box<HardwareAudioBlock>>,
    pub(super) to_hardware: Consumer<Box<HardwareAudioBlock>>,
    pub(super) from_hardware: Producer<Box<HardwareAudioBlock>>,
    pub(super) free_return: Consumer<Box<HardwareAudioBlock>>,
    pub(super) shared: Arc<HardwareLoopbackShared>,
}

impl HardwareLoopbackDeviceIo {
    /// Current active callback generation visible to hardware I/O.
    pub fn active_generation(&self) -> u64 {
        self.shared.active_generation.load(Ordering::Acquire)
    }

    /// Pop the next queued send block from `to_hardware`.
    pub fn try_recv_send_block(&mut self) -> Option<Box<HardwareAudioBlock>> {
        self.to_hardware.pop().ok()
    }

    /// Recycle a consumed send block back into `free_send`.
    pub fn recycle_send_block(&mut self, block: Box<HardwareAudioBlock>) {
        let _ = self.free_send.push(block);
    }

    /// Pop a preallocated free return block from `free_return`.
    pub fn try_pop_free_return_block(&mut self) -> Option<Box<HardwareAudioBlock>> {
        self.free_return.pop().ok()
    }

    /// Push a populated return block into `from_hardware`.
    pub fn try_push_return_block(
        &mut self,
        block: Box<HardwareAudioBlock>,
    ) -> Result<(), Box<HardwareAudioBlock>> {
        self.from_hardware
            .push(block)
            .map_err(|PushError::Full(b)| b)
    }

    /// Process one queued send block into one return block via `process` with zero heap
    /// allocations and zero drops. Stamps the return block with the send block's exact
    /// generation and sequence so stale generations are deterministically fenced.
    pub fn process_synthetic_loopback(
        &mut self,
        mut process: impl FnMut(&HardwareAudioBlock, &mut HardwareAudioBlock),
    ) -> bool {
        let Ok(send_block) = self.to_hardware.pop() else {
            return false;
        };
        let Ok(mut return_block) = self.free_return.pop() else {
            let _ = self.free_send.push(send_block);
            return false;
        };
        let frames = send_block
            .frame_count
            .min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES);
        return_block.generation = send_block.generation;
        return_block.sequence = send_block.sequence;
        return_block.sample_rate = send_block.sample_rate;
        return_block.frame_count = frames;
        return_block.midi.clear();
        return_block.left[..frames].fill(0.0);
        return_block.right[..frames].fill(0.0);

        process(&send_block, &mut return_block);

        let _ = self.free_send.push(send_block);
        let _ = self.from_hardware.push(return_block);
        true
    }

    /// Push one hardware ADC return block stamped with `generation` (useful for
    /// External Instrument audio-only return or stale-generation fencing tests).
    pub fn push_synthetic_return(
        &mut self,
        generation: u64,
        sequence: u64,
        sample_rate: u32,
        left: &[f32],
        right: &[f32],
    ) -> bool {
        let frames = left
            .len()
            .min(right.len())
            .min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES);
        let Ok(mut block) = self.free_return.pop() else {
            return false;
        };
        block.generation = generation;
        block.sequence = sequence;
        block.sample_rate = sample_rate;
        block.frame_count = frames;
        block.midi.clear();
        block.left[..frames].copy_from_slice(&left[..frames]);
        block.right[..frames].copy_from_slice(&right[..frames]);
        self.from_hardware.push(block).is_ok()
    }

    /// Transfer hardware I/O ownership back to control without dropping any blocks.
    pub fn retire_for_control(self) -> RetiredLoopbackDeviceIo {
        RetiredLoopbackDeviceIo { inner: self }
    }
}
