//! Control-worker seekable audio windows for incremental browser audition.
//!
//! Supports seekable fixed-frame WAV, RF64/BW64, AIFF/AIFC, and FLAC sources
//! via [`WavFrameReader`]; non-seekable encodings such as ADPCM fail `open` so
//! the caller selects the existing resident fallback.
//!
//! The reader pins one descriptor and retains the resampler's global phase. Each
//! call reads at most one bounded output window and its bounded source halo;
//! cancellation is checked between decoder blocks and around conversion. No PCM
//! is published to the callback here. Unix also compares the path's device and
//! inode with the open file; metadata checks are not a fingerprint or atomic snapshot.
use super::{BROWSER_PREVIEW_FILE_LIMIT, PreviewFailure};
use hex_engine::Frame;
use hex_media::{ImportError, ResamplePlan, WavFrameReader, WavReaderLimits};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

/// Maximum output frames returned in a single window.
pub const BROWSER_PREVIEW_WINDOW_FRAMES: usize = 4_096;
// Keep a finite timeline (about 46 minutes at 48 kHz) even for compressed
// or highly upsampled sources. Only the windows below are resident.
const MAX_WINDOWED_FRAMES: u64 = 128 * 1024 * 1024;
// Bound both retained scratch and the amount of uncancellable work per call.
const MAX_SOURCE_WINDOW_FRAMES: usize = 1_048_576;

/// A single open fixed-frame WAV and its output-rate conversion plan.
///
/// This is a worker-side source, not a playback lease. The caller owns request
/// generation and must discard windows when its request is superseded. `open`
/// returns an error for unsupported files so the existing resident fallback can
/// be selected by the caller. The source must not be used on an audio callback.
pub struct PreviewWindowSource {
    reader: WavFrameReader,
    plan: ResamplePlan,
    scratch: Vec<Frame>,
}

impl PreviewWindowSource {
    /// Open a seekable source up to 512 MiB and 134,217,728 frames before
    /// and after conversion. The shorter resident preview limit still applies
    /// to waveform generation and non-windowed playback.
    pub fn open(
        path: impl AsRef<Path>,
        output_rate: u32,
        cancel: &AtomicBool,
    ) -> Result<Self, PreviewFailure> {
        check_cancel(cancel)?;
        let reader = WavFrameReader::open(
            path,
            WavReaderLimits::new(
                BROWSER_PREVIEW_FILE_LIMIT as u64,
                MAX_WINDOWED_FRAMES,
                32,
                MAX_SOURCE_WINDOW_FRAMES,
            ),
        )
        .map_err(PreviewFailure::from_import)?;
        let plan = ResamplePlan::new(
            reader.sample_rate(),
            output_rate,
            reader.source_frames(),
            MAX_WINDOWED_FRAMES,
            MAX_WINDOWED_FRAMES,
            BROWSER_PREVIEW_WINDOW_FRAMES,
        )
        .map_err(PreviewFailure::from_import)?;
        check_cancel(cancel)?;
        let source = Self {
            reader,
            plan,
            scratch: Vec::new(),
        };
        source.check_path()?;
        Ok(source)
    }

    /// Total output-rate frames, including a potentially short final window.
    pub fn output_frames(&self) -> u64 {
        self.plan.output_frames()
    }

    /// Source sample rate read from the opened container header.
    pub fn source_rate(&self) -> u32 {
        self.reader.sample_rate()
    }

    /// Output sample rate used by every returned window.
    pub fn output_rate(&self) -> u32 {
        self.plan.target_rate()
    }

    /// Read exactly `count` output frames at a global output-frame offset.
    ///
    /// `count` must be nonzero and at most [`BROWSER_PREVIEW_WINDOW_FRAMES`];
    /// a range beyond the output or a halo over the source bound is refused.
    /// Errors and cancellation return no partial PCM.
    pub fn read_window(
        &mut self,
        start: u64,
        count: usize,
        cancel: &AtomicBool,
    ) -> Result<Vec<Frame>, PreviewFailure> {
        check_cancel(cancel)?;
        self.check_path()?;
        if count == 0 || count > BROWSER_PREVIEW_WINDOW_FRAMES {
            return Err(PreviewFailure::from_import(ImportError::LimitExceeded(
                "output window frames",
            )));
        }
        let (first, end) = self
            .plan
            .required_source_range(start, count)
            .map_err(PreviewFailure::from_import)?;
        let span = end.checked_sub(first).ok_or_else(|| {
            PreviewFailure::from_import(ImportError::Invalid("source window range"))
        })?;
        let required = usize::try_from(span).map_err(|_| {
            PreviewFailure::from_import(ImportError::LimitExceeded("source window frames"))
        })?;
        if required > MAX_SOURCE_WINDOW_FRAMES {
            return Err(PreviewFailure::from_import(ImportError::LimitExceeded(
                "source window frames",
            )));
        }
        if required > self.scratch.len() {
            self.scratch
                .try_reserve_exact(required - self.scratch.len())
                .map_err(|_| PreviewFailure::from_import(ImportError::AllocationFailed))?;
            self.scratch.resize(required, [0.0; 2]);
        }
        let scratch = &mut self.scratch[..required];
        self.reader
            .read_frames_into_with_cancel(first, scratch, || cancel.load(Ordering::Relaxed))
            .map_err(PreviewFailure::from_import)?;
        check_cancel(cancel)?;
        let mut output = Vec::new();
        output
            .try_reserve_exact(count)
            .map_err(|_| PreviewFailure::from_import(ImportError::AllocationFailed))?;
        output.resize(count, [0.0; 2]);
        self.plan
            .render_window(first, scratch, start, &mut output)
            .map_err(PreviewFailure::from_import)?;
        check_cancel(cancel)?;
        self.check_path()?;
        Ok(output)
    }

    fn check_path(&self) -> Result<(), PreviewFailure> {
        if !self
            .reader
            .path_matches_open_file()
            .map_err(PreviewFailure::from_import)?
        {
            return Err(PreviewFailure::SourceChanged);
        }
        Ok(())
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), PreviewFailure> {
    if cancel.load(Ordering::Relaxed) {
        Err(PreviewFailure::Cancelled)
    } else {
        Ok(())
    }
}
