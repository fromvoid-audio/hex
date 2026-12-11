//! Render-only Arrangement samples for browser folders. Each completed WAV is
//! published exclusively and is independent of project assets and history.
use super::{PrepareBounceError, PreparedBounceWork, isolated, parallel, streamed};
use crate::{Project, Session};
use hex_project::{BounceTarget, BounceTrack, ClipId};
use std::{path::Path, sync::atomic::Ordering};

pub(crate) struct SampleCollection<'a> {
    pub(crate) clips: &'a [ClipId],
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
            clips,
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
        let target = BounceTarget::Clips(clips.to_vec());
        let plans = project
            .plan_audio_sample_collection(clips)
            .map_err(|error| error.to_string())?;
        let tails = target.includes_tails();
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
