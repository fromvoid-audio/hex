//! Control-side normalization. Keep one bounded block in memory even when
//! the source is streamed. Only the private scratch stream sees both passes.
use super::*;
use hex_project::{ClipGain, NormalizeTarget};
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;

impl Session {
    pub(crate) fn write_normalized_sample(
        &self,
        target: NormalizeTarget,
        path: &Path,
        cancelled: &impl Fn() -> bool,
    ) -> Result<u64, String> {
        if cancelled() {
            return Err("normalize cancelled".into());
        }
        let scratch = tempfile::tempfile_in(path.parent().ok_or("missing normalize folder")?)
            .map_err(|e| format!("could not stage normalized audio: {e}"))?;
        let mut staging = BufWriter::new(scratch);
        let mut peak = 0.0_f32;
        let mut count = 0_u64;
        self.scan_normalization_source(target, cancelled, |frames| {
            for sample in frames.iter().flatten() {
                if !sample.is_finite() {
                    return Err(SessionError::Invalid("cannot normalize non-finite audio"));
                }
                peak = peak.max(sample.abs());
                staging.write_all(&sample.to_le_bytes()).map_err(|e| {
                    SessionError::NativeAudio(format!("could not stage normalized audio: {e}"))
                })?;
            }
            count = count
                .checked_add(frames.len() as u64)
                .ok_or(SessionError::Invalid("normalized sample is too long"))?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        if peak == 0.0 {
            return Err("cannot normalize silent audio".into());
        }
        let mut scratch = staging
            .into_inner()
            .map_err(|e| format!("could not flush normalized audio: {e}"))?;
        scratch.rewind().map_err(|e| e.to_string())?;
        let mut input = BufReader::new(scratch);
        hex_export::write_float_bounce_wav_new(
            path,
            self.project().sample_rate(),
            count,
            &self.shutdown,
            |output| {
                if cancelled() {
                    return Err(hex_export::ExportError::Cancelled);
                }
                for sample in output.iter_mut().flatten() {
                    let mut bytes = [0; 4];
                    input
                        .read_exact(&mut bytes)
                        .map_err(|source| hex_export::ExportError::Io {
                            operation: "read normalization scratch",
                            source,
                        })?;
                    // Divide directly. A reciprocal can overflow for very quiet sources.
                    *sample = f32::from_le_bytes(bytes) / peak;
                }
                Ok(())
            },
        )
        .map_err(|e| e.to_string())?;
        Ok(count)
    }

    fn scan_normalization_source(
        &self,
        NormalizeTarget { clip, event }: NormalizeTarget,
        mut cancelled: impl FnMut() -> bool,
        mut observe: impl FnMut(&[[f32; 2]]) -> Result<(), SessionError>,
    ) -> Result<(), SessionError> {
        let project = self.project();
        if let Some(parent) = project.clip(clip) {
            let isolated_event = event
                .map(|id| project.isolated_normalization_event(clip, id))
                .transpose()?;
            let target = isolated_event.as_ref().unwrap_or(parent);
            self.ensure_clip_sources_available(project, target)?;
            let mut snapshot = target.retained_snapshot();
            snapshot.active = true;
            snapshot.gain = ClipGain::UNITY;
            let isolated = isolated_single_clip_project(project, target, snapshot)?;
            self.scan_isolated_clip(
                &isolated,
                target.start(),
                0..target.duration(),
                &self.media_bank(),
                observe,
                &mut cancelled,
            )?;
        } else {
            let target = project
                .session_audio_clip(clip)
                .filter(|_| event.is_none())
                .ok_or(SessionError::Invalid("audio clip no longer exists"))?;
            let std::ops::Range { start, end } = target.normalization_window();
            let asset = target.asset();
            if project.asset_offline(asset) {
                return Err(SessionError::Invalid("audio source is offline"));
            }
            if let Some(audio) = self.audio(asset) {
                let start = usize::try_from(start)
                    .map_err(|_| SessionError::Invalid("audio window start overflow"))?;
                let end = usize::try_from(end)
                    .map_err(|_| SessionError::Invalid("audio window end overflow"))?;
                let frames = audio
                    .frames()
                    .get(start..end)
                    .ok_or(SessionError::Invalid("audio source window unavailable"))?;
                for chunk in frames.chunks(SCAN_CHUNK_FRAMES) {
                    if cancelled() {
                        return Err(SessionError::Invalid("normalize cancelled"));
                    }
                    observe(chunk)?;
                }
            } else {
                self.verified_sources
                    .get(&asset)
                    .ok_or(SessionError::Invalid("audio source unavailable"))?
                    .for_each_playback_chunk(start, end, &mut cancelled, &mut observe)?;
            }
        }
        Ok(())
    }
}
