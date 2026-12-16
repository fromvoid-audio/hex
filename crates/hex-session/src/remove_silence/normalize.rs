//! Measure an isolated playback window on the control worker, before mixer
//! processing. Only the resulting ordinary gain command enters history.
use super::*;
use hex_project::{AudioEventEdit, ClipCommand, ClipFade, ClipGain, Command};
use std::sync::Arc;

impl Session {
    pub(crate) fn normalize_audio(
        &self,
        clip: ClipId,
        event: Option<u64>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Command, SessionError> {
        let project = self.project();
        let mut peak = 0.0_f32;
        let mut observe = |frames: &[[f32; 2]]| {
            for sample in frames.iter().flatten() {
                if !sample.is_finite() {
                    return Err(SessionError::Invalid("cannot normalize non-finite audio"));
                }
                peak = peak.max(sample.abs());
            }
            Ok(())
        };
        if let Some(target) = project.clip(clip) {
            self.ensure_clip_sources_available(project, target)?;
            let mut snapshot = target.retained_snapshot();
            snapshot.active = true;
            snapshot.gain = ClipGain::UNITY;
            if let Some(id) = event {
                // Keep the processing clock and source inventory intact. The event's
                // own fade counts, but its siblings and container envelope do not.
                let neutral = target.with_authored_outer_fade(
                    project.tempo_map(),
                    ClipFade::new(target.duration(), 0, 0, 0)?,
                )?;
                let mut root = neutral.audio_event_root();
                let mut events = target.editable_audio_events()?;
                if !events.events.iter().any(|e| e.id == id) {
                    return Err(SessionError::Invalid("audio event no longer exists"));
                }
                for e in &mut events.events {
                    e.active = e.id == id;
                    if e.active {
                        e.gain = ClipGain::UNITY;
                    }
                }
                Arc::make_mut(&mut root.domain).events = Some(Arc::new(events));
                snapshot.fade = neutral.fade();
                snapshot.edit = Some(root);
            }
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
            // One launch and one loop cover every reachable source sample.
            let (start, end) = target
                .loop_range()
                .map_or((target.source_start(), target.source_end()), |cycle| {
                    (target.source_start().min(cycle.start()), cycle.end())
                });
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
        if peak == 0.0 {
            return Err(SessionError::Invalid("cannot normalize silent audio"));
        }
        // Round toward attenuation to avoid exceeding full scale by a fraction of a millidecibel.
        let millidb = (-20_000.0 * f64::from(peak).log10()).floor() as i32;
        let gain = ClipGain::new(millidb.clamp(ClipGain::MIN_MILLIDB, ClipGain::MAX_MILLIDB))?;
        Ok(Command::from(match event {
            Some(event) => ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetGain { event, gain },
            },
            None => ClipCommand::SetAudioClipGain {
                clip,
                millidb: gain.millidb(),
            },
        }))
    }
}
