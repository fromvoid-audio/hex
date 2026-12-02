//! Streaming WAV (PCM16, PCM24, Float32) and RFC 9639 FLAC block writers.
use crate::{
    BlockRenderer, ExportError, ExportFormat, FLOAT32_WAV_HEADER_BYTES, FRAMES_PER_BLOCK,
    IO_BUFFER_BYTES, dither, format, wav_pipeline,
};
use std::{
    fs::File,
    io::{BufWriter, Write},
};

pub(crate) struct WavWriteSpec {
    pub(crate) sample_rate: u32,
    pub(crate) start: u64,
    pub(crate) frames: u64,
    pub(crate) data_bytes: u32,
    pub(crate) byte_rate: u32,
    pub(crate) encoding: ExportFormat,
}

/// Write the header and every rendered frame; returns the clipped-sample count.
/// `start` is the timeline frame of the first written frame; PCM16 dither is
/// anchored to it so a range export matches the same slice of a longer one.
pub(crate) fn write_wav(
    file: File,
    spec: WavWriteSpec,
    renderer: &mut impl BlockRenderer,
) -> Result<u64, ExportError> {
    let WavWriteSpec {
        sample_rate,
        start,
        frames,
        data_bytes,
        byte_rate,
        encoding,
    } = spec;
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    let file = write_fault::Writer::new(file);
    let mut writer = wav_pipeline::buffered_wav_writer(file);
    write_header_encoded(&mut writer, sample_rate, data_bytes, byte_rate, encoding)?;
    let quantiser = dither::Pcm16Quantiser::main();

    if let Some(buffered) = renderer.buffered_frames() {
        const BUFFERED_ENCODE_FRAMES: usize = 2_048;
        let mut clipped = 0_u64;
        let frame_bytes = encoding.frame_bytes() as usize;
        let mut encoded_block = [0_u8; BUFFERED_ENCODE_FRAMES * format::MAX_FRAME_BYTES];
        let mut scaled_block = [[0.0_f32; 2]; BUFFERED_ENCODE_FRAMES];
        let apply_gain = buffered.gain != 1.0;
        let total = usize::try_from(frames)
            .ok()
            .filter(|&n| n <= buffered.frames.len())
            .ok_or(ExportError::Invalid("buffered export underrun"))?;
        let mut offset = 0_usize;
        let mut position = start;
        while offset < total {
            buffered.control.check()?;
            let count = (total - offset).min(BUFFERED_ENCODE_FRAMES);
            let slice = if apply_gain {
                crate::post::apply_gain_into(
                    &buffered.frames[offset..offset + count],
                    &mut scaled_block[..count],
                    buffered.gain,
                );
                &scaled_block[..count]
            } else {
                &buffered.frames[offset..offset + count]
            };
            let bytes = &mut encoded_block[..count * frame_bytes];
            clipped += format::encode_wav_block(encoding, quantiser, slice, position, bytes)?;
            write_all(&mut writer, bytes, "write samples")?;
            if apply_gain {
                buffered.control.advance(count);
            }
            offset += count;
            position = position.wrapping_add(count as u64);
        }
        buffered.control.check()?;
        writer.flush().map_err(|source| ExportError::Io {
            operation: "flush the temporary wav",
            source,
        })?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|source| ExportError::Io {
                operation: "synchronize the temporary wav",
                source,
            })?;
        return Ok(clipped);
    }

    if frames >= wav_pipeline::MIN_PIPELINED_WAV_FRAMES {
        match wav_pipeline::PipelinedWavWriter::spawn(writer, encoding, quantiser) {
            Ok((mut pipelined, mut chunk)) => {
                // Render a full 8,192-frame WAV chunk (32 x 256-frame blocks) per call
                // so SessionPlayback amortizes pipeline prologue/epilogue over 32 blocks
                // while keeping cancellation polling sub-millisecond (~0.5 ms per chunk).
                const PIPELINED_RENDER_BATCH_FRAMES: usize = wav_pipeline::PIPELINE_CHUNK_FRAMES;
                let mut chunk_used = 0_usize;
                let mut chunk_start = start;
                let mut remaining = frames;
                while remaining > 0 {
                    let room = wav_pipeline::PIPELINE_CHUNK_FRAMES - chunk_used;
                    if room == 0 {
                        chunk = pipelined.submit_and_recycle(chunk, chunk_used, chunk_start)?;
                        chunk_start = chunk_start.wrapping_add(chunk_used as u64);
                        chunk_used = 0;
                    }
                    let count = remaining
                        .min(PIPELINED_RENDER_BATCH_FRAMES as u64)
                        .min((wav_pipeline::PIPELINE_CHUNK_FRAMES - chunk_used) as u64)
                        as usize;
                    renderer.render_block(&mut chunk[chunk_used..chunk_used + count])?;
                    chunk_used += count;
                    remaining -= count as u64;
                }
                return pipelined.finish(chunk, chunk_used, chunk_start);
            }
            Err(returned) => {
                writer = returned;
            }
        }
    }

    let mut clipped = 0_u64;
    let frame_bytes = encoding.frame_bytes() as usize;
    let mut encoded_block = [0_u8; FRAMES_PER_BLOCK * format::MAX_FRAME_BYTES];
    let mut position = start;

    let mut block = [[0.0; 2]; FRAMES_PER_BLOCK];
    let mut remaining = frames;
    while remaining > 0 {
        let count = remaining.min(FRAMES_PER_BLOCK as u64) as usize;
        renderer.render_block(&mut block[..count])?;
        let bytes = &mut encoded_block[..count * frame_bytes];
        clipped += format::encode_wav_block(encoding, quantiser, &block[..count], position, bytes)?;
        write_all(&mut writer, bytes, "write samples")?;
        remaining -= count as u64;
        position = position.wrapping_add(count as u64);
    }
    writer.flush().map_err(|source| ExportError::Io {
        operation: "flush the temporary wav",
        source,
    })?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|source| ExportError::Io {
            operation: "synchronize the temporary wav",
            source,
        })?;
    Ok(clipped)
}

/// Write a streaming RFC 9639 FLAC file from rendered blocks; returns
/// `(clipped_samples, encoded_bytes)`. 16-bit FLAC shares the exact
/// timeline-anchored TPDF dither and silence-preservation law as `Pcm16`.
pub(crate) fn write_flac(
    file: File,
    sample_rate: u32,
    start: u64,
    frames: u64,
    encoding: ExportFormat,
    renderer: &mut impl BlockRenderer,
) -> Result<(u64, u64), ExportError> {
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    let file = write_fault::Writer::new(file);
    let writer = BufWriter::with_capacity(IO_BUFFER_BYTES, file);
    let mut flac = hex_media::FlacStreamWriter::new(
        writer,
        sample_rate,
        2,
        encoding.bits_per_sample(),
        frames,
    )
    .map_err(map_flac_encode_error)?;
    let mut clipped = 0_u64;
    let quantiser = dither::Pcm16Quantiser::main();
    let mut position = start;
    let mut block = [[0.0_f32; 2]; FRAMES_PER_BLOCK];
    let mut pcm_block = [[0_i32; 2]; FRAMES_PER_BLOCK];
    if let Some(buffered) = renderer.buffered_frames() {
        let apply_gain = buffered.gain != 1.0;
        let total = usize::try_from(frames)
            .ok()
            .filter(|&n| n <= buffered.frames.len())
            .ok_or(ExportError::Invalid("buffered export underrun"))?;
        let mut offset = 0_usize;
        while offset < total {
            buffered.control.check()?;
            let count = (total - offset).min(FRAMES_PER_BLOCK);
            let slice = if apply_gain {
                crate::post::apply_gain_into(
                    &buffered.frames[offset..offset + count],
                    &mut block[..count],
                    buffered.gain,
                );
                &block[..count]
            } else {
                &buffered.frames[offset..offset + count]
            };
            clipped += format::quantise_integer_block(
                encoding,
                quantiser,
                slice,
                position,
                &mut pcm_block[..count],
            )?;
            flac.write_stereo_frames(&pcm_block[..count])
                .map_err(map_flac_encode_error)?;
            if apply_gain {
                buffered.control.advance(count);
            }
            offset += count;
            position = position.wrapping_add(count as u64);
        }
        buffered.control.check()?;
    } else {
        let mut remaining = frames;
        while remaining > 0 {
            let count = remaining.min(FRAMES_PER_BLOCK as u64) as usize;
            renderer.render_block(&mut block[..count])?;
            clipped += format::quantise_integer_block(
                encoding,
                quantiser,
                &block[..count],
                position,
                &mut pcm_block[..count],
            )?;
            flac.write_stereo_frames(&pcm_block[..count])
                .map_err(map_flac_encode_error)?;
            remaining -= count as u64;
            position = position.wrapping_add(count as u64);
        }
    }
    let (mut writer, bytes_written) = flac.finish().map_err(map_flac_encode_error)?;
    writer.flush().map_err(|source| ExportError::Io {
        operation: "flush the temporary flac",
        source,
    })?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|source| ExportError::Io {
            operation: "synchronize the temporary flac",
            source,
        })?;
    Ok((clipped, bytes_written))
}

pub(crate) fn map_flac_encode_error(error: hex_media::ImportError) -> ExportError {
    match error {
        hex_media::ImportError::Io(source) => ExportError::Io {
            operation: "write flac samples",
            source,
        },
        hex_media::ImportError::Invalid(reason) => ExportError::Invalid(reason),
        other => ExportError::Media(other.to_string()),
    }
}

// Simulate an underlying staged-file write failure, including a partial write,
// without filling a real user volume. Production always uses the File directly.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) mod write_fault {
    use std::{
        cell::Cell,
        fs::File,
        io::{self, Write},
    };

    thread_local! { static LIMIT: Cell<Option<usize>> = const { Cell::new(None) }; }

    pub(crate) struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            LIMIT.with(|limit| limit.set(None));
        }
    }
    pub(crate) fn after(bytes: usize) -> Guard {
        LIMIT.with(|limit| limit.set(Some(bytes)));
        Guard
    }
    pub(super) struct Writer {
        file: File,
        remaining: Option<usize>,
    }
    impl Writer {
        pub(super) fn new(file: File) -> Self {
            Self {
                file,
                remaining: LIMIT.with(Cell::get),
            }
        }
        pub(super) fn sync_all(&self) -> io::Result<()> {
            self.file.sync_all()
        }
    }
    impl crate::wav_pipeline::SyncFile for Writer {
        fn sync_file_all(&self) -> io::Result<()> {
            self.sync_all()
        }
    }
    impl Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let count = match self.remaining {
                Some(0) => {
                    return Err(io::Error::from_raw_os_error(
                        rustix::io::Errno::NOSPC.raw_os_error(),
                    ));
                }
                Some(remaining) => bytes.len().min(remaining),
                None => bytes.len(),
            };
            let written = self.file.write(&bytes[..count])?;
            if let Some(remaining) = &mut self.remaining {
                *remaining -= written;
            }
            Ok(written)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }
    impl io::Seek for Writer {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.file.seek(pos)
        }
    }
}

pub(crate) fn write_all(
    writer: &mut impl Write,
    bytes: &[u8],
    operation: &'static str,
) -> Result<(), ExportError> {
    writer
        .write_all(bytes)
        .map_err(|source| ExportError::Io { operation, source })
}

pub(crate) fn write_header_encoded(
    writer: &mut impl Write,
    rate: u32,
    data_bytes: u32,
    byte_rate: u32,
    encoding: ExportFormat,
) -> Result<(), ExportError> {
    // Callers bound `data_bytes` by `u32::MAX - riff_overhead`.
    let riff_bytes = encoding.riff_overhead() + data_bytes;
    let block_align = encoding.frame_bytes() as u16;
    let bits_per_sample = encoding.sample_bytes() as u16 * 8;
    let mut header = [0_u8; FLOAT32_WAV_HEADER_BYTES as usize];
    header[..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&riff_bytes.to_le_bytes());
    header[8..16].copy_from_slice(b"WAVEfmt ");
    let fmt_bytes: u32 = if encoding.is_integer() { 16 } else { 18 };
    let format_tag = encoding.format_tag();
    header[16..20].copy_from_slice(&fmt_bytes.to_le_bytes());
    header[20..22].copy_from_slice(&format_tag.to_le_bytes());
    header[22..24].copy_from_slice(&2_u16.to_le_bytes());
    header[24..28].copy_from_slice(&rate.to_le_bytes());
    header[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    header[32..34].copy_from_slice(&block_align.to_le_bytes());
    header[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    let data_chunk = match encoding {
        ExportFormat::Pcm16 | ExportFormat::Pcm24 => 36,
        ExportFormat::Float32 => {
            // cbSize = 0, then the fact chunk's per-channel sample-frame count.
            header[36..38].copy_from_slice(&0_u16.to_le_bytes());
            header[38..46].copy_from_slice(b"fact\x04\0\0\0");
            let frames = data_bytes / encoding.frame_bytes();
            header[46..50].copy_from_slice(&frames.to_le_bytes());
            50
        }
        ExportFormat::Flac16 | ExportFormat::Flac24 => {
            return Err(ExportError::Invalid(
                "flac format does not use a wav header",
            ));
        }
    };
    header[data_chunk..data_chunk + 4].copy_from_slice(b"data");
    header[data_chunk + 4..data_chunk + 8].copy_from_slice(&data_bytes.to_le_bytes());
    write_all(
        writer,
        &header[..encoding.header_bytes() as usize],
        "write the WAV header",
    )
}
