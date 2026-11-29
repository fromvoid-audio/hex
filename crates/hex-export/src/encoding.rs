//! Streaming WAV (PCM16, PCM24, Float32) and RFC 9639 FLAC block writers.
use crate::{
    BlockRenderer, ExportError, ExportFormat, FLOAT32_WAV_HEADER_BYTES, FRAMES_PER_BLOCK,
    IO_BUFFER_BYTES, dither, format,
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
    let mut writer = BufWriter::with_capacity(IO_BUFFER_BYTES, file);
    write_header_encoded(&mut writer, sample_rate, data_bytes, byte_rate, encoding)?;
    let mut clipped = 0_u64;
    let quantiser = dither::Pcm16Quantiser::main();
    const FLOAT32_FRAME_BYTES: usize = ExportFormat::Float32.frame_bytes() as usize;
    let mut encoded_block = [0_u8; FRAMES_PER_BLOCK * format::MAX_FRAME_BYTES];
    let mut position = start;

    let mut block = [[0.0; 2]; FRAMES_PER_BLOCK];
    let mut remaining = frames;
    while remaining > 0 {
        let count = remaining.min(FRAMES_PER_BLOCK as u64) as usize;
        renderer.render_block(&mut block[..count])?;
        if encoding == ExportFormat::Float32 {
            // Encode one block into contiguous bytes, preserving the original
            // IEEE bits and checking finiteness before staging it.
            let bytes = &mut encoded_block[..count * FLOAT32_FRAME_BYTES];
            let (encoded, _) = bytes.as_chunks_mut::<FLOAT32_FRAME_BYTES>();
            for (&[left, right], frame) in block[..count].iter().zip(encoded) {
                if !left.is_finite() || !right.is_finite() {
                    return Err(ExportError::Invalid("render produced a non-finite sample"));
                }
                frame[..4].copy_from_slice(&left.to_le_bytes());
                frame[4..].copy_from_slice(&right.to_le_bytes());
            }
            write_all(&mut writer, bytes, "write samples")?;
        } else {
            let sample_bytes = encoding.sample_bytes() as usize;
            let frame_bytes = encoding.frame_bytes() as usize;
            let bytes = &mut encoded_block[..count * frame_bytes];
            for ((frame, at), dst) in block[..count]
                .iter()
                .zip(position..)
                .zip(bytes.chunks_exact_mut(frame_bytes))
            {
                for (channel, sample) in frame.iter().enumerate() {
                    if !sample.is_finite() {
                        return Err(ExportError::Invalid("render produced a non-finite sample"));
                    }
                    let start_byte = channel * sample_bytes;
                    let over = format::encode_sample(
                        encoding,
                        quantiser,
                        *sample,
                        at,
                        channel,
                        &mut dst[start_byte..start_byte + sample_bytes],
                    );
                    clipped += u64::from(over);
                }
            }
            write_all(&mut writer, bytes, "write samples")?;
        }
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
    let mut remaining = frames;
    while remaining > 0 {
        let count = remaining.min(FRAMES_PER_BLOCK as u64) as usize;
        renderer.render_block(&mut block[..count])?;
        for ((frame, dst), at) in block[..count]
            .iter()
            .zip(&mut pcm_block[..count])
            .zip(position..)
        {
            for (channel, &sample) in frame.iter().enumerate() {
                if !sample.is_finite() {
                    return Err(ExportError::Invalid("render produced a non-finite sample"));
                }
                let (pcm, over) =
                    format::quantise_integer_sample(encoding, quantiser, sample, at, channel);
                dst[channel] = pcm;
                clipped += u64::from(over);
            }
        }
        flac.write_stereo_frames(&pcm_block[..count])
            .map_err(map_flac_encode_error)?;
        remaining -= count as u64;
        position = position.wrapping_add(count as u64);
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
