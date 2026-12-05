//! Sequential and parallel Arrangement bounce job execution and scratch cleanup.
use super::{
    NEXT_JOB, PrepareBounceError, PreparedBounceMedia, PreparedBounceWork, isolated,
    parallel::{self, BouncePlanSpec},
};
use crate::{DocumentAudioMode, MAX_ASSETS, PreparedImport, Project, Session};
use hex_project::{BounceFile, BounceTarget, BounceTrack};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

/// Target, output directory, and cancellation control for one bounce job.
pub(crate) struct BounceJobSpec<'a> {
    pub(crate) target: BounceTarget,
    pub(crate) in_place: bool,
    pub(crate) directory: &'a Path,
    pub(crate) control: &'a hex_export::ExportControl,
}

/// Target, output directory, control, and resident budget for parallel bounce.
pub(crate) struct ParallelBounceSpec<'a> {
    pub(crate) target: BounceTarget,
    pub(crate) in_place: bool,
    pub(crate) directory: &'a Path,
    pub(crate) control: &'a hex_export::ExportControl,
    pub(crate) resident_frame_budget: Option<u64>,
}

fn reserve_bounce_folder(
    directory: &Path,
    count: usize,
) -> Result<(PathBuf, Vec<PathBuf>), String> {
    fs::create_dir_all(directory).map_err(|e| format!("could not create bounce folder: {e}"))?;
    let directory = fs::canonicalize(directory).map_err(|e| e.to_string())?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let folder = directory.join(format!(
        "arrangement-{}-{nonce}-{}",
        std::process::id(),
        NEXT_JOB.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&folder).map_err(|e| format!("could not reserve bounce folder: {e}"))?;
    let paths = (0..count)
        .map(|i| folder.join(format!("track-{i}.wav")))
        .collect::<Vec<_>>();
    Ok((folder, paths))
}

fn cleanup_failed_bounce(folder: &Path, published: Vec<PathBuf>) {
    for path in published {
        let _ = fs::remove_file(path);
    }
    // `folder` was freshly created exclusively for this bounce job via
    // `fs::create_dir`, and all worker threads have already joined.
    // Removing the directory tree also cleans up any staging files
    // retained by `hex-export` when a concurrent worker was cancelled
    // mid-publication.
    let _ = fs::remove_dir_all(folder);
}

impl Session {
    pub(crate) fn bounce_arrangement_using<R, T>(
        &mut self,
        job: BounceJobSpec<'_>,
        mut prepare: impl FnMut(&Session, &Project, u64) -> Result<R, String>,
        mut render: impl FnMut(
            &Path,
            R,
            &Project,
            &BounceTrack,
            bool,
            &hex_export::ExportControl,
        ) -> Result<u64, String>,
        commit: impl FnOnce(&mut Session, Vec<PreparedImport>, Vec<BounceFile>) -> Result<T, String>,
    ) -> Result<T, String> {
        let BounceJobSpec {
            target,
            in_place,
            directory,
            control,
        } = job;
        if self.audio_mode != DocumentAudioMode::Resident {
            return Err("arrangement bounce requires resident audio".into());
        }
        let plan = self
            .project()
            .plan_arrangement_bounce(&target, in_place)
            .map_err(|e| e.to_string())?;
        if plan.is_empty() {
            if control.is_cancelled() || self.shutdown.load(Ordering::Acquire) {
                return Err("bounce cancelled".into());
            }
            return commit(self, Vec::new(), Vec::new());
        }
        if self
            .media
            .len()
            .checked_add(plan.len())
            .is_none_or(|n| n > MAX_ASSETS)
        {
            return Err("bounce exceeds resident asset limit".into());
        }
        let (folder, paths) = reserve_bounce_folder(directory, plan.len())?;
        let mut published = Vec::new();
        let result = (|| {
            control
                .prepare_bounce_items(plan.len())
                .map_err(|e| e.to_string())?;
            let mut prepared = Vec::new();
            let mut files = Vec::new();
            for (index, (item, path)) in plan.iter().zip(&paths).enumerate() {
                if control.is_cancelled() || self.shutdown.load(Ordering::Acquire) {
                    return Err("bounce cancelled".into());
                }
                let tails = target.includes_tails();
                let maximum = (item.end - item.start)
                    .checked_add(if tails {
                        u64::from(self.project().sample_rate())
                            .checked_mul(hex_export::MAX_ARRANGEMENT_BOUNCE_TAIL_SECONDS)
                            .ok_or("bounce tail budget overflows")?
                    } else {
                        0
                    })
                    .filter(|n| *n <= hex_project::MAX_ARRANGEMENT_BOUNCE_FRAMES)
                    .ok_or("bounce including tail allowance exceeds its frame budget")?;
                let retained = prepared
                    .iter()
                    .map(|p: &PreparedImport| p.waveform.source_frames() as u64)
                    .sum::<u64>();
                if self
                    .resident_frames
                    .checked_add(retained)
                    .and_then(|n| n.checked_add(maximum))
                    .and_then(|n| {
                        self.native_assets
                            .capacity_frames()
                            .ok()
                            .and_then(|a| a.checked_add(n))
                    })
                    .is_none_or(|n| n > self.max_resident_frames)
                {
                    return Err("bounce exceeds resident frame limit".into());
                }
                let source = isolated(self.project(), &target, item, in_place)?;
                let revision = prepare(
                    self,
                    &source,
                    maximum
                        .checked_add(retained)
                        .ok_or("bounce allowance overflows")?,
                )?;
                let item_control = control
                    .for_bounce_item(index, plan.len())
                    .map_err(|e| e.to_string())?;
                let frames = render(path, revision, &source, item, tails, &item_control)?;
                published.push(path.clone());
                let decoded = hex_media::decode_wav_file(
                    path,
                    hex_media::Limits::new(
                        64 * 1024 * 1024 + 44,
                        hex_project::MAX_ARRANGEMENT_BOUNCE_FRAMES as usize,
                    ),
                )
                .map_err(|e| e.to_string())?;
                prepared.push(PreparedImport::new(decoded).map_err(|e| e.to_string())?);
                item_control.finish_bounce_item();
                files.push(BounceFile {
                    source: item.source,
                    track: item.track,
                    start: item.start,
                    frames,
                    path: path.clone(),
                });
            }
            if control.is_cancelled() || self.shutdown.load(Ordering::Acquire) {
                return Err("bounce cancelled".into());
            }
            commit(self, prepared, files)
        })();
        if result.is_err() {
            cleanup_failed_bounce(&folder, published);
        }
        result
    }

    /// Bounded-concurrency parallel bounce execution with automatic resident or
    /// verified streamed media preparation per output.
    pub(crate) fn bounce_arrangement_parallel_with_spec<R: Send, T>(
        &mut self,
        spec: ParallelBounceSpec<'_>,
        prepare: impl FnMut(
            &Session,
            &Project,
            &BounceTrack,
            u64,
            usize,
        ) -> Result<PreparedBounceWork<R>, PrepareBounceError>,
        render: impl Fn(
            &Path,
            R,
            &Project,
            &BounceTrack,
            bool,
            &hex_export::ExportControl,
        ) -> Result<u64, String>
        + Sync,
        commit: impl FnOnce(
            &mut Session,
            Vec<PreparedBounceMedia>,
            Vec<BounceFile>,
        ) -> Result<T, String>,
    ) -> Result<T, String> {
        let ParallelBounceSpec {
            target,
            in_place,
            directory,
            control,
            resident_frame_budget,
        } = spec;
        if self.audio_mode != DocumentAudioMode::Resident && self.source_reservation.is_none() {
            return Err("arrangement bounce requires resident audio".into());
        }
        let plan = self
            .project()
            .plan_arrangement_bounce(&target, in_place)
            .map_err(|e| e.to_string())?;
        if plan.is_empty() {
            if control.is_cancelled() || self.shutdown.load(Ordering::Acquire) {
                return Err("bounce cancelled".into());
            }
            return commit(self, Vec::new(), Vec::new());
        }
        if self
            .media
            .len()
            .checked_add(self.verified_sources.len())
            .and_then(|n| n.checked_add(plan.len()))
            .is_none_or(|n| n > MAX_ASSETS)
        {
            return Err("bounce exceeds resident asset limit".into());
        }
        let (folder, paths) = reserve_bounce_folder(directory, plan.len())?;
        let mut published = Vec::new();
        let result = (|| {
            let (prepared, files) = parallel::run_bounce_plan(
                self,
                BouncePlanSpec {
                    target: &target,
                    in_place,
                    plan: &plan,
                    paths: &paths,
                    control,
                    resident_frame_budget,
                },
                &mut published,
                prepare,
                &render,
            )?;
            commit(self, prepared, files)
        })();
        if result.is_err() {
            cleanup_failed_bounce(&folder, published);
        }
        result
    }
}
