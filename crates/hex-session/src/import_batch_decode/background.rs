//! Finder imports separate file work from the FIFO session command that
//! installs the prepared audio. Only the session can quote working limits,
//! validate a live destination or publish a project/history revision.
use super::*;
use crate::{DocumentAudioMode, SourcePlanReservation, VerifiedAudioFile, service::Request};
use std::fmt;
use std::sync::{atomic::AtomicBool, mpsc};

#[derive(Debug)]
pub enum AudioBatchWork {
    Inline,
    Recording(crate::import_batch::ConsoleRecording),
    Plan(mpsc::SyncSender<BackgroundAudioRead>),
    Install(Box<PreparedAudioRead>),
}

pub(super) enum Inputs {
    Resident(Vec<PreparedImport>),
    Verified(Vec<VerifiedAudioFile>),
}

struct ReadLease(Arc<AtomicBool>);
impl Drop for ReadLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct PreparedAudioRead {
    origin: Arc<hex_project::Project>,
    _lease: ReadLease,
    destination: AudioBatchDestination,
    options: crate::import_batch::AudioImportOptions,
    generation: u64,
    rate: u32,
    mode: DocumentAudioMode,
    paths: Vec<PathBuf>,
    control: Arc<AudioBatchControl>,
    inputs: Result<Inputs, AudioBatchError>,
}

impl fmt::Debug for PreparedAudioRead {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("PreparedAudioRead")
            .field("members", &self.paths.len())
            .finish_non_exhaustive()
    }
}

/// One bounded file-read job. No session, transport, editor or audio graph
/// is borrowed while it runs. The submitter schedules it on a blocking worker.
pub struct BackgroundAudioRead {
    lease: ReadLease,
    job: AudioBatchImport,
    mode: DocumentAudioMode,
    reservation: Option<SourcePlanReservation>,
    existing_files: usize,
    shutdown: Arc<AtomicBool>,
}

impl BackgroundAudioRead {
    pub(crate) fn new(job: AudioBatchImport, session: &Session) -> Result<Self, AudioBatchError> {
        let reservation = session
            .source_plan_reservation()
            .map(|mut r| -> Result<_, SessionError> {
                for source in session.verified_sources.values() {
                    r.max_path_bytes = r
                        .max_path_bytes
                        .checked_sub(source.path_data_bytes())
                        .ok_or(SessionError::Invalid(
                            "retained source paths exceed reservation",
                        ))?;
                    r.max_manifest_bytes = r
                        .max_manifest_bytes
                        .checked_sub(source.manifest_bytes())
                        .ok_or(SessionError::Invalid(
                            "retained source manifests exceed reservation",
                        ))?;
                }
                r.max_retained_sources = r
                    .max_retained_sources
                    .saturating_sub(session.verified_sources.len())
                    .saturating_sub(session.media.len());
                Ok(r)
            })
            .transpose()?;
        session
            .finder_read_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| SessionError::Invalid("another audio file read is still active"))?;
        Ok(Self {
            lease: ReadLease(Arc::clone(&session.finder_read_busy)),
            job,
            mode: session.audio_mode(),
            existing_files: session.verified_sources.len(),
            shutdown: Arc::clone(&session.shutdown),
            reservation,
        })
    }

    /// The matching final request reports success, cancellation or failure
    /// through the ordinary batch receipt, keeping FIFO edit acknowledgements independent.
    pub fn read(self) -> Request {
        let inputs = self.read_inputs();
        let job = self.job;
        let prepared = PreparedAudioRead {
            origin: Arc::clone(&job.project),
            _lease: self.lease,
            destination: job.destination,
            options: job.options,
            generation: job.context.project_generation,
            rate: job.project.sample_rate(),
            mode: self.mode,
            paths: job.paths.clone(),
            control: Arc::clone(&job.control),
            inputs,
        };
        Request::ImportAudioBatch {
            paths: job.paths,
            destination: job.destination,
            options: job.options,
            control: job.control,
            context: job.context,
            work: AudioBatchWork::Install(Box::new(prepared)),
            audition_timing: None,
        }
    }

    fn read_inputs(&self) -> Result<Inputs, AudioBatchError> {
        let job = &self.job;
        let mut current = || {
            if self.shutdown.load(Ordering::Acquire) {
                job.control.request_cancel();
            }
            job.context
        };
        job.check(&mut current)?;
        if self.mode != DocumentAudioMode::VerifiedStreaming
            && !job.requires_file_backing(self.reservation, &mut current)?
        {
            let members = job.read_resident(&mut current)?;
            if let Some(dir) = hex_storage::wav_analysis::cache_directory() {
                let limits = self.reservation.map_or_else(
                    || {
                        hex_media::VerifiedWavReaderLimits::new(
                            hex_media::WavReaderLimits::new(
                                crate::resident_import::IMPORT_FILE_LIMIT as u64,
                                crate::resident_import::IMPORT_FRAME_LIMIT as u64,
                                128,
                                4096,
                            ),
                            256 * 1024,
                        )
                    },
                    |r| r.reader,
                );
                for member in &members {
                    let _ = member.publish_finder_analysis(
                        &dir,
                        job.project.sample_rate(),
                        limits,
                        || {
                            self.shutdown.load(Ordering::Acquire)
                                || job.control.check_open().is_err()
                        },
                    );
                }
            }
            job.check(&mut current)?;
            return Ok(Inputs::Resident(members));
        }
        if job.options.warp != hex_project::AudioImportWarp::Off {
            return Err(SessionError::Invalid(
                "auto-warp import is unavailable for this audio backend",
            )
            .into());
        }
        let mut budget = self.reservation.ok_or(SessionError::Invalid(
            "verified source reservation unavailable",
        ))?;
        if job.paths.len() > budget.max_retained_sources {
            return Err(
                SessionError::Invalid("verified import exceeds retained source limit").into(),
            );
        }
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(job.paths.len())
            .map_err(|_| SessionError::Allocation)?;
        for (index, original) in job.paths.iter().enumerate() {
            job.check(&mut current)?;
            let source = (|| -> Result<_, SessionError> {
                let path = std::path::absolute(original).map_err(hex_media::ImportError::Io)?;
                budget.max_path_bytes = budget
                    .max_path_bytes
                    .checked_sub(path.capacity())
                    .ok_or(SessionError::Invalid("source path metadata limit reached"))?;
                let mut limits = budget.reader;
                limits.max_manifest_bytes =
                    limits.max_manifest_bytes.min(budget.max_manifest_bytes);
                let waveform = self.mode == DocumentAudioMode::Resident;
                let cancel =
                    || self.shutdown.load(Ordering::Acquire) || job.control.check_open().is_err();
                job.control.publish(6, index + 1, index);
                let dense = self.existing_files.saturating_add(index) >= 48;
                let mut publish_peaks = |peaks: &hex_media::waveform::PeakBuilder| {
                    job.control.publish_live_waveform(
                        index,
                        peaks.total_bins(),
                        peaks.playback_frames() as u64,
                        peaks.completed_bins(),
                        peaks.is_identical_channels(),
                    );
                };
                let mut source = VerifiedAudioFile::inspect_with_waveform_and_peaks(
                    path,
                    crate::audio_sources::VerifiedAudioInspectOptions {
                        project_rate: job.project.sample_rate(),
                        conversion: None,
                        limits,
                        prepare_waveform: waveform,
                        dense,
                    },
                    cancel,
                    |done, total| {
                        job.control.report_work(
                            AudioBatchPhase::Verifying,
                            index,
                            done,
                            total,
                            waveform,
                        )
                    },
                    &mut publish_peaks,
                )?;
                let has_cached_waveform = source.cached_waveform().is_some();
                if waveform
                    && source.was_analysis_restored()
                    && let Some(cached) = source.cached_waveform()
                {
                    job.control.publish_live_waveform_summary(index, cached);
                }
                if waveform
                    && (!has_cached_waveform
                        || (source.playback_cache().is_none() && source.was_analysis_restored()))
                {
                    source.prepare_waveform_with_progress_and_peaks(
                        dense,
                        cancel,
                        |done, total| {
                            job.control.report_work(
                                AudioBatchPhase::Waveform,
                                index,
                                done,
                                total,
                                true,
                            )
                        },
                        |peaks| {
                            if !has_cached_waveform {
                                publish_peaks(peaks);
                            }
                        },
                    )?;
                }
                if let Some(dir) = hex_storage::wav_analysis::cache_directory() {
                    let _ = source.publish_analysis(&dir, cancel);
                }
                budget.max_manifest_bytes = budget
                    .max_manifest_bytes
                    .checked_sub(source.manifest_bytes())
                    .ok_or(SessionError::Invalid(
                        "source manifest metadata limit reached",
                    ))?;
                Ok(source)
            })();
            job.check(&mut current)?;
            sources.push(source.map_err(|source| AudioBatchError::Member {
                member: index + 1,
                path: original.clone(),
                source,
            })?);
            job.control.publish(3, index + 1, index + 1);
        }
        Ok(Inputs::Verified(sources))
    }
}
impl PreparedAudioRead {
    pub(crate) fn attach(
        self,
        job: &mut AudioBatchImport,
        session: &Session,
    ) -> Result<(), AudioBatchError> {
        if self.generation != job.context.project_generation
            || self.rate != session.project().sample_rate()
            || self.mode != session.audio_mode()
            || self.destination != job.destination
            || self.options != job.options
            || self.paths != job.paths
            || !Arc::ptr_eq(&self.control, &job.control)
        {
            return Err(AudioBatchError::ContextChanged);
        }
        let inputs = self.inputs?;
        if let AudioBatchDestination::Track { track, start } = self.destination {
            let extend = |end: u64, count: u64| {
                end.checked_add(count)
                    .ok_or(SessionError::Invalid("audio import timeline end overflow"))
            };
            let end = match &inputs {
                Inputs::Resident(members) => members
                    .iter()
                    .try_fold(start, |end, m| extend(end, m.audio.frames().len() as u64))?,
                Inputs::Verified(sources) => sources
                    .iter()
                    .try_fold(start, |end, s| extend(end, s.playback_frames()))?,
            };
            let overlaps = |clip: &&hex_project::Clip| {
                clip.start() < end && start < clip.start().saturating_add(clip.duration())
            };
            let original = self
                .origin
                .track(track)
                .ok_or(AudioBatchError::ContextChanged)?;
            let current = session
                .project()
                .track(track)
                .ok_or(AudioBatchError::ContextChanged)?;
            let audio_unchanged = original
                .clips()
                .iter()
                .filter(overlaps)
                .eq(current.clips().iter().filter(overlaps));
            let midi_unchanged = (original.midi_clips().is_empty()
                && current.midi_clips().is_empty())
                || original
                    .midi_clips_in_audio_overwrite(self.origin.tempo_map(), start, end)
                    .map_err(SessionError::from)?
                    .eq(current
                        .midi_clips_in_audio_overwrite(session.project().tempo_map(), start, end)
                        .map_err(SessionError::from)?);
            if !audio_unchanged || !midi_unchanged {
                return Err(SessionError::Invalid(
                    "audio import destination was edited while reading files",
                )
                .into());
            }
        }
        job.inputs = Some(inputs);
        Ok(())
    }
}
