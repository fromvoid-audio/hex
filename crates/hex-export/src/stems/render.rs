//! Render and publish a complete batch through the selected encoder.
use super::*;
use hex_engine::{Frame, OutputCapture};

pub(super) fn render_stems_with_resources_and_hook(
    spec: StemBatchSpec<'_>,
    max_open_files: usize,
    before_publication: impl FnOnce(),
    mut pages: Option<&mut dyn PreparedExportPages>,
    mut foreign: Option<&mut dyn crate::ForeignBounceRenderer>,
) -> Result<ExportReport, ExportError> {
    let StemBatchSpec {
        path,
        revision,
        resources,
        start,
        frames,
        stems,
        format,
        control,
    } = spec;
    let block_frames = if let Some(provider) = foreign.as_deref() {
        if provider.requires_realtime_fallback() {
            return Err(ExportError::Invalid(
                "offline vst3 plugin requires real-time render fallback",
            ));
        }
        let chunk = provider.max_block_frames().min(FRAMES_PER_BLOCK);
        if chunk == 0 || frames == 0 {
            return Err(ExportError::Invalid(
                "invalid foreign export block or range",
            ));
        }
        chunk
    } else {
        FRAMES_PER_BLOCK
    };
    control.claim()?;
    if stems.is_empty()
        || stems.len() > hex_engine::MAX_OUTPUT_CAPTURES
        || stems.iter().any(|stem| stem.name.len() > 4096)
    {
        return Err(ExportError::Invalid("invalid stem selection count"));
    }
    start
        .checked_add(frames)
        .ok_or(ExportError::Invalid("frame range overflows"))?;
    let rate = revision.arrangement().sample_rate();
    let frame_bytes = format.frame_bytes();
    let (bytes, byte_rate) = if format.is_flac() {
        if frames == 0 {
            return Err(ExportError::Invalid(
                "flac export requires at least one frame",
            ));
        }
        if !(8_000..=192_000).contains(&rate) {
            return Err(ExportError::Invalid("invalid sample rate"));
        }
        if frames >= (1_u64 << 36) {
            return Err(ExportError::Invalid("flac exceeds the 36-bit sample limit"));
        }
        (0_u32, 0_u32)
    } else {
        let bytes = frames
            .checked_mul(u64::from(frame_bytes))
            .and_then(|bytes| u32::try_from(bytes).ok())
            .filter(|bytes| *bytes <= u32::MAX - format.riff_overhead())
            .ok_or(ExportError::Invalid("wav exceeds the RIFF size limit"))?;
        let byte_rate = rate
            .checked_mul(frame_bytes)
            .filter(|_| rate > 0)
            .ok_or(ExportError::Invalid("invalid sample rate"))?;
        (bytes, byte_rate)
    };
    if path.file_name().is_none() {
        return Err(ExportError::Invalid(
            "batch destination has no directory name",
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(ExportError::Invalid(
                "stem batch destination already exists",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(ExportError::Io {
                operation: "inspect the stem batch destination",
                source,
            });
        }
    }
    let mut ordered: Vec<_> = stems.iter().collect();
    ordered.sort_unstable_by_key(|stem| match stem.id {
        OutputCaptureId::Track(id) => (0, id.value()),
        OutputCaptureId::Return(id) => (1, id.value()),
    });
    if ordered.windows(2).any(|pair| pair[0].id == pair[1].id) {
        return Err(ExportError::Invalid("invalid stem owner selection"));
    }
    let mut playback = if let Some(provider) = foreign.as_deref_mut() {
        controlled::prepare_runtime_with_foreign(
            controlled::RuntimePrepSpec {
                revision,
                resources,
                start,
                frames,
                control,
            },
            pages.as_deref_mut(),
            provider,
            block_frames,
        )?
    } else {
        controlled::prepare_runtime_with_pages(
            revision,
            resources,
            start,
            frames,
            control,
            pages.as_deref_mut(),
        )?
    };
    let ids: Vec<_> = ordered.iter().map(|stem| stem.id).collect();
    let stem_count = ordered.len();

    let use_pipelined_wav = !format.is_flac()
        && frames >= crate::wav_pipeline::MIN_PIPELINED_WAV_FRAMES
        && stem_count <= crate::wav_pipeline::MAX_PIPELINED_STEMS;
    let stem_render_batch = if use_pipelined_wav && foreign.is_none() && pages.is_none() {
        crate::wav_pipeline::STEM_PIPELINE_CHUNK_FRAMES
    } else {
        block_frames
    };
    let plan = playback
        .output_capture_plan(&ids, stem_render_batch)
        .map_err(|_| ExportError::Invalid("invalid stem owner selection"))?;
    let mut staging = Staging::new(path)?;
    staging.files.reserve_exact(ordered.len());
    let wav_len = format.header_bytes() + u64::from(bytes);
    let mut wave = if foreign.is_none() {
        crate::wave_pool::OfflineWaveExecutor::for_playback(&playback, frames)
    } else {
        None
    };
    let quantisers: Vec<_> = ordered
        .iter()
        .map(|stem| dither::Pcm16Quantiser::stem(stem.id))
        .collect();
    let mut main = vec![[0.0; 2]; stem_render_batch];
    let mut clipped_samples = 0_u64;
    let mut max_flac_bytes = 0_u64;

    let mut render_block = |count: usize, capture: &mut OutputCapture<'_, '_>| {
        crate::bounce::render_capture(
            &mut playback,
            &mut main[..count],
            capture,
            pages.as_deref_mut(),
            foreign.as_deref_mut(),
            wave.as_mut()
                .map(|pool| pool as &mut dyn hex_engine::WaveExecutor),
            control,
        )
    };
    if use_pipelined_wav {
        let mut pool = StemFilePool::new(max_open_files);
        let mut header_bytes = Vec::with_capacity(FLOAT32_WAV_HEADER_BYTES as usize);
        write_header_encoded(&mut header_bytes, rate, bytes, byte_rate, format)?;
        for stem in &ordered {
            control.check()?;
            let filename = filename(stem, format);
            let target = staging.path.join(filename);
            let slot_index = pool
                .stage_slot(&mut staging, target, wav_len)
                .map_err(|source| ExportError::Io {
                    operation: "create a staged stem",
                    source,
                })?;
            pool.write_all_slot(slot_index, &header_bytes)
                .map_err(|source| ExportError::Io {
                    operation: "write a staged stem header",
                    source,
                })?;
        }
        match crate::wav_pipeline::PipelinedStemWavWriter::spawn(pool, format, quantisers.clone()) {
            Ok((mut pipelined, mut chunk)) => {
                let mut chunk_used = 0_usize;
                let mut chunk_start = start;
                let mut remaining = frames;
                while remaining > 0 {
                    control.check()?;
                    let count = remaining
                        .min(stem_render_batch as u64)
                        .min((crate::wav_pipeline::STEM_PIPELINE_CHUNK_FRAMES - chunk_used) as u64)
                        as usize;
                    let count = if count == 0 {
                        chunk = pipelined.submit_and_recycle(chunk, chunk_used, chunk_start)?;
                        chunk_start = chunk_start.wrapping_add(chunk_used as u64);
                        chunk_used = 0;
                        remaining.min(stem_render_batch as u64) as usize
                    } else {
                        count
                    };
                    let mut stack_slices: [&mut [Frame]; crate::wav_pipeline::MAX_PIPELINED_STEMS] =
                        std::array::from_fn(|_| &mut [][..]);
                    for (slot, stem_buf) in stack_slices.iter_mut().zip(
                        chunk.chunks_exact_mut(crate::wav_pipeline::STEM_PIPELINE_CHUNK_FRAMES),
                    ) {
                        *slot = &mut stem_buf[chunk_used..chunk_used + count];
                    }
                    let mut capture = OutputCapture::new(&plan, &mut stack_slices[..stem_count]);
                    render_block(count, &mut capture)?;
                    chunk_used += count;
                    control.advance(count);
                    remaining -= count as u64;
                }
                control.check()?;
                clipped_samples = pipelined.finish(chunk, chunk_used, chunk_start)?;
            }
            Err(mut pool) => {
                // Fallback to synchronous stem WAV writing if thread spawn fails.
                let mut buffers = vec![[[0.0; 2]; FRAMES_PER_BLOCK]; stem_count];
                let frame_bytes = frame_bytes as usize;
                let mut encoded = [0_u8; FRAMES_PER_BLOCK * crate::format::MAX_FRAME_BYTES];
                let mut position = start;
                let mut remaining = frames;
                while remaining > 0 {
                    control.check()?;
                    let count = remaining.min(block_frames as u64) as usize;
                    let mut stack_slices: [&mut [Frame]; crate::wav_pipeline::MAX_PIPELINED_STEMS] =
                        std::array::from_fn(|_| &mut [][..]);
                    for (slot, buffer) in stack_slices.iter_mut().zip(buffers.iter_mut()) {
                        *slot = &mut buffer[..count];
                    }
                    let mut capture = OutputCapture::new(&plan, &mut stack_slices[..stem_count]);
                    render_block(count, &mut capture)?;
                    for (index, quantiser) in quantisers.iter().enumerate() {
                        let output = capture
                            .output(index)
                            .ok_or(ExportError::Invalid("stem capture was not committed"))?;
                        let bytes = &mut encoded[..count * frame_bytes];
                        clipped_samples += crate::format::encode_wav_block(
                            format, *quantiser, output, position, bytes,
                        )?;
                        pool.write_all_slot(index, bytes)
                            .map_err(|source| ExportError::Io {
                                operation: "write staged stem samples",
                                source,
                            })?;
                    }
                    control.advance(count);
                    remaining -= count as u64;
                    position = position.wrapping_add(count as u64);
                }
                for index in 0..stem_count {
                    control.check()?;
                    pool.sync_and_close(index)
                        .map_err(|source| ExportError::Io {
                            operation: "synchronize a staged stem",
                            source,
                        })?;
                }
            }
        }
    } else {
        enum StemWriter {
            Wav(PooledStemWriter),
            Flac(Box<hex_media::FlacStreamWriter<PooledStemWriter>>),
        }
        let file_pool = Rc::new(RefCell::new(StemFilePool::for_batch(
            max_open_files,
            stem_count,
        )));
        let mut writers = Vec::with_capacity(ordered.len());
        for stem in &ordered {
            control.check()?;
            let filename = filename(stem, format);
            let target = staging.path.join(filename);
            let slot_index = file_pool
                .try_borrow_mut()
                .map_err(|_| ExportError::Invalid("stem file pool already borrowed"))?
                .stage_slot(&mut staging, target, wav_len)
                .map_err(|source| ExportError::Io {
                    operation: "create a staged stem",
                    source,
                })?;
            let mut writer = PooledStemWriter {
                pool: Rc::clone(&file_pool),
                index: slot_index,
            };
            if format.is_flac() {
                let flac = Box::new(
                    hex_media::FlacStreamWriter::new(
                        writer,
                        rate,
                        2,
                        format.bits_per_sample(),
                        frames,
                    )
                    .map_err(map_flac_encode_error)?,
                );
                writers.push(StemWriter::Flac(flac));
            } else {
                write_header_encoded(&mut writer, rate, bytes, byte_rate, format)?;
                writers.push(StemWriter::Wav(writer));
            }
        }
        let mut buffers = vec![[[0.0; 2]; FRAMES_PER_BLOCK]; stem_count];
        let frame_bytes = frame_bytes as usize;
        let mut encoded = [0_u8; FRAMES_PER_BLOCK * crate::format::MAX_FRAME_BYTES];
        let mut pcm = [[0_i32; 2]; FRAMES_PER_BLOCK];
        // The capture contract commits just the rendered prefix, so even
        // the final short block can reuse these full-capacity views.
        let mut slices: Vec<_> = buffers
            .iter_mut()
            .map(|buffer| &mut buffer[..block_frames])
            .collect();
        let mut position = start;
        let mut remaining = frames;
        while remaining > 0 {
            control.check()?;
            let count = remaining.min(block_frames as u64) as usize;
            let mut capture = OutputCapture::new(&plan, &mut slices);
            render_block(count, &mut capture)?;
            if format.is_flac() {
                for ((index, writer), quantiser) in writers.iter_mut().enumerate().zip(&quantisers)
                {
                    let output = capture
                        .output(index)
                        .ok_or(ExportError::Invalid("stem capture was not committed"))?;
                    if let StemWriter::Flac(flac_writer) = writer {
                        clipped_samples += crate::format::quantise_integer_block(
                            format,
                            *quantiser,
                            output,
                            position,
                            &mut pcm[..count],
                        )?;
                        flac_writer
                            .write_stereo_frames(&pcm[..count])
                            .map_err(map_flac_encode_error)?;
                    }
                }
            } else {
                let mut pool = file_pool
                    .try_borrow_mut()
                    .map_err(|_| ExportError::Invalid("stem file pool already borrowed"))?;
                for ((index, writer), quantiser) in writers.iter().enumerate().zip(&quantisers) {
                    let output = capture
                        .output(index)
                        .ok_or(ExportError::Invalid("stem capture was not committed"))?;
                    if let StemWriter::Wav(wav_writer) = writer {
                        let bytes = &mut encoded[..count * frame_bytes];
                        clipped_samples += crate::format::encode_wav_block(
                            format, *quantiser, output, position, bytes,
                        )?;
                        pool.write_buffered(wav_writer.index, bytes)
                            .map_err(|source| ExportError::Io {
                                operation: "write staged stem samples",
                                source,
                            })?;
                    }
                }
            }
            control.advance(count);
            remaining -= count as u64;
            position = position.wrapping_add(count as u64);
        }
        for writer in writers {
            control.check()?;
            let pooled = match writer {
                StemWriter::Wav(w) => w,
                StemWriter::Flac(f) => {
                    let (w, bytes_written) = f.finish().map_err(map_flac_encode_error)?;
                    staging.files[w.index].expected_len = bytes_written;
                    max_flac_bytes = max_flac_bytes.max(bytes_written);
                    w
                }
            };
            pooled.sync_and_close().map_err(|source| ExportError::Io {
                operation: "synchronize a staged stem",
                source,
            })?;
        }
    }
    let report_bytes = if format.is_flac() {
        max_flac_bytes
    } else {
        u64::from(bytes)
    };
    #[cfg(unix)]
    sync_directory(&staging.path).map_err(|source| ExportError::Io {
        operation: "synchronize the staged batch directory",
        source,
    })?;
    before_publication();
    if let Some(pages) = pages {
        pages.finish(control)?;
    }
    if let Some(provider) = foreign {
        provider.finish(control)?;
    }
    control.check()?;
    staging.verify().map_err(|source| ExportError::Io {
        operation: "verify the staged stem batch",
        source,
    })?;
    control.begin_publication()?;
    publication::rename_directory_exclusive(&staging.path, path).map_err(|source| {
        ExportError::Io {
            operation: "publish the stem batch without replacement",
            source,
        }
    })?;
    staging.published = true;
    #[cfg(unix)]
    sync_parent_directory(path).map_err(|source| ExportError::PublishedButNotDurable {
        path: path.to_owned(),
        recovery_path: None,
        retained_stage: None,
        operation: "synchronize the stem batch parent",
        source,
    })?;
    Ok(ExportReport {
        path: path.to_owned(),
        sample_rate: rate,
        frames,
        data_bytes: report_bytes,
        // Summed across every stem file in the batch.
        clipped_samples,
        recovery_path: None,
        retained_stage: None,
        applied_gain_linear: AppliedGain::UNITY.linear,
        applied_gain_db: AppliedGain::UNITY.db,
    })
}
