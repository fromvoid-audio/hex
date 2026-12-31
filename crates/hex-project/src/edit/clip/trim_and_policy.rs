//! Audio clip trim, fade, gain, view-resize, looping, and source-phase commands.
use super::geometry::interval_valid;
use crate::edit::{ClipCommand, Command, Created};
use crate::{ClipFade, Invalid, Project, TrimEdge};

impl Project {
    pub(super) fn apply_trim_and_policy_command(
        &mut self,
        command: ClipCommand,
    ) -> Result<Created, Invalid> {
        match command {
            ClipCommand::TrimClipEndBy { clip, frames } => {
                let original = self.clip(clip).ok_or(Invalid("clip no longer exists"))?;
                if original.looping || original.edit.is_some() {
                    let end = original
                        .start
                        .checked_add(original.duration)
                        .ok_or(Invalid("timeline end overflow"))?;
                    let desired = if frames < 0 {
                        end.saturating_sub(frames.unsigned_abs())
                    } else {
                        end.saturating_add(frames as u64)
                    };
                    return self.apply(Command::from(crate::ClipCommand::TrimClipEdge {
                        clip,
                        edge: TrimEdge::Right,
                        frame: desired,
                    }));
                }
                let adjust = |value: u64| {
                    if frames < 0 {
                        value.checked_sub(frames.unsigned_abs())
                    } else {
                        value.checked_add(frames as u64)
                    }
                };
                let duration = adjust(original.duration).ok_or(Invalid("trim length overflow"))?;
                let source_length =
                    adjust(original.source_length).ok_or(Invalid("trim source length overflow"))?;
                self.apply(Command::from(crate::ClipCommand::TrimClip {
                    clip,
                    start: original.start,
                    duration,
                    source_offset: original.source_offset,
                    source_length,
                }))
            }
            ClipCommand::TrimClip {
                clip,
                start,
                duration,
                source_offset,
                source_length,
            } => {
                let original = self.clip(clip).ok_or(Invalid("clip no longer exists"))?;
                let media = self
                    .asset(original.asset)
                    .ok_or(Invalid("media no longer exists"))?;
                interval_valid(start, duration, source_offset, source_length, media)?;
                if original.edit.is_some() {
                    return crate::audio_edit::reset_region(
                        self,
                        clip,
                        start,
                        duration,
                        source_offset,
                        source_length,
                    );
                }
                let old_fade = original.fade;
                let old_source_offset = original.source_offset;
                let old_source_length = original.source_length;
                let fade = old_fade.reanchor_to_corners(duration)?;
                let mut target = original.clone();
                target.start = start;
                target.duration = duration;
                target.source_offset = source_offset;
                target.source_length = source_length;
                if source_offset != old_source_offset || source_length != old_source_length {
                    target.source_phase = 0;
                }
                target.fade = fade;
                crate::clip_group::replace_audio(self, target)
            }
            ClipCommand::TrimClipEdge { clip, edge, frame } => {
                let original = self.clip(clip).ok_or(Invalid("clip no longer exists"))?;
                let asset_frames = self
                    .asset(original.asset)
                    .ok_or(Invalid("media no longer exists"))?
                    .playback_frames;
                let trimmed = original.preview_edge_trim_with_tempo(
                    edge,
                    frame,
                    asset_frames,
                    self.tempo_map(),
                )?;
                crate::clip_group::replace_audio(self, trimmed)
            }
            ClipCommand::TrimClipFadeEdge { clip, edge, frame } => {
                let original = self.clip(clip).ok_or(Invalid("clip no longer exists"))?;
                if !original.active() {
                    return Err(Invalid("fade edits are disabled for muted clips"));
                }
                let asset_frames = self
                    .asset(original.asset)
                    .ok_or(Invalid("media no longer exists"))?
                    .playback_frames;
                let trimmed =
                    original.preview_fade_edge_trim(edge, frame, asset_frames, self.tempo_map())?;
                crate::clip_group::replace_audio(self, trimmed)
            }
            ClipCommand::ResizeAudioClipView { clip, operation } => {
                crate::audio_edit::resize_view(self, clip, operation)
            }
            ClipCommand::SetAudioClipGain { clip, millidb } => {
                let gain = crate::ClipGain::new(millidb)?;
                if self.clip(clip).is_some() {
                    self.clip_mut(clip)?.gain = gain;
                } else {
                    let target = self
                        .session
                        .cells
                        .iter_mut()
                        .find_map(|cell| {
                            if let crate::SessionCellContent::Audio(audio) = &mut cell.content {
                                (audio.id() == clip).then_some(audio)
                            } else {
                                None
                            }
                        })
                        .ok_or(Invalid("audio clip no longer exists"))?;
                    target.body_mut().gain = gain;
                }
                Ok(Created::None)
            }
            ClipCommand::CreateArrangementFades { range } => {
                crate::selection_fades::arrangement(self, &range)
            }
            ClipCommand::CreateAudioEventFades { clip, start, end } => {
                crate::selection_fades::event(self, clip, start, end)
            }
            ClipCommand::SetClipFadeEnvelope { clip, fade } => {
                let target = self
                    .editable_audio_clip(clip)
                    .ok_or(Invalid("clip no longer exists"))?;
                if !target.active() {
                    return Err(Invalid("fade edits are disabled for muted clips"));
                }
                if fade.span() != target.duration || fade.offset() != 0 {
                    return Err(Invalid("edited fade must match the current clip"));
                }
                if target.edit.is_some() {
                    return crate::audio_edit::set_fade_envelope(self, clip, fade);
                }
                self.editable_audio_clip_mut(clip)?.fade = fade;
                Ok(Created::None)
            }
            ClipCommand::SetClipFades {
                clip,
                fade_in,
                fade_out,
            } => {
                let target = self
                    .editable_audio_clip(clip)
                    .ok_or(Invalid("clip no longer exists"))?;
                if !target.active() {
                    return Err(Invalid("fade edits are disabled for muted clips"));
                }
                if target.edit.is_some() {
                    return crate::audio_edit::set_fades(self, clip, fade_in, fade_out);
                }
                let duration = target.duration;
                let fade = ClipFade::new(duration, 0, fade_in, fade_out)?;
                self.editable_audio_clip_mut(clip)?.fade = fade;
                Ok(Created::None)
            }
            ClipCommand::SetClipLooping { clip, looping } => {
                if self
                    .editable_audio_clip(clip)
                    .is_some_and(|clip| clip.edit.is_some())
                {
                    return crate::audio_edit::source_policy(self, clip, Some(looping), None);
                }
                let target = self.editable_audio_clip_mut(clip)?;
                if target.looping != looping {
                    target.looping = looping;
                    if !looping {
                        target.source_phase = 0;
                    }
                }
                Ok(Created::None)
            }
            ClipCommand::SetClipSourcePhase { clip, phase } => {
                if self
                    .editable_audio_clip(clip)
                    .is_some_and(|clip| clip.edit.is_some())
                {
                    return crate::audio_edit::source_policy(self, clip, None, Some(phase));
                }
                let target = self.editable_audio_clip_mut(clip)?;
                if !target.looping {
                    return Err(Invalid("source phase can only be set on a looping clip"));
                }
                if phase >= target.source_length {
                    return Err(Invalid("source phase must be inside the source interval"));
                }
                target.source_phase = phase;
                Ok(Created::None)
            }
            _ => Err(Invalid("not a trim or clip-policy command")),
        }
    }
}
