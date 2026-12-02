//! Read bounded windows from immutable recorder takes on control workers.
use hex_engine::Audio;
use hex_media::{ResampleLimits, WavFrameReader, WavReaderLimits};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const BINS: u64 = 1024;
const READ_BLOCK: usize = 4096;
const MAX_PREVIEW_FRAMES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct TakeSource<'a> {
    pub path: &'a Path,
    pub frames: u64,
    pub sample_rate: u32,
}

// The general-purpose reader intentionally stays on an open descriptor
// after a rename. A recorder selection is tied to a particular named take.
fn read_block(
    source: &mut WavFrameReader,
    at: u64,
    out: &mut [[f32; 2]],
    end: u64,
) -> Result<(), String> {
    let got = source
        .read_frames_into(at, out)
        .map_err(|error| error.to_string())?;
    #[cfg(test)]
    take_block_hook::run();
    if got != out.len()
        || (at + got as u64 == end
            && !source
                .path_matches_open_file()
                .map_err(|error| error.to_string())?)
    {
        return Err("the retained take changed".into());
    }
    Ok(())
}

fn open(take: TakeSource<'_>, window: usize) -> Result<WavFrameReader, String> {
    let source = WavFrameReader::open(
        take.path,
        WavReaderLimits::new(u64::from(u32::MAX) + 8, take.frames, 32, window),
    )
    .map_err(|error| error.to_string())?;
    if source.source_frames() != take.frames
        || source.sample_rate() != take.sample_rate
        || take.frames == 0
    {
        return Err("the retained take changed".into());
    }
    Ok(source)
}

pub fn peaks(take: TakeSource<'_>, cancel: &AtomicBool) -> Result<Vec<f32>, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("take overview canceled".into());
    }
    let mut source = open(take, READ_BLOCK)?;
    let bins = BINS.min(take.frames);
    let mut peak = vec![0.0_f32; bins as usize];
    let mut buffer = [[0.0; 2]; READ_BLOCK];
    let mut cursor = 0;
    let mut index = 0;
    while cursor < take.frames {
        if cancel.load(Ordering::Relaxed) {
            return Err("take overview canceled".into());
        }
        let count = (take.frames - cursor).min(READ_BLOCK as u64) as usize;
        read_block(&mut source, cursor, &mut buffer[..count], take.frames)?;
        // The scalar overview uses equal horizontal intervals. A single
        // read can span hundreds of bins on a short take.
        let mut samples = &buffer[..count];
        while !samples.is_empty() {
            let end = (index as u64 + 1) * take.frames / bins;
            let n = (end - cursor).min(samples.len() as u64) as usize;
            let (part, rest) = samples.split_at(n);
            peak[index] = part
                .iter()
                .flatten()
                .fold(peak[index], |max, s| max.max(s.abs()));
            cursor += n as u64;
            if cursor == end {
                index += 1;
            }
            samples = rest;
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("take overview canceled".into());
    }
    Ok(peak)
}

pub fn decode(
    take: TakeSource<'_>,
    range: std::ops::Range<u64>,
    output_rate: u32,
) -> Result<Audio, String> {
    decode_cancellable(take, range, output_rate, &AtomicBool::new(false))
}

/// Read and convert one audition, releasing its reservation promptly on Stop.
pub fn decode_cancellable(
    take: TakeSource<'_>,
    range: std::ops::Range<u64>,
    output_rate: u32,
    cancel: &AtomicBool,
) -> Result<Audio, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("take audition canceled".into());
    }
    let count = usize::try_from(range.end.saturating_sub(range.start))
        .ok()
        .filter(|count| (1..=MAX_PREVIEW_FRAMES).contains(count))
        .ok_or("select a shorter range to audition")?;
    if range.end > take.frames {
        return Err("take range is no longer available".into());
    }
    let converted = hex_project::converted_frame_count(count as u64, take.sample_rate, output_rate)
        .map_err(|e| e.to_string())?;
    if converted > MAX_PREVIEW_FRAMES as u64 {
        return Err("select a shorter range to audition".into());
    }
    let mut source = open(take, READ_BLOCK)?;
    let mut pcm = Vec::new();
    pcm.try_reserve_exact(count).map_err(|e| e.to_string())?;
    while pcm.len() < count {
        if cancel.load(Ordering::Relaxed) {
            return Err("take audition canceled".into());
        }
        let start = pcm.len();
        let length = (count - start).min(READ_BLOCK);
        pcm.resize(start + length, [0.; 2]);
        read_block(
            &mut source,
            range.start + start as u64,
            &mut pcm[start..],
            range.end,
        )?;
    }
    let audio = Audio::new(take.sample_rate, pcm).map_err(|error| error.to_string())?;
    hex_media::resample_cancellable(
        &audio,
        output_rate,
        ResampleLimits {
            max_source_frames: MAX_PREVIEW_FRAMES,
            max_output_frames: MAX_PREVIEW_FRAMES,
        },
        hex_media::ResampleVersion::V1,
        cancel,
    )
    .map_err(|error| error.to_string())
}

/// Bounded selected-range preview. Reads the retained take without creating,
/// rewriting or removing a file. The result uses the same extrema and playback
/// geometry as `prepare_excerpt`; cancellation is checked between read blocks.
/// Rate and extent are checked, but the returned summary does not establish
/// source content identity or authorize a later drop.
pub fn preview_excerpt(
    take: TakeSource<'_>,
    range: std::ops::Range<u64>,
    project_rate: u32,
    cancel: &AtomicBool,
) -> Result<super::AudioPreview, String> {
    let mut summary = ExcerptSummary::new(take, &range, project_rate)?;
    let mut source = open(take, READ_BLOCK)?;
    let mut buffer = [[0.0; 2]; READ_BLOCK];
    while summary.processed < summary.frames {
        if cancel.load(Ordering::Relaxed) {
            return Err("take preview canceled".into());
        }
        let count = (summary.frames - summary.processed).min(READ_BLOCK as u64) as usize;
        let at = range
            .start
            .checked_add(summary.processed)
            .ok_or("take range overflows")?;
        read_block(&mut source, at, &mut buffer[..count], range.end)?;
        summary.observe(&buffer[..count]).map_err(str::to_owned)?;
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("take preview canceled".into());
    }
    let playback_frames = summary.playback_frames;
    let waveform = summary.waveform().map_err(|error| error.to_string())?;
    Ok(super::AudioPreview {
        playback_frames,
        sample_rate: project_rate,
        waveform: std::sync::Arc::new(waveform),
    })
}

struct ExcerptSummary {
    frames: u64,
    processed: u64,
    index: usize,
    playback_frames: u64,
    size: usize,
    bins: Vec<[hex_media::waveform::Peak; 2]>,
    identical_channels: bool,
}

impl ExcerptSummary {
    fn new(
        take: TakeSource<'_>,
        range: &std::ops::Range<u64>,
        project_rate: u32,
    ) -> Result<Self, String> {
        use hex_media::waveform::Peak;
        let frames = range.end.saturating_sub(range.start);
        if frames == 0 || range.end > take.frames {
            return Err("select a nonempty range inside the retained take".into());
        }
        let playback_frames =
            hex_project::converted_frame_count(frames, take.sample_rate, project_rate)
                .map_err(|error| error.to_string())?;
        let count = BINS.min(frames).min(playback_frames);
        if count == 0 {
            return Err("the selected range is shorter than one project frame".into());
        }
        let count = usize::try_from(count).map_err(|error| error.to_string())?;
        let size = usize::try_from(playback_frames).map_err(|error| error.to_string())?;
        let mut bins = Vec::new();
        bins.try_reserve_exact(count)
            .map_err(|error| error.to_string())?;
        bins.resize(
            count,
            [Peak {
                min: f32::INFINITY,
                max: f32::NEG_INFINITY,
            }; 2],
        );
        Ok(Self {
            frames,
            processed: 0,
            index: 0,
            playback_frames,
            size,
            bins,
            identical_channels: true,
        })
    }

    fn observe(&mut self, mut samples: &[[f32; 2]]) -> Result<(), &'static str> {
        if samples.len() as u64 > self.frames - self.processed {
            return Err("take preview exceeds selected range");
        }
        let count = self.bins.len() as u64;
        let width = self.frames / count;
        let extra = self.frames % count;
        while !samples.is_empty() {
            // Match the waveform cache's source geometry independent of
            // the render worker's block boundaries.
            let next = self.index as u64 + 1;
            let end = width * next + extra.min(next);
            let take = (end - self.processed).min(samples.len() as u64) as usize;
            let (block, rest) = samples.split_at(take);
            let peaks = &mut self.bins[self.index];
            for frame in block {
                if !frame.iter().all(|sample| sample.is_finite()) {
                    return Err("render produced a non-finite sample");
                }
                self.identical_channels &= frame[0].to_bits() == frame[1].to_bits();
                for (peak, sample) in peaks.iter_mut().zip(frame) {
                    peak.min = peak.min.min(*sample);
                    peak.max = peak.max.max(*sample);
                }
            }
            self.processed += take as u64;
            if self.processed == end {
                self.index += 1;
            }
            samples = rest;
        }
        Ok(())
    }

    fn waveform(self) -> Result<hex_media::waveform::Waveform, hex_media::ImportError> {
        if self.processed != self.frames {
            return Err(hex_media::ImportError::Invalid("incomplete take preview"));
        }
        let original = usize::try_from(self.frames)
            .map_err(|_| hex_media::ImportError::LimitExceeded("take preview frames"))?;
        let waveform =
            hex_media::waveform::Waveform::from_preview_peaks(original, self.size, self.bins)?;
        if self.identical_channels {
            waveform.with_identical_channels()
        } else {
            Ok(waveform)
        }
    }
}

/// An immutable original-rate excerpt and its drop-time geometry at the
/// destination project rate. Its file remains a valid media source after drop.
pub struct PreparedTakeExcerpt {
    pub path: std::path::PathBuf,
    pub preview: super::AudioPreview,
    /// Unremoved staging pathname retained by non-renaming create-new WAV
    /// publication (`fclonefileat` or copy fallback), when applicable.
    pub retained_stage: Option<std::path::PathBuf>,
}

/// Prepare a selected take for dragging. If waveform construction fails after
/// publication, leave the excerpt pathname untouched and report it for inspection;
/// its current entry may no longer be the published file.
pub fn prepare_excerpt(
    take: TakeSource<'_>,
    range: std::ops::Range<u64>,
    project_rate: u32,
    cancel: &AtomicBool,
) -> Result<PreparedTakeExcerpt, String> {
    use hex_export::ExportError;
    use std::{
        sync::{Arc, atomic::AtomicU64},
        time::{SystemTime, UNIX_EPOCH},
    };

    static NEXT: AtomicU64 = AtomicU64::new(0);
    if range.start >= range.end || range.end > take.frames {
        return Err("select a nonempty range inside the retained take".into());
    }
    let mut source = open(take, READ_BLOCK)?;
    let mut summary = ExcerptSummary::new(take, &range, project_rate)?;
    let frames = summary.frames;
    let playback_frames = summary.playback_frames;
    let stem = take
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("take");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = take
        .path
        .with_file_name(format!("{stem}-{stamp}-{serial}.wav"));
    let report =
        hex_export::write_float_wav_new(&path, take.sample_rate, frames, cancel, |output| {
            // Pipelined WAV writes request larger blocks than the bounded
            // recorder reader. Never let the writer set the read window.
            for window in output.chunks_mut(READ_BLOCK) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ExportError::Cancelled);
                }
                let at = range
                    .start
                    .checked_add(summary.processed)
                    .ok_or(ExportError::Invalid("take range overflows"))?;
                read_block(&mut source, at, window, range.end).map_err(ExportError::Media)?;
                summary.observe(window).map_err(ExportError::Invalid)?;
            }
            Ok(())
        })
        .map_err(|error| super::export_error_text(&error))?;
    let retained_stage = report.retained_stage;
    let waveform = summary.waveform();
    #[cfg(test)]
    let waveform = match excerpt_failure_hook::run(&path) {
        Some(error) => Err(error),
        None => waveform,
    };
    let waveform = match waveform {
        Ok(waveform) => waveform,
        Err(error) => {
            // The published pathname may now name another process's file.
            // Keep it untouched and report it without claiming its identity.
            let mut message = format!(
                "{error} · excerpt path {} was not removed · inspect it before removing anything",
                crate::service::text::verbatim(path.display())
            );
            if let Some(stage) = retained_stage {
                message.push_str(&format!(
                    " · staging path {} was not removed · inspect it before removing anything",
                    crate::service::text::verbatim(stage.display())
                ));
            }
            return Err(message);
        }
    };
    Ok(PreparedTakeExcerpt {
        path,
        preview: super::AudioPreview {
            playback_frames,
            sample_rate: project_rate,
            waveform: Arc::new(waveform),
        },
        retained_stage,
    })
}

#[cfg(test)]
mod take_block_hook {
    use std::cell::RefCell;
    type Hook = Box<dyn FnOnce()>;
    thread_local! { static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) }; }
    pub(super) struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            HOOK.with(|hook| drop(hook.borrow_mut().take()));
        }
    }
    pub(super) fn install(hook: impl FnOnce() + 'static) -> Guard {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        Guard
    }
    pub(super) fn run() {
        if let Some(hook) = HOOK.with(|hook| hook.borrow_mut().take()) {
            hook();
        }
    }
}

#[cfg(test)]
mod excerpt_failure_hook {
    use std::{cell::RefCell, path::Path};
    type Hook = Box<dyn FnOnce(&Path) -> hex_media::ImportError>;
    thread_local! { static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) }; }
    pub(super) struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            HOOK.with(|hook| drop(hook.borrow_mut().take()));
        }
    }
    pub(super) fn install(hook: impl FnOnce(&Path) -> hex_media::ImportError + 'static) -> Guard {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        Guard
    }
    pub(super) fn run(path: &Path) -> Option<hex_media::ImportError> {
        HOOK.with(|hook| hook.borrow_mut().take())
            .map(|hook| hook(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::service_tests::{TestDir, wav_mono};

    #[test]
    fn recorder_peaks_follow_source_time_across_chunks_and_rate_changes() {
        let take = TakeSource {
            path: std::path::Path::new("unused"),
            frames: 1536,
            sample_rate: 48_000,
        };
        let mut pcm = vec![[0.0; 2]; 1536];
        pcm[768] = [1.0; 2];
        for rate in [32_000, 48_000, 96_000] {
            let mut summary = super::ExcerptSummary::new(take, &(0..take.frames), rate).unwrap();
            assert!(summary.observe(&[[f32::NAN, 0.0]]).is_err());
            for chunk in pcm.chunks(17) {
                summary.observe(chunk).unwrap();
            }
            assert!(summary.observe(&[[0.; 2]]).is_err());
            let wave = summary.waveform().unwrap();
            let mid = wave.source_frames() / 2;
            assert_eq!(wave.peaks_for_frames(0, mid).unwrap()[0].max, 0.);
            assert_eq!(wave.peaks_for_frames(mid, mid + 1).unwrap()[0].max, 1.);
            assert_eq!(
                wave.peaks_for_frames(mid + 4, wave.source_frames())
                    .unwrap()[0]
                    .max,
                0.
            );
        }
    }

    #[test]
    fn overview_reads_preserve_uniform_bins_across_block_edges() {
        let dir = TestDir::new();
        let path = dir.0.join("overview.wav");
        for n in [7, 8195] {
            let pcm: Vec<_> = (0..n).map(|i| (i * 7919) as i16).collect();
            std::fs::write(&path, wav_mono(&pcm)).unwrap();
            let take = TakeSource {
                path: &path,
                frames: n as u64,
                sample_rate: 48_000,
            };
            assert!(super::peaks(take, &AtomicBool::new(true)).is_err());
            let peaks = super::peaks(take, &AtomicBool::new(false)).unwrap();
            let bins = n.min(1024);
            assert_eq!(peaks.len(), bins);
            for (i, &actual) in peaks.iter().enumerate() {
                let expected = pcm[i * n / bins..(i + 1) * n / bins]
                    .iter()
                    .map(|v| f32::from(*v).abs() / 32768.0)
                    .fold(0.0_f32, f32::max);
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn audition_checks_cancellation_and_output_budget_before_opening_and_keeps_block_edges() {
        let dir = TestDir::new();
        let path = dir.0.join("audition.wav");
        let take = TakeSource {
            path: &path,
            sample_rate: 48_000,
            frames: super::MAX_PREVIEW_FRAMES as u64,
        };
        assert!(
            super::decode_cancellable(take, 0..1, 48_000, &AtomicBool::new(true))
                .unwrap_err()
                .contains("canceled")
        );
        assert!(
            decode(take, 0..take.frames, 96_000)
                .unwrap_err()
                .contains("shorter")
        );
        let pcm: Vec<i16> = (0..8200).collect();
        std::fs::write(&path, wav_mono(&pcm)).unwrap();
        let actual = decode(
            TakeSource {
                frames: 8200,
                ..take
            },
            3..8199,
            48_000,
        )
        .unwrap();
        for (i, frame) in actual.frames().iter().enumerate() {
            assert_eq!(*frame, [f32::from(pcm[3 + i]) / 32768.0; 2]);
        }
        assert_eq!(actual.frames().len(), 8196);
    }

    #[test]
    fn long_excerpts_publish_exact_pcm_across_wav_pipeline_blocks() {
        let dir = TestDir::new();
        let path = dir.0.join("long.wav");
        let pcm: Vec<i16> = (0..33_000).map(|i| (i * 11) as i16).collect();
        std::fs::write(&path, wav_mono(&pcm)).unwrap();
        let take = TakeSource {
            path: &path,
            frames: 33_000,
            sample_rate: 48_000,
        };
        for length in [8191, 8192, 32769] {
            let range = 17..17 + length;
            let cancel = AtomicBool::new(false);
            let preview = preview_excerpt(take, range.clone(), 48_000, &cancel).unwrap();
            let published = prepare_excerpt(take, range, 48_000, &cancel).unwrap();
            assert_eq!(published.preview.waveform.bins(), preview.waveform.bins());
            let wav = hex_media::decode_wav_file(
                &published.path,
                hex_media::Limits::new(1 << 20, 33_000),
            )
            .unwrap();
            assert_eq!(wav.frames(), length as usize);
            for (i, frame) in wav.audio().frames().iter().enumerate() {
                assert_eq!(*frame, [f32::from(pcm[17 + i]) / 32768.; 2]);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_take_during_preparation_never_publishes_stale_audio() {
        for operation in 0..4 {
            let dir = TestDir::new();
            let path = dir.0.join("take.wav");
            std::fs::write(&path, wav_mono(&[0; 8195])).unwrap();
            let take = TakeSource {
                path: &path,
                frames: 8195,
                sample_rate: 48_000,
            };
            let original = path.clone();
            let _guard = super::take_block_hook::install(move || {
                let modified = std::fs::metadata(&original).unwrap().modified().unwrap();
                std::fs::rename(&original, original.with_extension("old")).unwrap();
                std::fs::write(&original, wav_mono(&[1; 8195])).unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(&original)
                    .unwrap()
                    .set_modified(modified)
                    .unwrap();
            });
            let running = AtomicBool::new(false);
            let result = match operation {
                0 => super::peaks(take, &running).map(|_| ()),
                1 => decode(take, 0..8195, 48_000).map(|_| ()),
                2 => preview_excerpt(take, 0..8195, 48_000, &running).map(|_| ()),
                _ => prepare_excerpt(take, 0..8195, 48_000, &running).map(|_| ()),
            };
            let reason = result.unwrap_err();
            assert!(
                reason.contains("changed"),
                "operation {operation}: {reason}"
            );
            assert_eq!(
                std::fs::read_dir(&dir.0)
                    .unwrap()
                    .filter(|p| p
                        .as_ref()
                        .unwrap()
                        .path()
                        .extension()
                        .is_some_and(|ext| ext == "wav"))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn excerpt_waveform_failure_preserves_and_reports_the_path() {
        for substituted in [false, true] {
            let dir = TestDir::new();
            let mixed = dir.0.join("MixedCase");
            std::fs::create_dir(&mixed).unwrap();
            let path = mixed.join("Take.wav");
            let moved = mixed.join("OriginalExcerpt.wav");
            std::fs::write(&path, wav_mono(&[0, 8192, -16384, 4096, 0])).unwrap();
            let source = TakeSource {
                path: &path,
                frames: 5,
                sample_rate: 48_000,
            };
            let recorded = std::rc::Rc::new(std::cell::RefCell::new(None));
            let result_path = recorded.clone();
            let moved_for_hook = moved.clone();
            let _hook = excerpt_failure_hook::install(move |excerpt| {
                *result_path.borrow_mut() = Some(excerpt.to_path_buf());
                if substituted {
                    std::fs::rename(excerpt, &moved_for_hook).unwrap();
                    std::fs::write(excerpt, b"unrelated user data").unwrap();
                }
                hex_media::ImportError::AllocationFailed
            });
            let error = match prepare_excerpt(source, 1..4, 48_000, &AtomicBool::new(false)) {
                Ok(_) => panic!("injected failure must be returned"),
                Err(error) => error,
            };
            let excerpt = recorded.borrow().clone().unwrap();
            if substituted {
                assert_eq!(std::fs::read(&excerpt).unwrap(), b"unrelated user data");
                assert_eq!(&std::fs::read(&moved).unwrap()[..4], b"RIFF");
            } else {
                assert_eq!(&std::fs::read(&excerpt).unwrap()[..4], b"RIFF");
            }
            let visible = crate::service::text::plain(
                &crate::service::text::lowercase_outside_verbatim(&error),
            );
            assert!(
                visible.contains("could not allocate media buffer"),
                "{visible}"
            );
            assert!(
                visible.contains(&excerpt.display().to_string()),
                "{visible}"
            );
            assert!(
                visible.contains("inspect it before removing anything"),
                "{visible}"
            );
        }
    }

    fn stereo_wav(frames: &[[i16; 2]]) -> Vec<u8> {
        let size = u32::try_from(frames.len() * 4).unwrap();
        let mut wav = Vec::with_capacity(size as usize + 44);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + size).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&48_000_u32.to_le_bytes());
        wav.extend_from_slice(&192_000_u32.to_le_bytes());
        wav.extend_from_slice(&4_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&size.to_le_bytes());
        for frame in frames {
            for sample in frame {
                wav.extend_from_slice(&sample.to_le_bytes());
            }
        }
        wav
    }

    #[test]
    fn range_preview_is_read_only_and_matches_published_excerpt() {
        let dir = TestDir::new();
        let frames: Vec<i16> = (0..8_199).map(|i| (i % 16_384) as i16 - 8_192).collect();
        let stereo: Vec<_> = frames.iter().map(|&v| [v, -v]).collect();
        for (name, bytes, identical) in [
            ("mono.wav", wav_mono(&frames), true),
            ("stereo.wav", stereo_wav(&stereo), false),
        ] {
            let path = dir.0.join(name);
            std::fs::write(&path, &bytes).unwrap();
            let take = TakeSource {
                path: &path,
                frames: frames.len() as u64,
                sample_rate: 48_000,
            };
            for (range, rate) in [(3..6, 48_000), (31..4_131, 24_000), (4_000..8_190, 96_000)] {
                let entries = || {
                    let mut paths: Vec<_> = std::fs::read_dir(&dir.0)
                        .unwrap()
                        .map(|entry| entry.unwrap().path())
                        .collect();
                    paths.sort();
                    paths
                };
                let before = entries();
                let preview =
                    preview_excerpt(take, range.clone(), rate, &AtomicBool::new(false)).unwrap();
                assert_eq!(entries(), before, "preview must not create a file");
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
                let excerpt =
                    prepare_excerpt(take, range.clone(), rate, &AtomicBool::new(false)).unwrap();
                assert_eq!(preview.playback_frames, excerpt.preview.playback_frames);
                assert_eq!(preview.sample_rate, rate);
                assert_eq!(
                    preview.waveform.source_frames(),
                    excerpt.preview.waveform.source_frames()
                );
                assert_eq!(preview.waveform.bins(), excerpt.preview.waveform.bins());
                assert_eq!(preview.waveform.has_identical_channels(), identical);
                assert_eq!(
                    preview.waveform.has_identical_channels(),
                    excerpt.preview.waveform.has_identical_channels()
                );
                // Derive each interval from the wider leading bins and
                // narrower trailing bins of the source waveform grid.
                let bins = preview.waveform.bins();
                let length = (range.end - range.start) as usize;
                let boundary = |i: usize| {
                    let front = i * length.div_ceil(bins.len());
                    let back = length - (bins.len() - i) * (length / bins.len());
                    range.start as usize + front.min(back)
                };
                for (index, pair) in bins.iter().enumerate() {
                    let start = boundary(index);
                    let end = boundary(index + 1);
                    let selected = &frames[start..end];
                    for (channel, peak) in pair.iter().enumerate() {
                        let mut values = selected.iter().map(|&v| {
                            let sample = if channel == 1 && !identical { -v } else { v };
                            f32::from(sample) / 32768.0
                        });
                        let first = values.next().unwrap();
                        let (min, max) = values.fold((first, first), |(min, max), value| {
                            (min.min(value), max.max(value))
                        });
                        assert_eq!((peak.min, peak.max), (min, max));
                    }
                }
            }
        }
    }

    #[test]
    fn range_preview_rejects_invalid_or_cancelled_work_without_writing() {
        let dir = TestDir::new();
        let path = dir.0.join("take.wav");
        let bytes = wav_mono(&[0, 8192, -16384, 4096, 0]);
        std::fs::write(&path, &bytes).unwrap();
        let take = TakeSource {
            path: &path,
            frames: 5,
            sample_rate: 48_000,
        };
        let cancel = AtomicBool::new(false);
        assert!(preview_excerpt(take, 3..3, 48_000, &cancel).is_err());
        assert!(
            preview_excerpt(take, std::ops::Range { start: 4, end: 2 }, 48_000, &cancel).is_err()
        );
        assert!(preview_excerpt(take, 0..6, 48_000, &cancel).is_err());
        assert!(preview_excerpt(take, 0..5, 0, &cancel).is_err());
        let mismatched = TakeSource {
            sample_rate: 44_100,
            ..take
        };
        assert!(
            preview_excerpt(mismatched, 0..5, 48_000, &cancel)
                .unwrap_err()
                .contains("changed")
        );
        cancel.store(true, Ordering::Relaxed);
        assert!(
            preview_excerpt(take, 0..5, 48_000, &cancel)
                .unwrap_err()
                .contains("canceled")
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);

        let float_path = dir.0.join("nonfinite.wav");
        let mut float_wav = stereo_wav(&[[0, 0], [0, 0]]);
        float_wav[20..22].copy_from_slice(&3_u16.to_le_bytes());
        float_wav[28..32].copy_from_slice(&384_000_u32.to_le_bytes());
        float_wav[32..34].copy_from_slice(&8_u16.to_le_bytes());
        float_wav[34..36].copy_from_slice(&32_u16.to_le_bytes());
        float_wav[44..48].copy_from_slice(&f32::NAN.to_le_bytes());
        float_wav[48..52].copy_from_slice(&0.0_f32.to_le_bytes());
        std::fs::write(&float_path, &float_wav).unwrap();
        let nonfinite = TakeSource {
            path: &float_path,
            frames: 1,
            sample_rate: 48_000,
        };
        assert!(preview_excerpt(nonfinite, 0..1, 48_000, &AtomicBool::new(false)).is_err());
        assert_eq!(std::fs::read(float_path).unwrap(), float_wav);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    }

    #[test]
    fn range_preview_cancels_between_read_blocks_without_writing() {
        let dir = TestDir::new();
        let path = dir.0.join("take.wav");
        let frames = vec![8_192_i16; READ_BLOCK + 2];
        let bytes = wav_mono(&frames);
        std::fs::write(&path, &bytes).unwrap();
        let take = TakeSource {
            path: &path,
            frames: frames.len() as u64,
            sample_rate: 48_000,
        };
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let _hook = take_block_hook::install(move || signal.store(true, Ordering::Relaxed));
        let error = preview_excerpt(take, 0..frames.len() as u64, 48_000, &cancel).unwrap_err();
        assert!(error.contains("canceled"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn streaming_preview_accepts_ranges_beyond_audition_cap() {
        use std::io::Write;
        let dir = TestDir::new();
        let path = dir.0.join("long.wav");
        let frames = MAX_PREVIEW_FRAMES as u32 + 1;
        let size = frames * 2;
        let mut file = std::fs::File::create(&path).unwrap();
        let mut header = wav_mono(&[]);
        header[4..8].copy_from_slice(&(36 + size).to_le_bytes());
        header[40..44].copy_from_slice(&size.to_le_bytes());
        file.write_all(&header).unwrap();
        file.set_len(u64::from(size) + 44).unwrap();
        drop(file);
        let take = TakeSource {
            path: &path,
            frames: u64::from(frames),
            sample_rate: 48_000,
        };
        let error = preview_excerpt(take, 0..u64::from(frames), 48_000, &AtomicBool::new(true))
            .unwrap_err();
        assert!(error.contains("canceled"), "{error}");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn take_audition_reads_only_the_half_open_source_range() {
        let dir = TestDir::new();
        let path = dir.0.join("take.wav");
        std::fs::write(&path, wav_mono(&[0, 8192, -16384, 4096, 0])).unwrap();
        let source = TakeSource {
            path: &path,
            frames: 5,
            sample_rate: 48_000,
        };
        let audio = decode(source, 1..4, 48_000).unwrap();
        assert_eq!(audio.frames(), &[[0.25; 2], [-0.5; 2], [0.125; 2]]);
        assert_eq!(
            peaks(source, &AtomicBool::new(false)).unwrap(),
            [0.0, 0.25, 0.5, 0.125, 0.0]
        );
        assert!(decode(source, 1..6, 48_000).is_err());
        assert!(decode(source, 3..3, 48_000).is_err());
        assert!(peaks(source, &AtomicBool::new(true)).is_err());
        let cancel = AtomicBool::new(false);
        let excerpt = prepare_excerpt(source, 1..4, 48_000, &cancel).unwrap();
        let copied =
            hex_media::decode_wav_file(&excerpt.path, hex_media::Limits::new(4096, 16)).unwrap();
        assert_eq!(copied.audio().frames(), audio.frames());
        assert_eq!(excerpt.preview.playback_frames, 3);
        assert!(excerpt.preview.waveform.has_identical_channels());
        assert_ne!(excerpt.path, path);
        cancel.store(true, Ordering::Relaxed);
        assert!(prepare_excerpt(source, 1..4, 48_000, &cancel).is_err());
    }
}
