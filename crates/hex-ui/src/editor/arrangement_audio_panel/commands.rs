//! Command mapping, formatting, step sizing, and freshness validation for Arrangement audio Clip View.

use super::{ClipWindow, Field};
use crate::editor::EditorView;
use hex_project::Command;

pub(super) fn format_frame_time(frames: i128, sample_rate: u32) -> String {
    let rate = u128::from(sample_rate.max(1));
    let millis = frames.unsigned_abs().saturating_mul(1_000) / rate;
    let sign = if frames < 0 { "-" } else { "" };
    format!("{frames} · {sign}{}.{:03}s", millis / 1_000, millis % 1_000)
}

pub(super) fn frame_step(sample_rate: u32, fine: bool) -> u64 {
    if fine {
        1
    } else {
        u64::from((sample_rate / 1_000).max(1))
    }
}

pub(super) fn command_for(
    window: ClipWindow,
    field: Field,
    direction: i8,
    step: u64,
) -> Option<Command> {
    let shifted = |value: u64| {
        if direction < 0 {
            value.checked_sub(step)
        } else if direction > 0 {
            value.checked_add(step)
        } else {
            None
        }
    };
    match field {
        Field::Position => shifted(window.position).map(|start| {
            Command::from(hex_project::ClipCommand::MoveClip {
                clip: window.clip,
                track: window.track,
                start,
            })
        }),
        Field::Length => shifted(window.length)
            .filter(|length| *length > 0)
            .and_then(|duration| {
                if window.placement_mode.is_some() {
                    Some(Command::from(
                        hex_project::ClipCommand::ResizeAudioClipView {
                            clip: window.clip,
                            operation: hex_project::AudioViewResizeOperation::OuterEnd {
                                project_frame: window.position.checked_add(duration)?,
                            },
                        },
                    ))
                } else {
                    Some(Command::from(hex_project::ClipCommand::TrimClip {
                        clip: window.clip,
                        start: window.position,
                        duration,
                        source_offset: window.source_start,
                        source_length: window.source_length,
                    }))
                }
            }),
        Field::SourceStart => {
            let end = window.source_end;
            let start = if direction < 0 {
                window.source_start.checked_sub(step)?
            } else if direction > 0 {
                window
                    .source_start
                    .checked_add(step)?
                    .min(end.saturating_sub(1))
            } else {
                return None;
            };
            if start >= end {
                return None;
            }
            Some(Command::from(hex_project::ClipCommand::TrimClip {
                clip: window.clip,
                start: window.position,
                duration: window.length,
                source_offset: start,
                source_length: end - start,
            }))
        }
        Field::SourceEnd => {
            let end = if direction < 0 {
                window
                    .source_end
                    .checked_sub(step)?
                    .max(window.source_start + 1)
            } else if direction > 0 {
                window
                    .source_end
                    .checked_add(step)?
                    .min(window.asset_frames)
            } else {
                return None;
            };
            if end <= window.source_start {
                return None;
            }
            Some(Command::from(hex_project::ClipCommand::TrimClip {
                clip: window.clip,
                start: window.position,
                duration: window.length,
                source_offset: window.source_start,
                source_length: end - window.source_start,
            }))
        }
        Field::PlayStart if window.source_looping => shifted(window.source_phase)
            .filter(|phase| *phase < window.source_length)
            .map(|phase| {
                Command::from(hex_project::ClipCommand::SetClipSourcePhase {
                    clip: window.clip,
                    phase,
                })
            }),
        Field::PlayStart => {
            let start = shifted(window.source_start)?;
            if start >= window.source_end {
                return None;
            }
            Some(Command::from(hex_project::ClipCommand::TrimClip {
                clip: window.clip,
                start: window.position,
                duration: window.length,
                source_offset: start,
                source_length: window.source_end - start,
            }))
        }
        Field::Gain => {
            let delta = i32::try_from(step)
                .ok()?
                .checked_mul(i32::from(direction))?;
            let millidb = window.gain.millidb().checked_add(delta)?;
            hex_project::ClipGain::new(millidb).ok()?;
            Some(Command::from(hex_project::ClipCommand::SetAudioClipGain {
                clip: window.clip,
                millidb,
            }))
        }
        Field::Pitch => None, // Signed pitch uses its musical-command owner.
        Field::Looping => Some(Command::from(hex_project::ClipCommand::SetClipLooping {
            clip: window.clip,
            looping: !window.looping(),
        })),
    }
}

pub(super) fn clip_window_is_current(view: &EditorView, captured: ClipWindow) -> bool {
    if view.project_generation != captured.generation
        || view.processing_event(captured.clip) != captured.event
        || view
            .detail_audio_clip_data()
            .is_none_or(|(track, clip, ..)| track != captured.track || clip != captured.clip)
    {
        return false;
    }
    view.state.as_ref().is_some_and(|state| {
        state.revision == captured.revision
            && state
                .project
                .editable_audio_clip(captured.clip)
                .is_some_and(|clip| {
                    clip.asset() == captured.asset
                        && clip.start() == captured.position
                        && clip.duration() == captured.length
                        && clip.source_offset() == captured.source_start
                        && clip.source_length() == captured.source_length
                        && clip.gain() == captured.gain
                        && (captured.event.is_some()
                            || clip.audio_edit().map_or(0, |e| e.domain.pitch_cents)
                                == captured.pitch_cents)
                        && clip.looping() == captured.source_looping
                        && clip
                            .audio_edit()
                            .and_then(|edit| edit.placement)
                            .map(|p| p.mode)
                            == captured.placement_mode
                        && clip.source_phase() == captured.source_phase
                })
            && state
                .project
                .asset(captured.asset)
                .is_some_and(|asset| asset.playback_frames() == captured.asset_frames)
    })
}
