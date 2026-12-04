//! Shared RIFF/WAVE and RF64/BW64 topology validation and sample conversion.
//!
//! Resident import supports mono/stereo at 8–192 kHz: PCM 8/16/24/32-bit,
//! IEEE float 32/64-bit, extensible PCM/float, 8-bit A-law/mu-law and 4-bit
//! Microsoft/IMA ADPCM. Seekable readers support the fixed-frame encodings;
//! ADPCM remains resident-only. RF64/BW64 (>4 GiB WAV with mandatory `ds64`
//! first chunk) uses checked 64-bit sizes for container and payload extents.
//! Unknown metadata chunks (including BWF/INFO/JUNK) are skipped with bounded
//! header work and checked payload/padding extents. Big-endian RIFX and other
//! unsupported encodings are refused explicitly.
//!
//! A legacy producer defect overstates the RIFF container by exactly four bytes.
//! Only that mismatch may use physical EOF as the scan boundary, and only a
//! complete chunk chain terminating there succeeds. Chunk sizes, padding, format
//! and frame validation remain strict; no missing audio bytes are synthesized.
//! Standard RIFF sizes exclude the first eight bytes; see
//! <https://learn.microsoft.com/en-us/windows/win32/xaudio2/resource-interchange-file-format--riff->.
//!
//! Some writers omit the pad byte after an odd-sized final chunk. That is
//! accepted only for the final chunk, only when it ends exactly at physical EOF,
//! and only when the declared RIFF end is that EOF or EOF plus the missing pad.
//!
//! Truncated recordings (a `data` chunk crossing physical EOF while the RIFF
//! size also claims more bytes than exist) and complete `data` chunks ending in a
//! partial frame are never accepted silently: strict scans refuse them with
//! [`ImportError::Truncated`], which reports the readable whole frames. Only an
//! explicit recovery decode keeps those frames, for fixed-frame encodings only.
use crate::{ImportError, WavTruncation};
use hex_engine::Audio;
use std::{
    io::{Cursor, Read, Seek, SeekFrom},
    sync::atomic::AtomicBool,
};

/// Decoded audio with its source sample rate and frame count.
pub(super) type Decoded = (Audio, u32, usize);

const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Format {
    pub(super) encoding: u16,
    pub(super) channels: u16,
    pub(super) sample_rate: u32,
    pub(super) block_align: usize,
    pub(super) bits_per_sample: u16,
    pub(super) samples_per_block: usize,
    pub(super) coefficients: [(i16, i16); 32],
    pub(super) coefficient_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    pub(super) format: Format,
    pub(super) data_offset: u64,
    pub(super) data_bytes: u64,
    pub(super) frames: u64,
}

impl Format {
    pub(super) fn require_fixed_frames(self) -> Result<(), ImportError> {
        if self.samples_per_block != 0 {
            return Err(ImportError::Invalid(
                "adpcm is supported by resident import only",
            ));
        }
        Ok(())
    }

    fn parse(bytes: &[u8]) -> Result<Self, ImportError> {
        if bytes.len() < 16 {
            return Err(ImportError::Invalid(
                "format chunk is shorter than 16 bytes",
            ));
        }
        let mut encoding = read_u16(bytes, 0)?;
        let channels = read_u16(bytes, 2)?;
        let sample_rate = read_u32(bytes, 4)?;
        let byte_rate = read_u32(bytes, 8)?;
        let block_align = usize::from(read_u16(bytes, 12)?);
        let bits_per_sample = read_u16(bytes, 14)?;
        if encoding == 0xfffe {
            if bytes.len() < 40 || read_u16(bytes, 16)? < 22 {
                return Err(ImportError::Invalid("truncated extensible format"));
            }
            let valid_bits = read_u16(bytes, 18)?;
            if valid_bits == 0 || valid_bits > bits_per_sample {
                return Err(ImportError::Invalid("invalid extensible valid bit depth"));
            }
            let mask = read_u32(bytes, 20)?;
            if mask != 0 && !matches!((channels, mask), (1, 1 | 4) | (2, 3)) {
                return Err(ImportError::Invalid("unsupported channel layout"));
            }
            // KSDATAFORMAT_SUBTYPE_PCM / IEEE_FLOAT: validate the entire GUID.
            if bytes[26..40] != [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71] {
                return Err(ImportError::Invalid("unsupported extensible subtype"));
            }
            encoding = read_u16(bytes, 24)?;
            if !matches!(encoding, 1 | 3) || (encoding == 3 && valid_bits != bits_per_sample) {
                return Err(ImportError::Invalid(
                    "unsupported extensible subtype or depth",
                ));
            }
        }
        if !matches!(encoding, 1 | 2 | 3 | 6 | 7 | 17) {
            return Err(ImportError::Invalid("unsupported wav encoding"));
        }
        if channels != 1 && channels != 2 {
            return Err(ImportError::Invalid("only mono and stereo are supported"));
        }
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
            return Err(ImportError::Invalid(
                "sample rate is outside 8 kHz..192 kHz",
            ));
        }
        let mut samples_per_block = 0;
        let mut coefficients = [(0, 0); 32];
        let mut coefficient_count = 0;
        if matches!(encoding, 2 | 17) {
            if bits_per_sample != 4 || bytes.len() < 20 || read_u16(bytes, 16)? < 2 {
                return Err(ImportError::Invalid("invalid adpcm format extension"));
            }
            samples_per_block = usize::from(read_u16(bytes, 18)?);
            let channels = usize::from(channels);
            let header_bytes = channels * if encoding == 2 { 7 } else { 4 };
            if block_align < header_bytes {
                return Err(ImportError::Invalid("adpcm block is shorter than header"));
            }
            let payload = block_align - header_bytes;
            let expected_samples = payload * 2 / channels + if encoding == 2 { 2 } else { 1 };
            if samples_per_block != expected_samples
                || (encoding == 17 && payload % (4 * channels) != 0)
            {
                return Err(ImportError::Invalid("inconsistent adpcm block dimensions"));
            }
            if encoding == 2 {
                coefficient_count = usize::from(read_u16(bytes, 20)?);
                if coefficient_count == 0 || coefficient_count > coefficients.len() {
                    return Err(ImportError::Invalid("unsupported adpcm coefficient count"));
                }
                let required = 22 + 4 * coefficient_count;
                if bytes.len() < required || usize::from(read_u16(bytes, 16)?) < required - 18 {
                    return Err(ImportError::Invalid("truncated adpcm coefficients"));
                }
                for (index, pair) in coefficients[..coefficient_count].iter_mut().enumerate() {
                    *pair = (
                        read_u16(bytes, 22 + index * 4)? as i16,
                        read_u16(bytes, 24 + index * 4)? as i16,
                    );
                }
            }
            if byte_rate == 0 {
                return Err(ImportError::Invalid("zero adpcm byte rate"));
            }
        }
        let supported_depth = match encoding {
            1 => matches!(bits_per_sample, 8 | 16 | 24 | 32),
            3 => matches!(bits_per_sample, 32 | 64),
            6 | 7 => bits_per_sample == 8,
            2 | 17 => bits_per_sample == 4,
            _ => false,
        };
        if !supported_depth {
            return Err(ImportError::Invalid(
                "sample encoding or bit depth is unsupported",
            ));
        }
        let bytes_per_sample = usize::from(bits_per_sample / 8);
        let expected_align = usize::from(channels)
            .checked_mul(bytes_per_sample)
            .ok_or(ImportError::Invalid("block alignment overflow"))?;
        let expected_rate = sample_rate
            .checked_mul(expected_align as u32)
            .ok_or(ImportError::Invalid("byte rate overflow"))?;
        if samples_per_block == 0 && (block_align != expected_align || byte_rate != expected_rate) {
            return Err(ImportError::Invalid(
                "inconsistent byte rate or block alignment",
            ));
        }
        Ok(Self {
            encoding,
            channels,
            sample_rate,
            block_align,
            bits_per_sample,
            samples_per_block,
            coefficients,
            coefficient_count,
        })
    }
}

/// Scans all chunk headers while seeking over payloads. `header_limit` bounds
/// work even for a file containing many tiny chunks. Truncated or partial-frame
/// data is refused with [`ImportError::Truncated`].
pub(super) fn scan<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    header_limit: usize,
) -> Result<Layout, ImportError> {
    match scan_recoverable(reader, file_len, header_limit)? {
        (layout, None) => Ok(layout),
        (_, Some(truncation)) => Err(ImportError::Truncated(truncation)),
    }
}

const MAX_DS64_TABLE_ENTRIES: usize = 1_024;

struct Ds64 {
    riff_size: u64,
    data_size: u64,
    sample_count: u64,
    table: Vec<([u8; 4], u64)>,
}

fn parse_ds64<R: Read>(reader: &mut R, chunk_size: u64) -> Result<Ds64, ImportError> {
    if chunk_size < 28 {
        return Err(ImportError::Invalid("ds64 chunk is shorter than 28 bytes"));
    }
    let mut fixed = [0_u8; 28];
    read_exact_invalid(reader, &mut fixed, "truncated ds64 chunk")?;
    let riff_size = u64::from_le_bytes([
        fixed[0], fixed[1], fixed[2], fixed[3], fixed[4], fixed[5], fixed[6], fixed[7],
    ]);
    let data_size = u64::from_le_bytes([
        fixed[8], fixed[9], fixed[10], fixed[11], fixed[12], fixed[13], fixed[14], fixed[15],
    ]);
    let sample_count = u64::from_le_bytes([
        fixed[16], fixed[17], fixed[18], fixed[19], fixed[20], fixed[21], fixed[22], fixed[23],
    ]);
    let table_len = usize::try_from(u32::from_le_bytes([
        fixed[24], fixed[25], fixed[26], fixed[27],
    ]))
    .map_err(|_| ImportError::Invalid("ds64 table length overflow"))?;
    if table_len > MAX_DS64_TABLE_ENTRIES {
        return Err(ImportError::LimitExceeded("ds64 chunk size table"));
    }
    let needed = 28_u64
        .checked_add((table_len as u64).saturating_mul(12))
        .ok_or(ImportError::Invalid("ds64 table size overflow"))?;
    if needed > chunk_size {
        return Err(ImportError::Invalid("truncated ds64 chunk size table"));
    }
    let mut table = Vec::new();
    table
        .try_reserve_exact(table_len)
        .map_err(|_| ImportError::AllocationFailed)?;
    let mut entries = [[0_u8; 12]; 256];
    for start in (0..table_len).step_by(entries.len()) {
        let count = (table_len - start).min(entries.len());
        let batch = &mut entries[..count];
        read_exact_invalid(
            reader,
            batch.as_flattened_mut(),
            "truncated ds64 chunk size table",
        )?;
        for entry in batch {
            let id = [entry[0], entry[1], entry[2], entry[3]];
            let size = u64::from_le_bytes([
                entry[4], entry[5], entry[6], entry[7], entry[8], entry[9], entry[10], entry[11],
            ]);
            table.push((id, size));
        }
    }
    Ok(Ds64 {
        riff_size,
        data_size,
        sample_count,
        table,
    })
}

/// Like [`scan`], but returns a layout restricted to the readable whole frames
/// of truncated or partial-frame data together with the truncation report.
fn scan_recoverable<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    header_limit: usize,
) -> Result<(Layout, Option<WavTruncation>), ImportError> {
    reader.seek(SeekFrom::Start(0))?;
    let mut container = [0_u8; 12];
    read_exact_invalid(reader, &mut container, "truncated RIFF/WAVE header")?;
    let is_rf64 = match &container[..4] {
        b"RIFF" => false,
        b"RF64" | b"BW64" => true,
        _ => return Err(ImportError::Invalid("missing RIFF/WAVE header")),
    };
    if &container[8..12] != b"WAVE" {
        return Err(ImportError::Invalid("missing RIFF/WAVE header"));
    }
    let header_size32 =
        u32::from_le_bytes([container[4], container[5], container[6], container[7]]);

    let mut cursor = 12_u64;
    let mut header_count = 0_usize;
    let mut ds64: Option<Ds64> = None;

    let declared_riff_end = if is_rf64 {
        // EBU Tech 3306 / ITU-R BS.2088: ds64 MUST be the first chunk after RF64/BW64..WAVE.
        header_count = header_count
            .checked_add(1)
            .ok_or(ImportError::LimitExceeded("chunk headers"))?;
        if header_count > header_limit {
            return Err(ImportError::LimitExceeded("chunk headers"));
        }
        if 20 > file_len {
            return Err(ImportError::Invalid("truncated ds64 chunk header"));
        }
        let mut ds_hdr = [0_u8; 8];
        read_exact_invalid(reader, &mut ds_hdr, "truncated ds64 chunk header")?;
        if &ds_hdr[..4] != b"ds64" {
            return Err(ImportError::Invalid("RF64/BW64 requires ds64 first chunk"));
        }
        let ds_size = u64::from(u32::from_le_bytes([
            ds_hdr[4], ds_hdr[5], ds_hdr[6], ds_hdr[7],
        ]));
        let ds_end = 20_u64
            .checked_add(ds_size)
            .ok_or(ImportError::Invalid("ds64 chunk size overflow"))?;
        if ds_end > file_len {
            return Err(ImportError::Invalid("ds64 chunk exceeds file"));
        }
        let parsed = parse_ds64(reader, ds_size)?;
        let effective_riff_size = if header_size32 == u32::MAX {
            parsed.riff_size
        } else {
            u64::from(header_size32)
        };
        let end = effective_riff_size
            .checked_add(8)
            .ok_or(ImportError::Invalid("RF64 size overflow"))?;
        if end < ds_end {
            return Err(ImportError::Invalid("RF64 boundary precedes ds64 end"));
        }
        cursor = ds_end
            .checked_add(ds_size & 1)
            .ok_or(ImportError::Invalid("ds64 padding overflow"))?;
        ds64 = Some(parsed);
        end
    } else {
        let end = u64::from(header_size32)
            .checked_add(8)
            .ok_or(ImportError::Invalid("RIFF size overflow"))?;
        if end < 12 {
            return Err(ImportError::Invalid("RIFF boundary exceeds input"));
        }
        end
    };

    // Scan no further than physical EOF; any overrun is justified after the scan.
    let riff_end = declared_riff_end.min(file_len);
    let overrun = declared_riff_end - riff_end;

    let mut format_bytes = None;
    let mut data = None;
    let mut fact_frames = None;
    let mut missing_final_pad = false;
    let mut truncated_data = false;
    let mut table_cursor = 0_usize;
    while cursor < riff_end {
        header_count = header_count
            .checked_add(1)
            .ok_or(ImportError::LimitExceeded("chunk headers"))?;
        if header_count > header_limit {
            return Err(ImportError::LimitExceeded("chunk headers"));
        }
        let header_end = cursor
            .checked_add(8)
            .ok_or(ImportError::Invalid("chunk boundary overflow"))?;
        if header_end > riff_end {
            return Err(ImportError::Invalid("truncated chunk header"));
        }
        reader.seek(SeekFrom::Start(cursor))?;
        let mut header = [0_u8; 8];
        read_exact_invalid(reader, &mut header, "truncated chunk header")?;
        if is_rf64 && &header[..4] == b"ds64" {
            return Err(ImportError::Invalid("duplicate ds64 chunk"));
        }
        let raw_chunk_size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let chunk_size = if is_rf64 && raw_chunk_size == u32::MAX {
            let ds = ds64
                .as_ref()
                .ok_or(ImportError::Invalid("missing ds64 chunk"))?;
            if &header[..4] == b"data" {
                ds.data_size
            } else if let Some(idx) = ds.table[table_cursor..]
                .iter()
                .position(|(id, _)| id == &header[..4])
            {
                let size = ds.table[table_cursor + idx].1;
                table_cursor += idx + 1;
                size
            } else {
                return Err(ImportError::Invalid(
                    "missing ds64 size entry for 64-bit chunk",
                ));
            }
        } else {
            u64::from(raw_chunk_size)
        };
        let payload_start = header_end;
        let payload_end = payload_start
            .checked_add(chunk_size)
            .ok_or(ImportError::Invalid("chunk size overflow"))?;
        if payload_end > riff_end {
            // A recording cut short: both the container and its data chunk claim
            // bytes beyond physical EOF. Only data, which is then last, qualifies.
            if overrun > 0 && &header[..4] == b"data" {
                if data.replace((payload_start, chunk_size)).is_some() {
                    return Err(ImportError::Invalid("duplicate data chunk"));
                }
                truncated_data = true;
                break;
            }
            return Err(ImportError::Invalid("chunk exceeds RIFF boundary"));
        }
        if &header[..4] == b"fmt " {
            if format_bytes.is_some() {
                return Err(ImportError::Invalid("duplicate format chunk"));
            }
            if chunk_size < 16 {
                return Err(ImportError::Invalid(
                    "format chunk is shorter than 16 bytes",
                ));
            }
            reader.seek(SeekFrom::Start(payload_start))?;
            // Only the bounded prefix is needed; skip arbitrary trailing metadata.
            let mut fmt = [0_u8; 150];
            let length = chunk_size.min(fmt.len() as u64) as usize;
            read_exact_invalid(reader, &mut fmt[..length], "truncated format chunk")?;
            if chunk_size > 16
                && (chunk_size < 18 || u64::from(read_u16(&fmt[..length], 16)?) + 18 > chunk_size)
            {
                return Err(ImportError::Invalid("truncated format extension"));
            }
            format_bytes = Some(Format::parse(&fmt[..length])?);
        } else if &header[..4] == b"fact" {
            if fact_frames.is_some() || chunk_size < 4 {
                return Err(ImportError::Invalid("invalid or duplicate fact chunk"));
            }
            let mut fact = [0_u8; 4];
            read_exact_invalid(reader, &mut fact, "truncated fact chunk")?;
            let raw_fact = u32::from_le_bytes(fact);
            fact_frames = Some(if is_rf64 && raw_fact == u32::MAX {
                ds64.as_ref()
                    .map_or(u64::from(raw_fact), |ds| ds.sample_count)
            } else {
                u64::from(raw_fact)
            });
        } else if &header[..4] == b"data" && data.replace((payload_start, chunk_size)).is_some() {
            return Err(ImportError::Invalid("duplicate data chunk"));
        }
        let padding = chunk_size & 1;
        cursor = payload_end
            .checked_add(padding)
            .ok_or(ImportError::Invalid("chunk padding overflow"))?;
        if cursor > riff_end {
            // The pad may be absent only after the final chunk at physical EOF,
            // with a RIFF size that either excludes or counts that missing pad.
            if payload_end == file_len && overrun <= 1 {
                missing_final_pad = true;
                break;
            }
            return Err(ImportError::Invalid("missing odd-chunk padding byte"));
        }
    }
    // Legacy producers overstate RIFF by exactly four bytes, and a missing final
    // pad may be counted in the RIFF size. Every other overrun is refused.
    let legacy_four_byte_overrun = !is_rf64 && overrun == 4;
    let missing_pad_overrun = overrun == 1 && missing_final_pad;
    if overrun > 0 && !truncated_data && !legacy_four_byte_overrun && !missing_pad_overrun {
        return Err(ImportError::Invalid("RIFF boundary exceeds input"));
    }

    let format = format_bytes.ok_or(ImportError::Invalid("missing format chunk"))?;
    let (data_offset, declared_data_bytes) =
        data.ok_or(ImportError::Invalid("missing data chunk"))?;
    let present_data_bytes = if truncated_data {
        file_len.saturating_sub(data_offset)
    } else {
        declared_data_bytes
    };
    let block_align = format.block_align as u64;
    let partial_frame_bytes = present_data_bytes % block_align;
    let mut truncation = None;
    if truncated_data || partial_frame_bytes != 0 {
        if format.samples_per_block != 0 {
            return Err(ImportError::Invalid(
                "data chunk is empty or not frame-aligned",
            ));
        }
        let readable_frames = present_data_bytes / block_align;
        if readable_frames == 0 {
            return Err(ImportError::Invalid(
                "truncated data chunk has no complete frames",
            ));
        }
        truncation = Some(WavTruncation {
            readable_frames,
            missing_bytes: declared_data_bytes - present_data_bytes,
            partial_frame_bytes,
        });
    }
    let data_bytes = present_data_bytes - partial_frame_bytes;
    if data_bytes == 0 {
        return Err(ImportError::Invalid(
            "data chunk is empty or not frame-aligned",
        ));
    }
    let mut frames = data_bytes / block_align;
    if format.samples_per_block != 0 {
        frames = frames
            .checked_mul(format.samples_per_block as u64)
            .ok_or(ImportError::Invalid("adpcm frame count overflow"))?;
        if let Some(count) = fact_frames {
            // Only the final block may contain encoder padding.
            if count == 0 || count > frames || frames - count >= format.samples_per_block as u64 {
                return Err(ImportError::Invalid("inconsistent adpcm fact frame count"));
            }
            frames = count;
        }
    }
    Ok((
        Layout {
            format,
            data_offset,
            data_bytes,
            frames,
        },
        truncation,
    ))
}

struct PreparedDecode<'a> {
    layout: Layout,
    truncation: Option<WavTruncation>,
    data: &'a [u8],
    frame_count: usize,
}

/// Decodes a complete resident WAV. Truncated or partial-frame data is refused
/// without allocating the full stereo output buffer.
pub(super) fn decode(
    bytes: &[u8],
    max_frames: usize,
    pcm_frames: usize,
    cancel: &AtomicBool,
) -> Result<(Audio, u32, usize), ImportError> {
    let prepared = prepare_decode(bytes, max_frames, cancel)?;
    decode_prepared(prepared, pcm_frames, cancel)
}

pub(super) fn decode_for_preview(
    bytes: &[u8],
    max_frames: usize,
    output_limit: crate::preview::OutputLimit,
    cancel: &AtomicBool,
) -> Result<crate::PreviewPcm, ImportError> {
    let prepared = prepare_decode(bytes, max_frames, cancel)?;
    let format = prepared.layout.format;
    let refusal = output_limit.refusal(prepared.layout.frames, format.sample_rate);
    if format.samples_per_block != 0
        && let Some(refusal) = refusal
    {
        // scan_recoverable rejects truncated ADPCM. Every complete block must
        // still be valid before its duration can be reused by the browser.
        crate::adpcm::validate_headers(prepared.data, format, || crate::cancelled(cancel))?;
        return Ok(refusal);
    }
    let (audio, _, _) = decode_prepared(prepared, max_frames, cancel)?;
    Ok(refusal.unwrap_or(crate::PreviewPcm::Decoded(audio)))
}

fn decode_prepared(
    prepared: PreparedDecode<'_>,
    pcm_frames: usize,
    cancel: &AtomicBool,
) -> Result<(Audio, u32, usize), ImportError> {
    if let Some(truncation) = prepared.truncation {
        // scan_recoverable already refuses truncated block-compressed (ADPCM) inputs.
        validate_samples(prepared.data, prepared.layout.format, cancel)?;
        return Err(ImportError::Truncated(truncation));
    }
    if prepared.frame_count > pcm_frames {
        return Err(ImportError::LimitExceeded("pcm buffer frames"));
    }
    if prepared.layout.format.samples_per_block != 0 {
        crate::adpcm::decode(
            prepared.data,
            prepared.layout.format,
            prepared.frame_count,
            cancel,
        )
    } else {
        decode_samples(
            prepared.data,
            prepared.layout.format,
            prepared.frame_count,
            cancel,
        )
    }
}

/// Decodes the readable whole frames of a resident WAV and reports truncation.
/// Callers must surface the report; recovery is an explicit user choice.
pub(super) fn decode_recoverable(
    bytes: &[u8],
    max_frames: usize,
    cancel: &AtomicBool,
) -> Result<(Decoded, Option<WavTruncation>), ImportError> {
    let prepared = prepare_decode(bytes, max_frames, cancel)?;
    let decoded = if prepared.layout.format.samples_per_block != 0 {
        crate::adpcm::decode(
            prepared.data,
            prepared.layout.format,
            prepared.frame_count,
            cancel,
        )?
    } else {
        decode_samples(
            prepared.data,
            prepared.layout.format,
            prepared.frame_count,
            cancel,
        )?
    };
    Ok((decoded, prepared.truncation))
}

fn prepare_decode<'a>(
    bytes: &'a [u8],
    max_frames: usize,
    cancel: &AtomicBool,
) -> Result<PreparedDecode<'a>, ImportError> {
    let mut cursor = Cursor::new(bytes);
    let (layout, truncation) = scan_recoverable(
        &mut cursor,
        bytes.len() as u64,
        crate::MAX_RESIDENT_HEADER_COUNT,
    )?;
    let frame_count =
        usize::try_from(layout.frames).map_err(|_| ImportError::LimitExceeded("decoded frames"))?;
    if frame_count > max_frames {
        return Err(ImportError::LimitExceeded("decoded frames"));
    }
    let start = usize::try_from(layout.data_offset)
        .map_err(|_| ImportError::Invalid("data offset exceeds address space"))?;
    let end = start
        .checked_add(
            usize::try_from(layout.data_bytes)
                .map_err(|_| ImportError::Invalid("data size exceeds address space"))?,
        )
        .ok_or(ImportError::Invalid("data range overflow"))?;
    let data = bytes
        .get(start..end)
        .ok_or(ImportError::Invalid("data chunk exceeds input"))?;
    crate::cancelled(cancel)?;
    Ok(PreparedDecode {
        layout,
        truncation,
        data,
        frame_count,
    })
}

/// Validates sample encoding, finiteness, and cooperative cancellation across
/// `data` without allocating a decoded frame buffer.
fn validate_samples(data: &[u8], format: Format, cancel: &AtomicBool) -> Result<(), ImportError> {
    let chunk_bytes = format
        .block_align
        .saturating_mul(crate::CANCEL_CHECK_FRAMES);
    let needs_per_frame_check = !matches!(
        (format.encoding, format.bits_per_sample),
        (1, 8 | 16 | 24 | 32) | (6 | 7, 8)
    );
    for chunk in data.chunks(chunk_bytes.max(1)) {
        crate::cancelled(cancel)?;
        if needs_per_frame_check {
            for frame in chunk.chunks_exact(format.block_align) {
                let decoded = decode_frame(frame, format)?;
                if !decoded[0].is_finite() || !decoded[1].is_finite() {
                    return Err(ImportError::Invalid(
                        "decoded samples are not valid finite audio",
                    ));
                }
            }
        }
    }
    Ok(())
}

const INV_I8_SCALE: f32 = 1.0 / 128.0;
const INV_I16_SCALE: f32 = 1.0 / 32_768.0;
const INV_I24_SCALE: f32 = 1.0 / 8_388_608.0;
const INV_I32_SCALE: f32 = 1.0 / 2_147_483_648.0;

const fn build_alaw_lut() -> [f32; 256] {
    let mut table = [0.0_f32; 256];
    let mut raw = 0_usize;
    while raw < 256 {
        let code = (raw as u8) ^ 0x55;
        let exponent = (code >> 4) & 7;
        let mut magnitude = ((code & 15) as i32) << 4;
        magnitude += if exponent == 0 { 8 } else { 0x108 };
        if exponent > 1 {
            magnitude <<= exponent - 1;
        }
        let signed = if code & 0x80 != 0 {
            magnitude
        } else {
            -magnitude
        };
        table[raw] = (signed as f32) * INV_I16_SCALE;
        raw += 1;
    }
    table
}

const fn build_ulaw_lut() -> [f32; 256] {
    let mut table = [0.0_f32; 256];
    let mut raw = 0_usize;
    while raw < 256 {
        let code = !(raw as u8);
        let magnitude = ((((code & 15) as i32) << 3) + 132) << ((code >> 4) & 7);
        let signed = if code & 0x80 != 0 {
            132 - magnitude
        } else {
            magnitude - 132
        };
        table[raw] = (signed as f32) * INV_I16_SCALE;
        raw += 1;
    }
    table
}

pub(super) const ALAW_LUT: [f32; 256] = build_alaw_lut();
pub(super) const ULAW_LUT: [f32; 256] = build_ulaw_lut();

pub(super) fn decode_samples(
    data: &[u8],
    format: Format,
    frame_count: usize,
    cancel: &AtomicBool,
) -> Result<(Audio, u32, usize), ImportError> {
    crate::media::decode_fixed_frames(
        data,
        format.sample_rate,
        format.block_align,
        frame_count,
        cancel,
        |chunk, out| decode_chunk_into(chunk, format, out),
    )
}

#[inline(always)]
fn sign_extend_24_le(b0: u8, b1: u8, b2: u8) -> i32 {
    let raw = i32::from(b0) | (i32::from(b1) << 8) | (i32::from(b2) << 16);
    (raw << 8) >> 8
}

#[inline(always)]
pub(super) fn f32_non_finite_carry(bits: u32) -> u32 {
    (bits & 0x7f80_0000).wrapping_add(0x0080_0000)
}

#[inline]
pub(super) fn decode_pcm24_le_stereo(bytes: &[u8], out: &mut [[f32; 2]]) {
    for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(3)) {
        *dst = sign_extend_24_le(raw[0], raw[1], raw[2]) as f32 * INV_I24_SCALE;
    }
}

/// Decodes a chunk of complete WAV frames into `out`, dispatching once on
/// `(encoding, bits_per_sample, channels)` for fixed-stride conversion.
pub(super) fn decode_chunk_into(
    bytes: &[u8],
    format: Format,
    out: &mut [[f32; 2]],
) -> Result<(), ImportError> {
    if bytes.len() != out.len().saturating_mul(format.block_align) {
        return Err(ImportError::Invalid("decoded batch byte count mismatch"));
    }
    match (format.encoding, format.bits_per_sample, format.channels) {
        (1, 16, 2) => {
            for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(2)) {
                *dst = i16::from_le_bytes([raw[0], raw[1]]) as f32 * INV_I16_SCALE;
            }
        }
        (1, 16, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(2)) {
                let s = i16::from_le_bytes([raw[0], raw[1]]) as f32 * INV_I16_SCALE;
                *dst = [s, s];
            }
        }
        (1, 24, 2) => decode_pcm24_le_stereo(bytes, out),
        (1, 24, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(3)) {
                let s = sign_extend_24_le(raw[0], raw[1], raw[2]) as f32 * INV_I24_SCALE;
                *dst = [s, s];
            }
        }
        (1, 32, 2) => {
            for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(4)) {
                *dst = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 * INV_I32_SCALE;
            }
        }
        (1, 32, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(4)) {
                let s = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 * INV_I32_SCALE;
                *dst = [s, s];
            }
        }
        (3, 32, 2) => {
            let mut acc = [0_u32; 16];
            let samples = out.as_flattened_mut();
            let mut dst_chunks = samples.chunks_exact_mut(16);
            let mut src_chunks = bytes.chunks_exact(64);
            for (dst, raw) in dst_chunks.by_ref().zip(src_chunks.by_ref()) {
                for i in 0..16 {
                    let o = i * 4;
                    let bits = u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
                    acc[i] |= f32_non_finite_carry(bits);
                    dst[i] = f32::from_bits(bits);
                }
            }
            let mut non_finite = 0_u32;
            for lane in acc {
                non_finite |= lane;
            }
            for (dst, raw) in dst_chunks
                .into_remainder()
                .iter_mut()
                .zip(src_chunks.remainder().chunks_exact(4))
            {
                let bits = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                non_finite |= f32_non_finite_carry(bits);
                *dst = f32::from_bits(bits);
            }
            if (non_finite & 0x8000_0000) != 0 {
                return Err(ImportError::Invalid("float samples must be finite"));
            }
        }
        (3, 32, 1) => {
            let mut non_finite = 0_u32;
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(4)) {
                let bits = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                non_finite |= f32_non_finite_carry(bits);
                let s = f32::from_bits(bits);
                *dst = [s, s];
            }
            if (non_finite & 0x8000_0000) != 0 {
                return Err(ImportError::Invalid("float samples must be finite"));
            }
        }
        (3, 64, 2) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(16)) {
                let l = f64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]) as f32;
                let r = f64::from_le_bytes([
                    raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
                ]) as f32;
                if !l.is_finite() || !r.is_finite() {
                    return Err(ImportError::Invalid("float samples must be finite"));
                }
                *dst = [l, r];
            }
        }
        (3, 64, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(8)) {
                let s = f64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]) as f32;
                if !s.is_finite() {
                    return Err(ImportError::Invalid("float samples must be finite"));
                }
                *dst = [s, s];
            }
        }
        (1, 8, 2) => {
            for (dst, &b) in out.as_flattened_mut().iter_mut().zip(bytes.iter()) {
                *dst = (f32::from(b) - 128.0) * INV_I8_SCALE;
            }
        }
        (1, 8, 1) => {
            for (dst, &b) in out.iter_mut().zip(bytes.iter()) {
                let s = (f32::from(b) - 128.0) * INV_I8_SCALE;
                *dst = [s, s];
            }
        }
        (6, 8, 2) => {
            let mut out_quads = out.chunks_exact_mut(4);
            let mut in_blocks = bytes.chunks_exact(8);
            for (dst, raw) in out_quads.by_ref().zip(in_blocks.by_ref()) {
                dst[0] = [ALAW_LUT[usize::from(raw[0])], ALAW_LUT[usize::from(raw[1])]];
                dst[1] = [ALAW_LUT[usize::from(raw[2])], ALAW_LUT[usize::from(raw[3])]];
                dst[2] = [ALAW_LUT[usize::from(raw[4])], ALAW_LUT[usize::from(raw[5])]];
                dst[3] = [ALAW_LUT[usize::from(raw[6])], ALAW_LUT[usize::from(raw[7])]];
            }
            for (dst, raw) in out_quads
                .into_remainder()
                .iter_mut()
                .zip(in_blocks.remainder().chunks_exact(2))
            {
                *dst = [ALAW_LUT[usize::from(raw[0])], ALAW_LUT[usize::from(raw[1])]];
            }
        }
        (6, 8, 1) => {
            for (dst, &b) in out.iter_mut().zip(bytes.iter()) {
                let s = ALAW_LUT[usize::from(b)];
                *dst = [s, s];
            }
        }
        (7, 8, 2) => {
            let mut out_quads = out.chunks_exact_mut(4);
            let mut in_blocks = bytes.chunks_exact(8);
            for (dst, raw) in out_quads.by_ref().zip(in_blocks.by_ref()) {
                dst[0] = [ULAW_LUT[usize::from(raw[0])], ULAW_LUT[usize::from(raw[1])]];
                dst[1] = [ULAW_LUT[usize::from(raw[2])], ULAW_LUT[usize::from(raw[3])]];
                dst[2] = [ULAW_LUT[usize::from(raw[4])], ULAW_LUT[usize::from(raw[5])]];
                dst[3] = [ULAW_LUT[usize::from(raw[6])], ULAW_LUT[usize::from(raw[7])]];
            }
            for (dst, raw) in out_quads
                .into_remainder()
                .iter_mut()
                .zip(in_blocks.remainder().chunks_exact(2))
            {
                *dst = [ULAW_LUT[usize::from(raw[0])], ULAW_LUT[usize::from(raw[1])]];
            }
        }
        (7, 8, 1) => {
            for (dst, &b) in out.iter_mut().zip(bytes.iter()) {
                let s = ULAW_LUT[usize::from(b)];
                *dst = [s, s];
            }
        }
        _ => {
            return Err(ImportError::Invalid(
                "sample encoding or bit depth is unsupported",
            ));
        }
    }
    Ok(())
}

pub(super) fn decode_frame(frame: &[u8], format: Format) -> Result<[f32; 2], ImportError> {
    let mut out = [[0.0_f32; 2]; 1];
    decode_chunk_into(frame, format, &mut out)?;
    Ok(out[0])
}

fn read_exact_invalid<R: Read>(
    reader: &mut R,
    bytes: &mut [u8],
    reason: &'static str,
) -> Result<(), ImportError> {
    match reader.read_exact(bytes) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            Err(ImportError::Invalid(reason))
        }
        Err(error) => Err(ImportError::Io(error)),
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, ImportError> {
    let end = offset
        .checked_add(2)
        .ok_or(ImportError::Invalid("field offset overflow"))?;
    let slice = bytes
        .get(offset..end)
        .ok_or(ImportError::Invalid("truncated field"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, ImportError> {
    let end = offset
        .checked_add(4)
        .ok_or(ImportError::Invalid("field offset overflow"))?;
    let slice = bytes
        .get(offset..end)
        .ok_or(ImportError::Invalid("truncated field"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(test)]
#[path = "wav_tests.rs"]
mod tests;
