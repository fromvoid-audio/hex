//! Immutable stereo PCM frame buffers, finiteness checks, and opaque custody metadata.
use std::{
    any::Any,
    fmt,
    ops::Deref,
    sync::{Arc, Weak},
};

/// Stereo interleaved 32-bit floating-point audio frame (`[left, right]`).
pub type Frame = [f32; 2];

/// Validation error returned when constructing a PCM [`Audio`] buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmError(pub &'static str);

impl fmt::Display for PcmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for PcmError {}

/// Sealed constructor-paired allocation declaration for an immutable [`Audio`]
/// handle whose `Arc<AudioData>` wraps a retained `Vec<Frame>` with no derived
/// custody token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioReceipt {
    pub len: usize,
    pub capacity: usize,
    pub arc_payload_bytes: usize,
    pub arc_overhead_bytes: usize,
    pub buffer_bytes: usize,
}

/// Shared inner payload of [`Audio`], retaining immutable stereo PCM frames
/// alongside an optional type-erased custody guard (such as a derived-transform
/// memory reservation owned by `hex-engine`).
#[derive(Debug)]
pub struct AudioData {
    values: Vec<Frame>,
    custody: Option<Box<dyn Any + Send + Sync>>,
}

impl AudioData {
    /// Wrap a validated `Vec<Frame>` with no external custody token.
    pub fn from_retained_vec(values: Vec<Frame>) -> Self {
        Self {
            values,
            custody: None,
        }
    }

    /// Borrow the underlying frame vector.
    pub fn values(&self) -> &[Frame] {
        &self.values
    }

    /// Underlying vector capacity in stereo frames.
    pub fn capacity(&self) -> usize {
        self.values.capacity()
    }

    /// Whether an external custody guard is attached to this buffer.
    pub fn has_custody(&self) -> bool {
        self.custody.is_some()
    }

    /// Consume this unique payload and return its retained `Vec<Frame>`.
    pub fn into_values(self) -> Vec<Frame> {
        self.values
    }
}

impl Deref for AudioData {
    type Target = [Frame];

    fn deref(&self) -> &Self::Target {
        &self.values
    }
}

/// Immutable, reference-counted stereo PCM buffer paired with its sample rate.
#[derive(Debug, Clone)]
pub struct Audio {
    sample_rate: u32,
    frames: Arc<AudioData>,
    receipt: Option<AudioReceipt>,
}

impl Audio {
    /// Validate and wrap non-empty, finite stereo PCM frames at `sample_rate`.
    pub fn new(sample_rate: u32, frames: Vec<Frame>) -> Result<Self, PcmError> {
        if sample_rate == 0 || frames.is_empty() {
            return Err(PcmError("audio needs a sample rate and frames"));
        }
        if !all_finite_frames(&frames) {
            return Err(PcmError("audio must contain finite samples"));
        }
        Ok(Self {
            sample_rate,
            frames: Arc::new(AudioData {
                values: frames,
                custody: None,
            }),
            receipt: None,
        })
    }

    /// Validate and wrap derived stereo PCM frames paired with an opaque custody
    /// token that stays alive until the final `Arc<AudioData>` drops.
    pub fn from_custody(
        sample_rate: u32,
        frames: Vec<Frame>,
        custody: Box<dyn Any + Send + Sync>,
    ) -> Result<Self, PcmError> {
        if sample_rate == 0 || frames.is_empty() || !all_finite_frames(&frames) {
            return Err(PcmError("prepared audio must contain finite samples"));
        }
        Ok(Self {
            sample_rate,
            frames: Arc::new(AudioData {
                values: frames,
                custody: Some(custody),
            }),
            receipt: None,
        })
    }

    /// Construct from pre-validated parts and a constructor-paired receipt.
    pub fn from_arc_with_receipt(
        sample_rate: u32,
        frames: Arc<AudioData>,
        receipt: Option<AudioReceipt>,
    ) -> Self {
        Self {
            sample_rate,
            frames,
            receipt,
        }
    }

    /// Source sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Shared immutable stereo PCM frames.
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    /// Control-side capacity of the retained PCM buffer, in stereo frames.
    pub fn pcm_capacity_frames(&self) -> usize {
        self.frames.values.capacity()
    }

    /// True when two audio handles retain the same immutable PCM allocation.
    pub fn shares_pcm_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.frames, &other.frames)
    }

    /// True when this audio buffer retains an external custody guard.
    pub fn has_custody(&self) -> bool {
        self.frames.has_custody()
    }

    /// Optional constructor-paired allocation receipt.
    pub fn receipt(&self) -> Option<AudioReceipt> {
        self.receipt
    }

    /// Attach or clear the constructor-paired allocation receipt.
    pub fn set_receipt(&mut self, receipt: Option<AudioReceipt>) {
        self.receipt = receipt;
    }

    /// Borrow the underlying shared payload `Arc` for storage accounting.
    pub fn shared_data(&self) -> &Arc<AudioData> {
        &self.frames
    }

    /// Downgrade the underlying shared payload for lifecycle observation.
    pub fn downgrade_data(&self) -> Weak<AudioData> {
        Arc::downgrade(&self.frames)
    }

    /// Unwrap the unique retained `Vec<Frame>` without copying; returns `Err(self)`
    /// unchanged if another `Arc` handle still shares the allocation.
    pub fn try_unwrap_frames(self) -> Result<(u32, Vec<Frame>), Self> {
        let Self {
            sample_rate,
            frames,
            receipt,
        } = self;
        match Arc::try_unwrap(frames) {
            Ok(data) => Ok((sample_rate, data.values)),
            Err(frames) => Err(Self {
                sample_rate,
                frames,
                receipt,
            }),
        }
    }
}

/// Exact branchless finiteness check across stereo `f32` frames.
///
/// For any IEEE-754 `f32`, `(bits & 0x7f80_0000).wrapping_add(0x0080_0000)` sets
/// bit 31 if and only if the biased exponent is `0xff` (`+/-inf` or any `NaN`),
/// independent of FTZ/DAZ state.
#[inline]
pub fn all_finite_frames(frames: &[Frame]) -> bool {
    const EXP_MASK: u32 = 0x7f80_0000;
    const EXP_STEP: u32 = 0x0080_0000;
    const SIGN_BIT: u32 = 0x8000_0000;

    let samples = frames.as_flattened();
    let chunks = samples.chunks_exact(16);
    let remainder = chunks.remainder();
    let mut acc = [0_u32; 16];
    for chunk in chunks {
        for i in 0..16 {
            acc[i] |= (chunk[i].to_bits() & EXP_MASK).wrapping_add(EXP_STEP);
        }
    }
    let mut non_finite = 0_u32;
    for lane in acc {
        non_finite |= lane;
    }
    for &s in remainder {
        non_finite |= (s.to_bits() & EXP_MASK).wrapping_add(EXP_STEP);
    }
    (non_finite & SIGN_BIT) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_rejects_empty_zero_rate_and_non_finite_frames() {
        assert!(Audio::new(0, vec![[0.0; 2]]).is_err());
        assert!(Audio::new(48_000, vec![]).is_err());
        assert!(Audio::new(48_000, vec![[f32::NAN, 0.0]]).is_err());
        assert!(Audio::new(48_000, vec![[0.0, f32::INFINITY]]).is_err());
        assert!(Audio::new(48_000, vec![[f32::NEG_INFINITY, 0.0]]).is_err());

        let audio = Audio::new(48_000, vec![[0.25, -0.5]; 17]).unwrap();
        let alias = audio.clone();
        assert!(audio.shares_pcm_with(&alias));
        let ptr = audio.frames().as_ptr();
        let audio = audio.try_unwrap_frames().unwrap_err();
        drop(alias);
        let (rate, vec) = audio.try_unwrap_frames().unwrap();
        assert_eq!(rate, 48_000);
        assert_eq!(vec.as_ptr(), ptr);
    }

    #[test]
    fn all_finite_frames_detects_non_finite_in_bulk_and_tail() {
        let mut frames = vec![[0.5, -0.5]; 20];
        assert!(all_finite_frames(&frames));
        frames[3][1] = f32::NAN;
        assert!(!all_finite_frames(&frames));
        frames[3][1] = 0.0;
        frames[19][0] = f32::INFINITY;
        assert!(!all_finite_frames(&frames));
    }
}
