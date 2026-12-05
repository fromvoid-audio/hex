//! One known constructor family; declaration is not physical allocator usage.
use std::{alloc::Layout, sync::atomic::AtomicUsize};
/// Sealed constructor declaration for Arc::new(AudioData { retained Vec, None }).
/// The Arc allocation and Vec buffer are independent physical charge locations.
pub(crate) fn current_receipt(len: usize, capacity: usize) -> Option<hex_pcm::AudioReceipt> {
    capture_receipt(len, capacity, native_layout_known())
}

fn capture_receipt(
    len: usize,
    capacity: usize,
    known_family: bool,
) -> Option<hex_pcm::AudioReceipt> {
    if !known_family || len == 0 || capacity < len {
        return None;
    }
    let payload = Layout::new::<crate::AudioData>();
    let requested = Layout::array::<AtomicUsize>(2)
        .ok()?
        .extend(payload)
        .ok()?
        .0
        .pad_to_align();
    let buffer = Layout::array::<crate::Frame>(capacity).ok()?;
    Some(hex_pcm::AudioReceipt {
        len,
        capacity,
        arc_payload_bytes: payload.size(),
        arc_overhead_bytes: requested.size().checked_sub(payload.size())?,
        buffer_bytes: buffer.size(),
    })
}

pub(crate) fn declared_bytes(receipt: hex_pcm::AudioReceipt) -> Option<usize> {
    receipt
        .arc_payload_bytes
        .checked_add(receipt.arc_overhead_bytes)?
        .checked_add(receipt.buffer_bytes)
}

pub(crate) fn checked_allocations(
    receipt: hex_pcm::AudioReceipt,
    audio: &crate::Audio,
) -> Option<[(usize, usize); 2]> {
    (receipt.len == audio.frames().len()
        && receipt.capacity == audio.pcm_capacity_frames()
        && !audio.has_custody())
    .then_some([
        (receipt.arc_payload_bytes, receipt.arc_overhead_bytes),
        (receipt.buffer_bytes, 0),
    ])
}
pub(crate) fn native_layout_known() -> bool {
    let native = match option_env!("HEX_PCM_ARC_LAYOUT_TARGET") {
        Some("x86_64-unknown-linux-gnu") => cfg!(all(
            target_arch = "x86_64",
            target_os = "linux",
            target_env = "gnu"
        )),
        Some("aarch64-apple-darwin") => cfg!(all(target_arch = "aarch64", target_os = "macos")),
        Some("x86_64-pc-windows-msvc") => cfg!(all(
            target_arch = "x86_64",
            target_os = "windows",
            target_env = "msvc"
        )),
        _ => false,
    };
    native
        && option_env!("HEX_PCM_ARC_LAYOUT_KNOWN") == Some("1")
        && option_env!("HEX_PCM_ARC_CONSTRUCTOR_FAMILY") == Some("arc-audiodata-retained-vec-v1")
}

#[cfg(test)]
#[path = "../build_support/pcm_clippy.rs"]
mod build_clippy_tests;
#[cfg(test)]
#[path = "../build_support/pcm_gate.rs"]
mod build_gate_tests;
#[cfg(test)]
#[path = "../build_support/pcm_sccache.rs"]
mod build_sccache_tests;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unverified_family_empty_capacity_and_overflow_stay_unknown() {
        assert!(capture_receipt(1, 1, false).is_none());
        assert!(capture_receipt(0, 1, true).is_none());
        assert!(capture_receipt(5, 4, true).is_none());
        assert!(capture_receipt(1, usize::MAX, true).is_none());
        let receipt = capture_receipt(5, 17, true).unwrap();
        assert_eq!(
            receipt.arc_payload_bytes,
            std::mem::size_of::<crate::AudioData>()
        );
        assert_eq!(
            receipt.buffer_bytes,
            17 * std::mem::size_of::<crate::Frame>()
        );
    }
}
