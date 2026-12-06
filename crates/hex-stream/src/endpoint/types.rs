//! Callback page request, payload, buffer, and ring-queue types for [`super::Endpoint`].

use crate::types::{ResourcePageKey, StreamFailure};
use hex_engine::{Frame, STREAM_PAGE_FRAMES, StreamResourceKey};
use rtrb::{Consumer, Producer};

#[derive(Clone, Copy, Debug)]
pub(crate) struct PageRequest(pub(crate) ResourcePageKey);

/// Decoupled scalar automation page storage. Allocated in a small bounded
/// pool only when scalar sources exist, so 1,024 PCM `PageBuffer`s never carry
/// 16.5 MiB of unused scalar arrays.
pub(crate) struct ScalarPayload {
    pub(crate) values: Box<[f32]>,
    pub(crate) coverage: Box<[u64]>,
}

impl ScalarPayload {
    pub(crate) fn new_with_capacity() -> Result<(Box<Self>, usize), ()> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(STREAM_PAGE_FRAMES)
            .map_err(|_| ())?;
        values.resize(STREAM_PAGE_FRAMES, 0.0);
        let mut coverage = Vec::new();
        coverage
            .try_reserve_exact(STREAM_PAGE_FRAMES.div_ceil(64))
            .map_err(|_| ())?;
        coverage.resize(STREAM_PAGE_FRAMES.div_ceil(64), 0);
        let old_capacity = values
            .capacity()
            .checked_mul(std::mem::size_of::<f32>())
            .and_then(|bytes| {
                bytes.checked_add(
                    coverage
                        .capacity()
                        .checked_mul(std::mem::size_of::<u64>())?,
                )
            })
            .ok_or(())?;
        Ok((
            Box::new(Self {
                values: values.into_boxed_slice(),
                coverage: coverage.into_boxed_slice(),
            }),
            old_capacity,
        ))
    }
}

pub(crate) struct PageBuffer {
    pub(crate) key: Option<ResourcePageKey>,
    pub(crate) frames: Box<[Frame]>,
    pub(crate) scalar: Option<Box<ScalarPayload>>,
    pub(crate) valid_frames: usize,
}

impl PageBuffer {
    #[cfg(test)]
    pub(crate) fn new() -> Result<Box<Self>, ()> {
        Self::new_with_capacity(false).map(|(page, _)| page)
    }
    pub(crate) fn new_with_capacity(scalar: bool) -> Result<(Box<Self>, usize), ()> {
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(STREAM_PAGE_FRAMES)
            .map_err(|_| ())?;
        frames.resize(STREAM_PAGE_FRAMES, [0.0; 2]);
        let mut old_capacity = frames.capacity() * std::mem::size_of::<Frame>();
        let scalar_payload = if scalar {
            let (payload, scalar_old) = ScalarPayload::new_with_capacity()?;
            old_capacity = old_capacity.checked_add(scalar_old).ok_or(())?;
            Some(payload)
        } else {
            None
        };
        Ok((
            Box::new(Self {
                key: None,
                frames: frames.into_boxed_slice(),
                scalar: scalar_payload,
                valid_frames: 0,
            }),
            old_capacity,
        ))
    }
    pub(super) fn payload_len(&self) -> usize {
        match self.key.map(|key| key.source) {
            Some(StreamResourceKey::Scalar(_)) => self.scalar.as_deref().map_or(0, |payload| {
                payload
                    .values
                    .len()
                    .min(payload.coverage.len().saturating_mul(64))
            }),
            _ => self.frames.len(),
        }
    }
}

pub(crate) struct EndpointQueues {
    pub(crate) request_tx: Producer<PageRequest>,
    pub(crate) ready_rx: Consumer<Box<PageBuffer>>,
    pub(crate) return_tx: Producer<Box<PageBuffer>>,
    pub(crate) failure_rx: Consumer<StreamFailure>,
}
