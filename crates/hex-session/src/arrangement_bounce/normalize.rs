//! Normalize isolated windows sequentially and publish their media in one edit.
use super::media::{BounceMediaContext, prepare_bounce_media};
use crate::{Session, SessionError, bounce_path::BouncePaths, import_batch};
use hex_project::{ClipCommand, Created, NormalizeTarget, NormalizedSample};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

impl Session {
    pub(crate) fn normalize_audio_with<T>(
        &mut self,
        targets: &[NormalizeTarget],
        directory: &Path,
        previous: Option<&hex_engine::PreparedRevision>,
        resident_limit: Option<u64>,
        cancelled: &(impl Fn() -> bool + Sync),
        prepare: impl FnOnce(import_batch::Preparation<'_>) -> Result<T, SessionError>,
    ) -> Result<(Created, T), String> {
        if targets.is_empty()
            || targets.len()
                > hex_project::MAX_ASSETS.saturating_sub(self.project().assets().count())
        {
            return Err("invalid normalized sample count".into());
        }
        let paths = BouncePaths::new(directory)?;
        let mut published = Vec::new();
        let result = (|| {
            let resident = self
                .max_resident_frames
                .saturating_sub(self.resident_frames)
                .saturating_sub(
                    self.native_assets
                        .capacity_frames()
                        .map_err(|_| "resident frame budget overflow")?,
                );
            let remaining =
                AtomicU64::new(resident_limit.map_or(resident, |limit| limit.min(resident)));
            let context = BounceMediaContext {
                sample_rate: self.project().sample_rate(),
                audio_mode: self.audio_mode(),
                source_reservation: self.source_plan_reservation(),
                dense: self.verified_sources.len().saturating_add(targets.len()) >= 48,
                remaining_resident_frames: &remaining,
            };
            let mut prepared = Vec::new();
            let mut samples = Vec::new();
            for (index, &target) in targets.iter().enumerate() {
                if cancelled() || self.shutdown.load(Ordering::Acquire) {
                    return Err("normalize cancelled".into());
                }
                let name = self
                    .project()
                    .clip(target.clip)
                    .map(|c| c.name())
                    .or_else(|| {
                        self.project()
                            .session_audio_clip(target.clip)
                            .map(|c| c.name())
                    })
                    .ok_or("audio clip no longer exists")?;
                let path = paths.wav(&format!("{name} normalized"), index);
                let frames = self.write_normalized_sample(target, &path, cancelled)?;
                published.push(path.clone());
                prepared.push(prepare_bounce_media(&path, frames, &context, cancelled)?);
                samples.push(NormalizedSample {
                    target,
                    path,
                    frames,
                });
            }
            if cancelled() {
                return Err("normalize cancelled".into());
            }
            self.adopt_rendered_media_with(
                ClipCommand::CommitNormalizedAudio(samples).into(),
                prepared,
                previous,
                prepare,
            )
            .map_err(|e| e.to_string())
        })();
        if result.is_err() {
            super::execute::cleanup_failed_bounce(published);
        }
        result
    }
}
