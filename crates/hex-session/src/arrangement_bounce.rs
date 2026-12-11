//! Control-owned selected Arrangement bounce. Rendering and durable create-new
//! media finish before one reserved project/media/history adoption. Originals
//! remain untouched; failed/cancelled jobs remove only their own unpublished files.
use super::*;
#[cfg(test)]
use hex_project::BounceFile;
use hex_project::{BounceTarget, BounceTrack};
#[cfg(test)]
use std::fs;
use std::path::Path;
#[cfg(test)]
use std::sync::atomic::AtomicU64;
#[cfg(test)]
use std::sync::atomic::Ordering;

mod adopt;
mod console;
mod execute;
mod freeze;
mod isolate;
mod media;
mod merge_into;
pub(crate) mod parallel;
mod paste_clipboard;
pub(crate) mod streamed;

pub(crate) use adopt::BounceAdoptionInput;
pub(crate) use console::console_midi_clip;
pub(crate) use execute::{BounceJobSpec, ParallelBounceSpec};
pub(crate) use isolate::isolated;
pub(crate) use parallel::{PrepareBounceError, PreparedBounceMedia, PreparedBounceWork};
pub use streamed::{StreamedBounceRequest, StreamedBouncer};

#[cfg(test)]
static NEXT_JOB: AtomicU64 = AtomicU64::new(0);

/// Complete options for [`Session::bounce_arrangement_with_options`].
pub(crate) struct BounceArrangementOptions<'a> {
    pub(crate) target: BounceTarget,
    pub(crate) in_place: bool,
    pub(crate) adoption: hex_project::BounceAdoption,
    pub(crate) directory: &'a Path,
    pub(crate) control: &'a hex_export::ExportControl,
    pub(crate) previous: Option<&'a hex_engine::PreparedRevision>,
    pub(crate) streamed: Option<StreamedBouncer>,
    pub(crate) auto_color_group_tracks: bool,
}

impl Session {
    /// Headless control entry point; native workers use the same transaction
    /// with their existing device-resource admission/publication hook.
    pub fn bounce_arrangement(
        &mut self,
        target: BounceTarget,
        in_place: bool,
        directory: &Path,
        control: &hex_export::ExportControl,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), String> {
        self.bounce_arrangement_adopting(
            target,
            in_place,
            hex_project::BounceAdoption::NewTracks,
            directory,
            control,
            previous,
        )
    }

    /// As [`Self::bounce_arrangement`] with an explicit new-track adoption:
    /// optionally muting the sources or landing at a clip drop, in the same
    /// adoption edit and Undo step.
    pub fn bounce_arrangement_adopting(
        &mut self,
        target: BounceTarget,
        in_place: bool,
        adoption: hex_project::BounceAdoption,
        directory: &Path,
        control: &hex_export::ExportControl,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), String> {
        self.bounce_arrangement_with_options(BounceArrangementOptions {
            target,
            in_place,
            adoption,
            directory,
            control,
            previous,
            streamed: None,
            auto_color_group_tracks: false,
        })
    }

    /// As [`Self::bounce_arrangement_adopting`]; items with file-backed sources
    /// render through `options.streamed`, the host's offline page provider.
    /// Without one they refuse explicitly before adoption.
    pub(crate) fn bounce_arrangement_with_options(
        &mut self,
        options: BounceArrangementOptions<'_>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), String> {
        let BounceArrangementOptions {
            target,
            in_place,
            adoption,
            directory,
            control,
            previous,
            streamed,
            auto_color_group_tracks,
        } = options;
        self.project()
            .validate_bounce_adoption(&target, in_place, adoption)
            .map_err(|e| e.to_string())?;
        let captured = target.clone();
        self.bounce_arrangement_parallel_with_spec(
            ParallelBounceSpec {
                target,
                in_place,
                directory,
                control,
                resident_frame_budget: None,
            },
            |session, project, _, _, _| {
                let waveforms = std::cell::RefCell::new(
                    session
                        .audio_clip_waveforms()
                        .map_err(|e| PrepareBounceError::Fatal(e.to_string()))?,
                );
                crate::prepare_with_waveforms(
                    project,
                    &session.media_bank(),
                    session.sine_table(),
                    None,
                    &session.audio_transforms,
                    &waveforms,
                )
                .map(|prepared| PreparedBounceWork {
                    runtime: streamed::BounceRevision::capture(
                        Arc::new(prepared),
                        &session.verified_sources,
                    ),
                    runtime_bytes: 0,
                })
                .map_err(|e| PrepareBounceError::Fatal(e.to_string()))
            },
            |path, revision, project, item, tails, control| {
                streamed::render_item(
                    streamed::BounceRenderInput {
                        path,
                        revision,
                        isolated_project: Some(project),
                        resources: None,
                        start: item.start,
                        frames: item.end - item.start,
                        include_tails: tails,
                        control,
                        bouncer: streamed,
                    },
                    None,
                )
            },
            |session, prepared, files| {
                session
                    .adopt_arrangement_bounce_with(
                        BounceAdoptionInput {
                            target: captured,
                            in_place,
                            adoption,
                            files,
                            prepared,
                            previous,
                            auto_color_group_tracks,
                        },
                        |input| {
                            crate::import_batch::prepare_asset_free(input, &mut || {
                                control.seal_prepared_adoption().map_err(|_| {
                                    SessionError::Invalid("bounce cancelled before adoption")
                                })
                            })
                        },
                    )
                    .map_err(|e| e.to_string())
            },
        )
    }
}

#[cfg(test)]
mod tests;
