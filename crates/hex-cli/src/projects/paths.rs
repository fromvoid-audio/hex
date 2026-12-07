//! Stream reader bounds, project-relative asset path resolution, and protected
//! destination guards for headless CLI import/render/export.

use hex_media::{VerifiedWavReaderLimits, WavReaderLimits};
use hex_project::Project;
use std::{
    error::Error,
    io,
    path::{Path, PathBuf},
};

/// Upper bounds for content-verified streamed timeline sources (supports > 2h at 192 kHz).
pub(super) const STREAM_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub(super) const STREAM_MAX_SOURCE_FRAMES: u64 = 2 * 60 * 60 * 192_000;
const STREAM_MAX_HEADER_COUNT: usize = 1024;
// Matches hex-stream/hex-native-audio so >=16x downsampling (e.g. 192 kHz -> 8 kHz)
// fits a full 4096-frame resampled page plus Kaiser filter support (~98,688 source frames).
const STREAM_MAX_WINDOW_FRAMES: usize = 131_072;
const STREAM_MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;

pub(crate) fn stream_reader_limits() -> VerifiedWavReaderLimits {
    VerifiedWavReaderLimits::new(
        WavReaderLimits::new(
            STREAM_MAX_FILE_BYTES,
            STREAM_MAX_SOURCE_FRAMES,
            STREAM_MAX_HEADER_COUNT,
            STREAM_MAX_WINDOW_FRAMES,
        ),
        STREAM_MAX_MANIFEST_BYTES,
    )
}

pub(super) fn project_base_dir(input: &Path) -> &Path {
    input
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(super) fn resolve_asset_path(project_dir: &Path, asset_path: &Path) -> PathBuf {
    if asset_path.is_absolute() {
        asset_path.to_path_buf()
    } else {
        project_dir.join(asset_path)
    }
}

#[cfg(unix)]
fn same_file_metadata(left: &std::fs::Metadata, right: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    left.dev() == right.dev() && left.ino() == right.ino()
}

#[cfg(not(unix))]
fn same_file_metadata(_left: &std::fs::Metadata, _right: &std::fs::Metadata) -> bool {
    false
}

fn same_existing_file(left: &Path, right: &Path) -> bool {
    let (Ok(left_metadata), Ok(right_metadata)) =
        (std::fs::metadata(left), std::fs::metadata(right))
    else {
        return false;
    };
    same_file_metadata(&left_metadata, &right_metadata)
        || matches!(
            (std::fs::canonicalize(left), std::fs::canonicalize(right)),
            (Ok(left_path), Ok(right_path)) if left_path == right_path
        )
}

pub(crate) fn refuse_protected_destination(
    input_project: &Path,
    project: &Project,
    destination: &Path,
) -> Result<(), Box<dyn Error>> {
    if input_project == destination || same_existing_file(input_project, destination) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "export destination conflicts with input project {}",
                input_project.display()
            ),
        )
        .into());
    }
    let project_dir = project_base_dir(input_project);
    for asset in project.assets() {
        let source_path = resolve_asset_path(project_dir, asset.path());
        if source_path == destination || same_existing_file(&source_path, destination) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "export destination conflicts with source media {}",
                    source_path.display()
                ),
            )
            .into());
        }
    }
    Ok(())
}
