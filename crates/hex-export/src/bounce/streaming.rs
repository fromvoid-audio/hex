//! Streaming float32 stereo WAV sink for long arrangement bounces.
//!
//! Writes rendered blocks directly into an exclusive temporary WAV file with a
//! bounded 128 KiB I/O buffer (zero frame-proportional RAM), then truncates any
//! trimmed tail silence, patches the 58-byte IEEE-float WAV header, syncs, and
//! publishes atomically via create-new custody.
use crate::{
    ExportControl, ExportError, ExportFormat, ExportReport, FLOAT32_WAV_HEADER_BYTES,
    FRAMES_PER_BLOCK, IO_BUFFER_BYTES, publication, staging, stale_temporary, write_header_encoded,
};
use hex_engine::Frame;
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

pub(super) struct StreamedFloat32Sink<'a> {
    path: &'a Path,
    sample_rate: u32,
    byte_rate: u32,
    control: &'a ExportControl,
    temporary_path: PathBuf,
    publish_handle: File,
    _ownership: Option<File>,
    writer: Option<BufWriter<File>>,
    frames_written: u64,
    published: bool,
}

impl<'a> StreamedFloat32Sink<'a> {
    pub(super) fn new(
        path: &'a Path,
        sample_rate: u32,
        control: &'a ExportControl,
    ) -> Result<Self, ExportError> {
        if sample_rate == 0 {
            return Err(ExportError::Invalid("sample rate is zero"));
        }
        let byte_rate = sample_rate
            .checked_mul(ExportFormat::Float32.frame_bytes())
            .ok_or(ExportError::Invalid("sample rate is too large"))?;
        let (file, temporary_path) = staging::create_temporary(path)?;
        let publish_handle = file.try_clone().map_err(|source| {
            staging::retained_stage(
                temporary_path.clone(),
                ExportError::Io {
                    operation: "retain a handle to the temporary file",
                    source,
                },
            )
        })?;
        let ownership = stale_temporary::hold(&file);
        let mut writer = BufWriter::with_capacity(IO_BUFFER_BYTES, file);
        let mut sink = Self {
            path,
            sample_rate,
            byte_rate,
            control,
            temporary_path,
            publish_handle,
            _ownership: ownership,
            writer: None,
            frames_written: 0,
            published: false,
        };
        write_header_encoded(
            &mut writer,
            sample_rate,
            0,
            byte_rate,
            ExportFormat::Float32,
        )?;
        sink.writer = Some(writer);
        Ok(sink)
    }

    pub(super) fn len(&self) -> u64 {
        self.frames_written
    }

    pub(super) fn append(&mut self, block: &[Frame]) -> Result<(), ExportError> {
        let Some(writer) = self.writer.as_mut() else {
            return Err(ExportError::Invalid("bounce writer closed"));
        };
        let mut encoded = [0_u8; FRAMES_PER_BLOCK * 8];
        for chunk in block.chunks(FRAMES_PER_BLOCK) {
            let mut offset = 0_usize;
            for &[left, right] in chunk {
                encoded[offset..offset + 4].copy_from_slice(&left.to_le_bytes());
                encoded[offset + 4..offset + 8].copy_from_slice(&right.to_le_bytes());
                offset += 8;
            }
            writer
                .write_all(&encoded[..offset])
                .map_err(|source| ExportError::Io {
                    operation: "write samples",
                    source,
                })?;
        }
        self.frames_written = self
            .frames_written
            .checked_add(block.len() as u64)
            .ok_or(ExportError::Invalid("bounce frame count overflows"))?;
        Ok(())
    }

    pub(super) fn finish_and_publish(
        mut self,
        final_frames: u64,
        fade_out_frames: usize,
    ) -> Result<ExportReport, ExportError> {
        if final_frames == 0 || final_frames > self.frames_written {
            return Err(ExportError::Invalid("bounce samples are incomplete"));
        }
        let data_bytes = final_frames
            .checked_mul(u64::from(ExportFormat::Float32.frame_bytes()))
            .and_then(|bytes| u32::try_from(bytes).ok())
            .filter(|bytes| *bytes <= u32::MAX - ExportFormat::Float32.riff_overhead())
            .ok_or(ExportError::Invalid("wav exceeds the RIFF size limit"))?;
        let expected_len = FLOAT32_WAV_HEADER_BYTES + u64::from(data_bytes);

        let mut writer = self
            .writer
            .take()
            .ok_or(ExportError::Invalid("bounce writer closed"))?;
        writer.flush().map_err(|source| ExportError::Io {
            operation: "flush the temporary wav",
            source,
        })?;
        let mut file = writer.into_inner().map_err(|error| ExportError::Io {
            operation: "flush the temporary wav",
            source: error.into_error(),
        })?;
        if final_frames < self.frames_written {
            file.set_len(expected_len)
                .map_err(|source| ExportError::Io {
                    operation: "truncate the trimmed bounce wav",
                    source,
                })?;
        }
        let fade_count = u64::try_from(fade_out_frames)
            .unwrap_or(u64::MAX)
            .min(final_frames);
        if fade_count > 0 {
            let total = usize::try_from(fade_count)
                .map_err(|_| ExportError::Invalid("bounce fade length overflows"))?;
            let fade_start_frame = final_frames - fade_count;
            let fade_byte_offset = FLOAT32_WAV_HEADER_BYTES
                .checked_add(
                    fade_start_frame
                        .checked_mul(u64::from(ExportFormat::Float32.frame_bytes()))
                        .ok_or(ExportError::Invalid("bounce fade offset overflows"))?,
                )
                .ok_or(ExportError::Invalid("bounce fade offset overflows"))?;
            let denom = total as f32;
            let mut processed = 0_usize;
            let mut buf = [0_u8; FRAMES_PER_BLOCK * 8];
            while processed < total {
                let chunk_frames = (total - processed).min(FRAMES_PER_BLOCK);
                let byte_len = chunk_frames * 8;
                let chunk_offset = fade_byte_offset + (processed as u64) * 8;
                file.seek(SeekFrom::Start(chunk_offset))
                    .map_err(|source| ExportError::Io {
                        operation: "seek for bounce tail de-click fade",
                        source,
                    })?;
                file.read_exact(&mut buf[..byte_len])
                    .map_err(|source| ExportError::Io {
                        operation: "read bounce tail for de-click fade",
                        source,
                    })?;
                for i in 0..chunk_frames {
                    let gain = (total - 1 - (processed + i)) as f32 / denom;
                    let off = i * 8;
                    let left =
                        f32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
                            * gain;
                    let right = f32::from_le_bytes([
                        buf[off + 4],
                        buf[off + 5],
                        buf[off + 6],
                        buf[off + 7],
                    ]) * gain;
                    buf[off..off + 4].copy_from_slice(&left.to_le_bytes());
                    buf[off + 4..off + 8].copy_from_slice(&right.to_le_bytes());
                }
                file.seek(SeekFrom::Start(chunk_offset))
                    .map_err(|source| ExportError::Io {
                        operation: "seek to write bounce tail de-click fade",
                        source,
                    })?;
                file.write_all(&buf[..byte_len])
                    .map_err(|source| ExportError::Io {
                        operation: "write bounce tail de-click fade",
                        source,
                    })?;
                processed += chunk_frames;
            }
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|source| ExportError::Io {
                operation: "rewind the temporary wav header",
                source,
            })?;
        write_header_encoded(
            &mut file,
            self.sample_rate,
            data_bytes,
            self.byte_rate,
            ExportFormat::Float32,
        )?;
        file.sync_all().map_err(|source| ExportError::Io {
            operation: "synchronize the temporary wav",
            source,
        })?;
        drop(file);

        let inspect_render = |handle: &File| {
            handle.metadata().map_err(|source| ExportError::Io {
                operation: "inspect the completed render",
                source,
            })
        };
        let rendered = inspect_render(&self.publish_handle)?;
        if rendered.len() != expected_len {
            return Err(ExportError::Invalid("rendered file length changed"));
        }
        self.control.check()?;
        let current = inspect_render(&self.publish_handle)?;
        if current.len() != expected_len {
            return Err(ExportError::Invalid("rendered file length changed"));
        }
        if current.modified().ok() != rendered.modified().ok()
            || (!publication::unchanged_metadata(&rendered, &current)
                && fs::symlink_metadata(&self.temporary_path)
                    .is_ok_and(|m| publication::unchanged_metadata(&current, &m)))
        {
            return Err(ExportError::Invalid("rendered file changed"));
        }

        let published = match publication::publish_new_from_file(
            &mut self.publish_handle,
            &self.temporary_path,
            self.path,
        ) {
            Ok(published) => published,
            Err(error) => {
                let cause = match error {
                    publication::NewPublicationError::BeforeCopy(source) => ExportError::Io {
                        operation: "publish the wav without replacing the destination",
                        source,
                    },
                    publication::NewPublicationError::IncompleteCopy(source) => {
                        ExportError::IncompleteDestination {
                            path: self.path.to_owned(),
                            source,
                        }
                    }
                };
                self.published = true; // Retain stage for inspection per publication contract.
                return Err(staging::retained_stage(self.temporary_path.clone(), cause));
            }
        };
        self.published = true;
        let retained_stage = published
            .staging_remains()
            .then(|| self.temporary_path.clone());
        #[cfg(unix)]
        let sync_error = staging::sync_parent_directory(self.path).err();
        #[cfg(not(unix))]
        let sync_error: Option<std::io::Error> = None;
        if let Some(source) = sync_error {
            return Err(ExportError::PublishedButNotDurable {
                path: self.path.to_path_buf(),
                recovery_path: None,
                retained_stage,
                operation: "synchronize the destination directory",
                source,
            });
        }
        Ok(ExportReport {
            path: self.path.to_path_buf(),
            sample_rate: self.sample_rate,
            frames: final_frames,
            data_bytes: u64::from(data_bytes),
            clipped_samples: 0,
            recovery_path: None,
            retained_stage,
            applied_gain_linear: 1.0,
            applied_gain_db: 0.0,
        })
    }
}

impl Drop for StreamedFloat32Sink<'_> {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        // Release buffered writer before checking metadata and cleaning up our
        // own exclusively created staging file on cancellation or render error.
        let _ = self.writer.take();
        if let (Ok(owned), Ok(current)) = (
            self.publish_handle.metadata(),
            fs::symlink_metadata(&self.temporary_path),
        ) && publication::unchanged_metadata(&owned, &current)
        {
            let _ = fs::remove_file(&self.temporary_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounce::{RenderInputs, render_arrangement_bounce_partitioned_with_threshold};
    use hex_devices::SineTable;
    use hex_engine::{Audio, PreparedRevision};
    use hex_project::{Command, Created, Editor, Project};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    #[test]
    fn streamed_bounce_matches_in_memory_wav_bytes_and_truncates_tail_cleanly() {
        let dir = crate::test_temp::TempDir::new("hex-streamed-bounce");
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Imported { asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "tone".into(),
                    path: "tone.wav".into(),
                    source_sample_rate: 48_000,
                    source_frames: 512,
                    playback_frames: 512,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("import");
        };
        let pcm: Vec<_> = (0..512)
            .map(|i| [(i as f32 / 512.0) - 0.5, 0.25 - (i as f32 / 1024.0)])
            .collect();
        let revision = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::from([(asset, Audio::new(48_000, pcm).unwrap())]),
                Arc::new(SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mem_path = dir.join("mem.wav");
        let stream_path = dir.join("stream.wav");
        let mem = render_arrangement_bounce_partitioned_with_threshold(
            crate::BounceSpec {
                path: &mem_path,
                revision: Arc::clone(&revision),
                resources: None,
                start: 0,
                frames: 512,
                include_tails: true,
                control: &ExportControl::default(),
            },
            RenderInputs {
                pages: None,
                foreign: None,
            },
            FRAMES_PER_BLOCK,
            u64::MAX,
        )
        .unwrap();
        let streamed = render_arrangement_bounce_partitioned_with_threshold(
            crate::BounceSpec {
                path: &stream_path,
                revision,
                resources: None,
                start: 0,
                frames: 512,
                include_tails: true,
                control: &ExportControl::default(),
            },
            RenderInputs {
                pages: None,
                foreign: None,
            },
            FRAMES_PER_BLOCK,
            0,
        )
        .unwrap();
        assert_eq!(mem.frames, streamed.frames);
        assert_eq!(mem.data_bytes, streamed.data_bytes);
        assert_eq!(
            fs::read(&mem_path).unwrap(),
            fs::read(&stream_path).unwrap()
        );

        // Dropping an unpublished streaming sink removes its staging file cleanly.
        let cancelled = dir.join("cancelled.wav");
        {
            let control = ExportControl::default();
            let mut sink = StreamedFloat32Sink::new(&cancelled, 48_000, &control).unwrap();
            sink.append(&[[0.5, -0.5]; 64]).unwrap();
        }
        assert!(!cancelled.exists());
        let entries: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 2, "no temporary staging file should remain");
    }

    #[test]
    fn bounce_tail_declick_fade_matches_between_in_memory_and_streamed_sinks() {
        let dir = crate::test_temp::TempDir::new("hex-bounce-tail-declick");
        let control = ExportControl::default();
        let selected = 128_u64;
        let tail = 96_u64;
        let total = selected + tail;
        let fade_out = 64_usize;

        let body_frames = [[0.5_f32, -0.25_f32]; 128];
        let tail_frames = [[0.75_f32, -0.5_f32]; 96];

        let mem_path = dir.join("mem-faded.wav");
        let mut samples = crate::bounce::buffered::Samples::new(selected, total, &control).unwrap();
        samples.append(&body_frames).unwrap();
        samples.append(&tail_frames).unwrap();
        samples.truncate(total as usize);
        samples.fade_out_tail(fade_out);
        let mem_report = crate::publish_encoded(
            &mem_path,
            48_000,
            0,
            total,
            &crate::Publication::CreateNew,
            ExportFormat::Float32,
            || Ok(samples),
        )
        .unwrap();

        let stream_path = dir.join("stream-faded.wav");
        let mut sink = StreamedFloat32Sink::new(&stream_path, 48_000, &control).unwrap();
        sink.append(&body_frames).unwrap();
        sink.append(&tail_frames).unwrap();
        let stream_report = sink.finish_and_publish(total, fade_out).unwrap();

        assert_eq!(mem_report.frames, total);
        assert_eq!(stream_report.frames, total);
        let mem_bytes = fs::read(&mem_path).unwrap();
        let stream_bytes = fs::read(&stream_path).unwrap();
        assert_eq!(
            mem_bytes, stream_bytes,
            "in-memory and streamed tail de-click fade must produce bit-identical WAV bytes"
        );

        // Decode float32 samples directly from the WAV data payload (after 44-byte header).
        let payload = &stream_bytes[FLOAT32_WAV_HEADER_BYTES as usize..];
        let frame_at = |i: usize| -> [f32; 2] {
            let off = i * 8;
            [
                f32::from_le_bytes(payload[off..off + 4].try_into().unwrap()),
                f32::from_le_bytes(payload[off + 4..off + 8].try_into().unwrap()),
            ]
        };
        // Selected span [0..selected) and pre-fade tail are untouched.
        assert_eq!(frame_at(0), [0.5, -0.25]);
        assert_eq!(frame_at(selected as usize - 1), [0.5, -0.25]);
        assert_eq!(frame_at(selected as usize), [0.75, -0.5]);
        assert_eq!(frame_at(total as usize - fade_out - 1), [0.75, -0.5]);
        // Last frame fades cleanly to exact 0.0 (no step discontinuity at cutoff).
        assert_eq!(frame_at(total as usize - 1), [0.0, 0.0]);
        assert!(frame_at(total as usize - fade_out)[0] < 0.75);
        assert!(frame_at(total as usize - fade_out)[0] > 0.70);
    }
}
