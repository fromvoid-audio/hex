//! Render-only Arrangement samples for browser folders. Each completed WAV is
//! published exclusively and is independent of project assets and history.
use super::{PrepareBounceError, PreparedBounceWork, isolated, parallel, streamed};
use crate::{Project, Session};
use hex_project::{BounceTarget, BounceTrack, ClipId};
use std::{path::Path, sync::atomic::Ordering};

pub(crate) enum SampleTarget<'a> {
    Wavs(&'a [ClipId]),
    Preview {
        track: hex_project::TrackId,
        clip: Option<ClipId>,
    },
}

pub(crate) struct SampleCollection<'a> {
    pub(crate) target: SampleTarget<'a>,
    pub(crate) directory: &'a Path,
    pub(crate) control: &'a hex_export::ExportControl,
}

impl Session {
    pub(crate) fn collect_samples(
        &self,
        spec: SampleCollection<'_>,
        bouncer: Option<streamed::StreamedBouncer>,
        cancelled: impl Fn() -> bool,
    ) -> Result<usize, String> {
        self.render_sample_collection(
            spec,
            cancelled,
            |project| streamed::prepare_headless_item(self, project),
            |path, revision, project, item, tails, control| {
                streamed::render_headless_item(
                    path, revision, project, item, tails, control, bouncer,
                )
            },
        )
    }

    pub(crate) fn render_sample_collection<R>(
        &self,
        spec: SampleCollection<'_>,
        cancelled: impl Fn() -> bool,
        mut prepare: impl FnMut(&Project) -> Result<PreparedBounceWork<R>, PrepareBounceError>,
        mut render: impl FnMut(
            &Path,
            R,
            &Project,
            &BounceTrack,
            bool,
            &hex_export::ExportControl,
        ) -> Result<u64, String>,
    ) -> Result<usize, String> {
        let SampleCollection {
            target,
            directory,
            control,
        } = spec;
        let directory = directory
            .canonicalize()
            .map_err(|error| error.to_string())?;
        if !directory.is_dir() {
            return Err("bounce destination is not a folder".into());
        }
        let project = self.project();
        let preview = matches!(target, SampleTarget::Preview { .. });
        let (target, plans) = match target {
            SampleTarget::Wavs(clips) => (
                BounceTarget::Clips(clips.to_vec()),
                project
                    .plan_audio_sample_collection(clips)
                    .map_err(|e| e.to_string())?,
            ),
            SampleTarget::Preview { track, clip } => {
                let target = match clip {
                    Some(id) if project.clip(id).is_some() || project.midi_clip(id).is_some() => {
                        BounceTarget::Clips(vec![id])
                    }
                    _ => BounceTarget::Track(track),
                };
                let mut item = project
                    .plan_arrangement_bounce(&target, target.is_whole_track())
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|item| clip.is_none_or(|id| item.clips.contains(&id)))
                    .ok_or("no clips to preview")?;
                let limit =
                    u64::from(project.sample_rate() * hex_storage::library_item::PREVIEW_SECONDS);
                item.end = item.end.min(item.start.saturating_add(limit));
                (target, vec![(item, "preview")])
            }
        };
        let tails = !preview && target.includes_tails();
        for (item, _) in &plans {
            let _ = parallel::item_maximum_frames(item, tails, project.sample_rate())?;
        }
        control
            .prepare_bounce_items(plans.len())
            .map_err(|error| error.to_string())?;
        let mut completed = 0;
        let mut run = || {
            for (index, (item, name)) in plans.iter().enumerate() {
                if cancelled() || control.is_cancelled() || self.shutdown.load(Ordering::Acquire) {
                    return Err("bounce cancelled".into());
                }
                let destination = crate::bounce_path::sample_wav(&directory, name)?;
                let item_control = control
                    .for_bounce_item(index, plans.len())
                    .map_err(|error| error.to_string())?;
                let source = isolated(project, &target, item, false)?;
                let work = prepare(&source).map_err(PrepareBounceError::into_message)?;
                render(
                    &destination,
                    work.runtime,
                    &source,
                    item,
                    tails,
                    &item_control,
                )?;
                item_control.finish_bounce_item();
                completed += 1;
            }
            // A library preview is private scratch. The item writer seals
            // cancellation only when the actual library file is ready.
            if preview {
                return Ok(());
            }
            control
                .seal_prepared_adoption()
                .map_err(|error| error.to_string())
        };
        run().map_err(|error: String| {
            if completed == 0 {
                error
            } else {
                format!("{completed} samples bounced before interruption · {error}")
            }
        })?;
        Ok(completed)
    }
}
