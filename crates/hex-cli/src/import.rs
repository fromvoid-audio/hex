//! Headless import -> canonical edit model -> compiled playback -> export.
use crate::projects::{refuse_protected_destination, stream_reader_limits};
use hex_engine::{Audio, Frame, compile};
use hex_media::VerifiedWavReader;
use hex_project::{Command, Created, Editor, Project};
use std::{collections::BTreeMap, error::Error, io, path::Path};

const MAX_RENDER_WAV_FRAMES: u64 = 8_000_000;
const READ_CHUNK_FRAMES: usize = 65_536;

pub fn render(input: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    // Content-verified container reader (WAV/RF64/AIFF/FLAC) with explicit resident ceiling.
    let mut reader = VerifiedWavReader::open(input, stream_reader_limits())?;
    let sample_rate = reader.sample_rate();
    let total_frames = reader.source_frames();
    if total_frames > MAX_RENDER_WAV_FRAMES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "input audio exceeds render-wav resident frame ceiling ({total_frames} > {MAX_RENDER_WAV_FRAMES})"
            ),
        )
        .into());
    }
    let source_path = if input.is_absolute() {
        input.to_path_buf()
    } else {
        std::env::current_dir()?.join(input)
    };
    let mut editor = Editor::new(Project::new(sample_rate)?, 32)?;
    let asset = match editor.execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
        name: "imported audio".into(),
        path: source_path,
        sample_rate,
        frames: total_frames,
    }))? {
        Created::Imported { asset, .. } => asset,
        _ => return Err("import did not return its asset id".into()),
    };
    refuse_protected_destination(input, editor.project(), output)?;

    let frame_count = usize::try_from(total_frames)?;
    let mut pcm: Vec<Frame> = vec![[0.0; 2]; frame_count];
    let mut offset = 0usize;
    while offset < frame_count {
        let len = (frame_count - offset).min(READ_CHUNK_FRAMES);
        reader.read_frames_into(offset as u64, &mut pcm[offset..offset + len])?;
        offset += len;
    }
    let audio = Audio::new(sample_rate, pcm)?;
    let bank = BTreeMap::from([(asset, audio)]);
    let project = compile::project(editor.project(), &bank)?;
    super::wav::render(output, &project, total_frames)?;
    println!("rendered {total_frames} imported frames at {sample_rate} hz");
    Ok(())
}
