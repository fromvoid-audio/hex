//! Copy original sample bytes to a browser folder on a control worker.
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

/// Publish a complete copy in an existing folder. Preserve the native name
/// when available, and append a number before the extension on collision.
pub fn copy_sample(source: &Path, directory: &Path) -> io::Result<PathBuf> {
    let name = source
        .file_name()
        .ok_or_else(|| io::Error::other("missing sample name"))?;
    let (mut original, metadata) = crate::catalog::open_sample_file(source)?;
    let mut staged = tempfile::Builder::new()
        .prefix(".hex-sample-")
        .tempfile_in(directory)?;
    let copied = io::copy(
        &mut original.by_ref().take(metadata.len()),
        staged.as_file_mut(),
    )?;
    if copied != metadata.len() || original.metadata()?.len() != copied {
        return Err(io::Error::other("sample size changed while copying"));
    }
    staged.as_file().sync_all()?;

    for number in 1..=1_000 {
        let destination = if number == 1 {
            directory.join(name)
        } else {
            let mut candidate = source.file_stem().unwrap_or(name).to_os_string();
            candidate.push(format!(" {number}"));
            if let Some(extension) = source.extension() {
                candidate.push(".");
                candidate.push(extension);
            }
            directory.join(candidate)
        };
        match staged.persist_noclobber(&destination) {
            Ok(_) => return Ok(destination),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                staged = error.file;
            }
            Err(error) => return Err(error.error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no available sample name",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn copies_original_bytes_without_replacing_samples() {
        let root = crate::test_temp::TestTempDir::new("hex-collect-sample");
        let sample = root.join("Kick.WAV");
        let folder = root.join("kit");
        fs::create_dir(&folder).unwrap();
        fs::write(&sample, b"source").unwrap();
        fs::write(folder.join("Kick.WAV"), b"existing").unwrap();

        let copied = copy_sample(&sample, &folder).unwrap();
        assert_eq!(copied, folder.join("Kick 2.WAV"));
        assert_eq!(fs::read(copied).unwrap(), b"source");
        assert_eq!(fs::read(&sample).unwrap(), b"source");
        assert_eq!(fs::read(folder.join("Kick.WAV")).unwrap(), b"existing");
        assert_eq!(folder.read_dir().unwrap().count(), 2);

        assert!(copy_sample(&root.join("missing.wav"), &folder).is_err());
        assert_eq!(folder.read_dir().unwrap().count(), 2);
    }
}
