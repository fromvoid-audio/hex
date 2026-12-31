//! Pure typed-command construction for musical audio controls.
use hex_project::{
    BeatTime, BeatsPreserve, BeatsTail, ClipId, Command, SourceGainPoint, WarpMarker, WarpMode,
};
#[derive(Clone, Copy)]
pub(super) enum Action {
    Pitch(i16),
    Warp,
    SelectMode(u8),
    Grain(i16),
    Fluctuation(i8),
    Seed,
    Preserve,
    SelectTail(BeatsTail),
    Decay(i8),
    Formants(i8),
    Resolution(i16),
    MarkerAdd,
    MarkerRemove(usize),
    EnvelopeAdd,
    EnvelopeRemove(usize),
    Page(i8),
}
pub(super) fn mode_name(mode: WarpMode) -> &'static str {
    match mode {
        WarpMode::RePitch => "re-pitch",
        WarpMode::Beats { .. } => "beats",
        WarpMode::Tones { .. } => "tones",
        WarpMode::Texture { .. } => "texture",
        WarpMode::Complex => "complex",
        WarpMode::ComplexPro { .. } => "complex+",
    }
}
pub(super) fn modes() -> [WarpMode; 6] {
    [
        WarpMode::Beats {
            preserve: BeatsPreserve::Transients,
            tail: BeatsTail::Forward,
            decay: 100,
        },
        WarpMode::RePitch,
        WarpMode::Tones { grain_ms: 40 },
        WarpMode::Texture {
            grain_ms: 40,
            fluctuation: 25,
            seed: 1,
        },
        WarpMode::Complex,
        WarpMode::ComplexPro {
            formants: 100,
            envelope: 128,
        },
    ]
}
pub(super) fn command(
    project: &hex_project::Project,
    id: ClipId,
    action: Action,
) -> Result<Command, hex_project::Invalid> {
    use hex_project::Invalid;
    let clip = project
        .editable_audio_clip(id)
        .ok_or(Invalid("audio clip no longer exists"))?;
    let domain = clip.audio_edit().map(|e| e.domain.as_ref());
    match action {
        Action::Pitch(delta) => {
            return Ok(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
                clip: id,
                cents: domain
                    .map_or(0, |d| d.pitch_cents)
                    .saturating_add(delta)
                    .clamp(-4_800, 4_800),
            }));
        }
        Action::Warp => {
            return Ok(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                clip: id,
                settings: if domain.is_some_and(|d| d.warp_enabled) {
                    None
                } else {
                    Some(project.audio_warp_settings_for_enable(id)?)
                },
            }));
        }
        Action::EnvelopeAdd | Action::EnvelopeRemove(..) => {
            let mut points = domain.map_or_else(Vec::new, |d| d.source_gain.clone());
            let frames = super::super::clip_automation::gain_frames(project, clip)
                .ok_or(Invalid("audio asset missing"))?;
            match action {
                Action::EnvelopeAdd => {
                    if points.len() >= hex_project::MAX_AUDIO_POINTS {
                        return Err(Invalid("source envelope is limited to 1024 points"));
                    }
                    if points.is_empty() {
                        points = vec![
                            SourceGainPoint {
                                frame: 0,
                                gain_q16: 65_536,
                            },
                            SourceGainPoint {
                                frame: frames,
                                gain_q16: 65_536,
                            },
                        ];
                    } else if points.len() == 1 {
                        let frame = if points[0].frame == 0 { frames } else { 0 };
                        points.push(SourceGainPoint {
                            frame,
                            gain_q16: 65_536,
                        });
                        points.sort_unstable_by_key(|point| point.frame);
                    } else {
                        let pair = points
                            .windows(2)
                            .max_by_key(|p| p[1].frame - p[0].frame)
                            .ok_or(Invalid("add a second envelope endpoint first"))?;
                        let frame = pair[0].frame + (pair[1].frame - pair[0].frame) / 2;
                        if frame == pair[0].frame {
                            return Err(Invalid("no space between source gain points"));
                        }
                        points.push(SourceGainPoint {
                            frame,
                            gain_q16: (pair[0].gain_q16 / 2) + (pair[1].gain_q16 / 2),
                        });
                        points.sort_unstable_by_key(|p| p.frame);
                    }
                }
                Action::EnvelopeRemove(index) => {
                    if index >= points.len() {
                        return Err(Invalid("source gain point missing"));
                    }
                    points.remove(index);
                }
                _ => {}
            }
            return Ok(Command::from(
                hex_project::ClipCommand::SetAudioClipSourceGain { clip: id, points },
            ));
        }
        _ => {}
    }
    let mut settings = domain
        .and_then(|d| d.warp.as_ref())
        .ok_or(Invalid("enable warp to edit its mode or markers"))?
        .clone();
    match action {
        Action::MarkerAdd => {
            if settings.markers.len() >= hex_project::MAX_AUDIO_POINTS {
                return Err(Invalid("warp is limited to 1024 markers"));
            }
            let pair = settings
                .markers
                .windows(2)
                .max_by_key(|p| p[1].source_frame - p[0].source_frame)
                .ok_or(Invalid("warp endpoints missing"))?;
            let marker = WarpMarker {
                source_frame: pair[0].source_frame
                    + (pair[1].source_frame - pair[0].source_frame) / 2,
                beat: BeatTime::from_raw(
                    pair[0].beat.raw() + (pair[1].beat.raw() - pair[0].beat.raw()) / 2,
                ),
            };
            settings.markers.push(marker);
            settings.markers.sort_unstable_by_key(|m| m.source_frame);
        }
        Action::MarkerRemove(index) => {
            if index == 0 || index + 1 >= settings.markers.len() {
                return Err(Invalid("warp endpoints cannot be removed"));
            }
            settings.markers.remove(index);
        }
        _ => edit_mode(&mut settings.mode, action)?,
    }
    Ok(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
        clip: id,
        settings: Some(settings),
    }))
}

/// Every control declares its group semantics here; source indices are local.
/// No wildcard: adding an action requires choosing its selection behavior.
pub(super) fn selection_command(
    project: &hex_project::Project,
    id: ClipId,
    action: Action,
) -> Result<Command, hex_project::Invalid> {
    use hex_project::{ClipEdit, WarpAdjustment};
    let edit = match action {
        Action::Pitch(cents) => ClipEdit::PitchBy { cents },
        Action::Warp => ClipEdit::WarpEnabled {
            enabled: project
                .editable_audio_clip(id)
                .ok_or(hex_project::Invalid("audio clip no longer exists"))?
                .audio_edit()
                .is_none_or(|edit| !edit.domain.warp_enabled),
        },
        Action::SelectMode(index) => ClipEdit::WarpMode {
            mode: *modes()
                .get(usize::from(index))
                .ok_or(hex_project::Invalid("warp algorithm missing"))?,
        },
        Action::Grain(delta) => ClipEdit::WarpAdjust {
            adjustment: WarpAdjustment::Grain(delta),
        },
        Action::Fluctuation(delta) => ClipEdit::WarpAdjust {
            adjustment: WarpAdjustment::Fluctuation(delta),
        },
        Action::Seed => ClipEdit::WarpAdjust {
            adjustment: WarpAdjustment::Seed,
        },
        Action::Preserve => ClipEdit::WarpAdjust {
            adjustment: WarpAdjustment::Preserve,
        },
        Action::SelectTail(tail) => ClipEdit::WarpAdjust {
            adjustment: WarpAdjustment::Tail(tail),
        },
        Action::Decay(delta) => ClipEdit::WarpAdjust {
            adjustment: WarpAdjustment::Decay(delta),
        },
        Action::Formants(delta) => ClipEdit::WarpAdjust {
            adjustment: WarpAdjustment::Formants(delta),
        },
        Action::Resolution(delta) => ClipEdit::WarpAdjust {
            adjustment: WarpAdjustment::Resolution(delta),
        },
        Action::MarkerAdd
        | Action::MarkerRemove(_)
        | Action::EnvelopeAdd
        | Action::EnvelopeRemove(_)
        | Action::Page(_) => {
            // Scalar commands are widened by the central property resolver.
            // Indexed source commands retain their explicit source scope.
            return command(project, id, action);
        }
    };
    Ok(Command::from(hex_project::ClipCommand::EditClips {
        clips: vec![id],
        edit,
    }))
}

pub(super) fn set_marker_frame(
    project: &hex_project::Project,
    id: ClipId,
    index: usize,
    frame: u64,
) -> Result<Command, hex_project::Invalid> {
    use hex_project::Invalid;
    let clip = project
        .editable_audio_clip(id)
        .ok_or(Invalid("audio clip no longer exists"))?;
    let mut settings = clip
        .audio_edit()
        .and_then(|edit| edit.domain.warp.as_ref())
        .ok_or(Invalid("enable warp to edit its mode or markers"))?
        .clone();
    if index == 0 || index + 1 >= settings.markers.len() {
        return Err(Invalid("source endpoints stay fixed"));
    }
    let min = settings.markers[index - 1].source_frame.saturating_add(1);
    let max = settings.markers[index + 1].source_frame.saturating_sub(1);
    if min > max || !(min..=max).contains(&frame) {
        return Err(Invalid(
            "marker source frame must stay between neighboring markers",
        ));
    }
    settings.markers[index].source_frame = frame;
    Ok(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
        clip: id,
        settings: Some(settings),
    }))
}

pub(super) fn set_marker_beat(
    project: &hex_project::Project,
    id: ClipId,
    index: usize,
    beat: BeatTime,
) -> Result<Command, hex_project::Invalid> {
    use hex_project::Invalid;
    let clip = project
        .editable_audio_clip(id)
        .ok_or(Invalid("audio clip no longer exists"))?;
    let mut settings = clip
        .audio_edit()
        .and_then(|edit| edit.domain.warp.as_ref())
        .ok_or(Invalid("enable warp to edit its mode or markers"))?
        .clone();
    if index == 0 {
        return Err(Invalid("first warp beat stays zero"));
    }
    if index >= settings.markers.len() {
        return Err(Invalid("warp marker missing"));
    }
    let prev = settings.markers[index - 1].beat.raw();
    if beat.raw() <= prev {
        return Err(Invalid("marker beat must stay after previous marker"));
    }
    if let Some(next) = settings.markers.get(index + 1)
        && beat.raw() >= next.beat.raw()
    {
        return Err(Invalid("marker beat must stay before next marker"));
    }
    settings.markers[index].beat = beat;
    Ok(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
        clip: id,
        settings: Some(settings),
    }))
}

pub(super) fn set_envelope_frame(
    project: &hex_project::Project,
    id: ClipId,
    index: usize,
    frame: u64,
) -> Result<Command, hex_project::Invalid> {
    use hex_project::Invalid;
    let clip = project
        .editable_audio_clip(id)
        .ok_or(Invalid("audio clip no longer exists"))?;
    let frames = super::super::clip_automation::gain_frames(project, clip)
        .ok_or(Invalid("audio asset missing"))?;
    let mut points = clip
        .audio_edit()
        .map_or_else(Vec::new, |edit| edit.domain.source_gain.clone());
    if index >= points.len() {
        return Err(Invalid("source gain point missing"));
    }
    let min = index
        .checked_sub(1)
        .and_then(|prev| points.get(prev))
        .map_or(0, |point| point.frame.saturating_add(1));
    let max = points
        .get(index + 1)
        .map_or(frames, |point| point.frame.saturating_sub(1))
        .min(frames);
    if min > max || !(min..=max).contains(&frame) {
        return Err(Invalid(
            "source gain frame must stay sorted within the media range",
        ));
    }
    points[index].frame = frame;
    Ok(Command::from(
        hex_project::ClipCommand::SetAudioClipSourceGain { clip: id, points },
    ))
}

pub(super) fn set_envelope_gain(
    project: &hex_project::Project,
    id: ClipId,
    index: usize,
    gain_q16: u32,
) -> Result<Command, hex_project::Invalid> {
    use hex_project::Invalid;
    let clip = project
        .editable_audio_clip(id)
        .ok_or(Invalid("audio clip no longer exists"))?;
    let mut points = clip
        .audio_edit()
        .map_or_else(Vec::new, |edit| edit.domain.source_gain.clone());
    let point = points
        .get_mut(index)
        .ok_or(Invalid("source gain point missing"))?;
    if gain_q16 > hex_project::MAX_SOURCE_GAIN {
        return Err(Invalid("source gain exceeds maximum range"));
    }
    point.gain_q16 = gain_q16;
    Ok(Command::from(
        hex_project::ClipCommand::SetAudioClipSourceGain { clip: id, points },
    ))
}

pub(super) fn event_command(
    clip: ClipId,
    target: super::EventTarget,
    action: Action,
) -> Result<Command, hex_project::Invalid> {
    let mut mode = target
        .mode
        .ok_or(hex_project::Invalid("enable event warp first"))?;
    edit_mode(&mut mode, action)?;
    Ok(target.warp(clip, Some(mode)))
}

fn edit_mode(mode: &mut WarpMode, action: Action) -> Result<(), hex_project::Invalid> {
    use hex_project::Invalid;
    match action {
        Action::SelectMode(index) => {
            let chosen = *modes()
                .get(usize::from(index))
                .ok_or(Invalid("warp algorithm missing"))?;
            if std::mem::discriminant(&chosen) != std::mem::discriminant(mode) {
                *mode = chosen;
            }
        }
        Action::Grain(delta) => match mode {
            WarpMode::Tones { grain_ms } | WarpMode::Texture { grain_ms, .. } => {
                *grain_ms = (*grain_ms as i32 + i32::from(delta)).clamp(8, 200) as u16
            }
            _ => return Err(Invalid("mode has no grain size")),
        },
        Action::Fluctuation(delta) => {
            if let WarpMode::Texture { fluctuation, .. } = mode {
                *fluctuation = (*fluctuation as i16 + i16::from(delta)).clamp(0, 100) as u8;
            }
        }
        Action::Seed => {
            if let WarpMode::Texture { seed, .. } = mode {
                *seed = seed.wrapping_add(1);
            }
        }
        Action::Preserve => {
            if let WarpMode::Beats { preserve, .. } = mode {
                *preserve = match preserve {
                    BeatsPreserve::Transients => {
                        BeatsPreserve::Division(BeatTime::from_raw(BeatTime::ONE.raw() / 4))
                    }
                    BeatsPreserve::Division(beat) if beat.raw() < BeatTime::ONE.raw() * 2 => {
                        BeatsPreserve::Division(BeatTime::from_raw(beat.raw() * 2))
                    }
                    _ => BeatsPreserve::Transients,
                };
            }
        }
        Action::SelectTail(selected) => {
            if let WarpMode::Beats { tail, .. } = mode {
                *tail = selected;
            } else {
                return Err(Invalid("select beats to edit transient looping"));
            }
        }
        Action::Decay(delta) => {
            if let WarpMode::Beats { decay, .. } = mode {
                *decay = (*decay as i16 + i16::from(delta)).clamp(0, 100) as u8;
            }
        }
        Action::Formants(delta) => {
            if let WarpMode::ComplexPro { formants, .. } = mode {
                *formants = (*formants as i16 + i16::from(delta)).clamp(0, 100) as u8;
            }
        }
        Action::Resolution(delta) => {
            if let WarpMode::ComplexPro { envelope, .. } = mode {
                *envelope = (*envelope as i32 + i32::from(delta)).clamp(32, 512) as u16;
            }
        }
        _ => return Err(Invalid("unsupported musical audio control")),
    }
    Ok(())
}
