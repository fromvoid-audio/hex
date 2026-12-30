use super::*;

struct LayoutPlan {
    sections: Vec<ArrangementSection>,
    tempo_map: TempoMap,
    pasted_id: SectionId,
    end: BeatTime,
}

fn plan_layout(
    project: &Project,
    clipboard: &SectionClipboard,
    at: BeatTime,
    gap_name: &str,
    gap_color: ElementColor,
    mut next_id: Option<&mut u64>,
) -> Result<LayoutPlan, Invalid> {
    if project.sample_rate() != clipboard.sample_rate {
        return Err(Invalid("section clipboard belongs to another sample rate"));
    }
    crate::edit::name_valid(&clipboard.name)?;
    crate::edit::name_valid(gap_name)?;
    if clipboard.length == BeatTime::ZERO {
        return Err(Invalid("section clipboard length must be positive"));
    }
    let len = clipboard.length.raw();
    let end = BeatTime::from_raw(
        at.raw()
            .checked_add(len)
            .ok_or(Invalid("pasted section end overflow"))?,
    );
    let last_end = project
        .arrangement_sections
        .last()
        .map(|s| s.end)
        .unwrap_or(BeatTime::ZERO);
    // Repeated scenes bring their own gaps along.
    let needs_gap = at > last_end && clipboard.scenes.is_empty();
    let split_index = project
        .arrangement_sections
        .iter()
        .position(|s| s.start < at && at < s.end);
    let additional =
        clipboard.scenes.len().max(1) + usize::from(needs_gap || split_index.is_some());
    if project
        .arrangement_sections
        .len()
        .checked_add(additional)
        .is_none_or(|count| count > MAX_ARRANGEMENT_SECTIONS)
    {
        return Err(Invalid("arrangement section limit reached"));
    }

    let mut alloc = || -> Result<SectionId, Invalid> {
        match next_id.as_deref_mut() {
            Some(counter) => Ok(SectionId(super::reorder::take_id(counter)?)),
            None => Ok(SectionId(0)),
        }
    };

    let mut sections = Vec::new();
    sections
        .try_reserve_exact(project.arrangement_sections.len() + additional)
        .map_err(|_| Invalid("could not reserve pasted section layout"))?;

    let pasted_id = alloc()?;
    for (index, marker) in project.arrangement_sections.iter().enumerate() {
        if Some(index) == split_index {
            let mut left = marker.clone();
            left.end = at;
            sections.push(left);
            let right_id = alloc()?;
            sections.push(ArrangementSection {
                id: right_id,
                name: marker.name.clone(),
                color: marker.color,
                start: end,
                end: BeatTime::from_raw(
                    marker
                        .end
                        .raw()
                        .checked_add(len)
                        .ok_or(Invalid("split section end overflow"))?,
                ),
                linked_scene: marker.linked_scene,
            });
        } else if marker.start >= at {
            let mut shifted = marker.clone();
            shifted.start = BeatTime::from_raw(
                marker
                    .start
                    .raw()
                    .checked_add(len)
                    .ok_or(Invalid("shifted section start overflow"))?,
            );
            shifted.end = BeatTime::from_raw(
                marker
                    .end
                    .raw()
                    .checked_add(len)
                    .ok_or(Invalid("shifted section end overflow"))?,
            );
            sections.push(shifted);
        } else {
            sections.push(marker.clone());
        }
    }
    if needs_gap {
        let gap_id = alloc()?;
        sections.push(ArrangementSection {
            id: gap_id,
            name: gap_name.into(),
            color: gap_color,
            start: last_end,
            end: at,
            linked_scene: None,
        });
    }
    if clipboard.scenes.is_empty() {
        sections.push(ArrangementSection {
            id: pasted_id,
            name: clipboard.name.clone(),
            color: clipboard.color,
            start: at,
            end,
            linked_scene: None,
        });
    }
    for (index, scene) in clipboard.scenes.iter().enumerate() {
        // Inside the pasted interval, whose end was checked above.
        let placed = |beat: BeatTime| BeatTime::from_raw(at.raw() + beat.raw());
        sections.push(ArrangementSection {
            id: if index == 0 { pasted_id } else { alloc()? },
            start: placed(scene.start),
            end: placed(scene.end),
            ..scene.clone()
        });
    }
    sections.sort_by_key(|marker| marker.start);

    let tempo_map = pasted_tempo(&project.tempo_map, clipboard, at, end)?;
    super::validate(&sections, &tempo_map)?;
    Ok(LayoutPlan {
        sections,
        tempo_map,
        pasted_id,
        end,
    })
}

pub(super) fn pasted_tempo(
    old: &TempoMap,
    clipboard: &SectionClipboard,
    at: BeatTime,
    end: BeatTime,
) -> Result<TempoMap, Invalid> {
    if old.points().len() == 1
        && clipboard.tempo_points.is_empty()
        && old.tempo_at(BeatTime::ZERO) == clipboard.tempo_start
    {
        return Ok(old.clone());
    }
    let len = clipboard.length.raw();
    let mut points = BTreeMap::<u64, Tempo>::new();
    for point in old.points() {
        if point.beat() < at {
            points.insert(point.beat().raw(), point.tempo());
        }
    }
    if at == BeatTime::ZERO {
        points.insert(0, clipboard.tempo_start);
    } else {
        points
            .entry(0)
            .or_insert_with(|| old.tempo_at(BeatTime::ZERO));
        super::splice::seam(&mut points, at.raw(), clipboard.tempo_start);
    }
    for point in &clipboard.tempo_points {
        let beat = at
            .raw()
            .checked_add(point.beat().raw())
            .ok_or(Invalid("pasted tempo point overflow"))?;
        points.insert(beat, point.tempo());
    }
    super::splice::seam(&mut points, end.raw(), old.tempo_at(at));
    for point in old.points() {
        if point.beat() >= at {
            let beat = point
                .beat()
                .raw()
                .checked_add(len)
                .ok_or(Invalid("shifted tempo point overflow"))?;
            points.insert(beat, point.tempo());
        }
    }
    let result = points
        .into_iter()
        .map(|(beat, tempo)| TempoPoint::new(BeatTime::from_raw(beat), tempo))
        .collect();
    TempoMap::new(old.sample_rate(), result)
}

fn pasted_meter(
    old: &MeterMap,
    clipboard: &SectionClipboard,
    at: BeatTime,
    end: BeatTime,
) -> Result<MeterMap, Invalid> {
    let len = clipboard.length.raw();
    let mut result = super::meter::MeterEdit::default();
    for point in old.points() {
        if point.beat() < at {
            result.original(point.beat(), *point);
        }
    }
    result.seam(at, clipboard.meter_start);
    for &(offset, meter, authored) in &clipboard.meter_points {
        let beat = BeatTime::from_raw(
            at.raw()
                .checked_add(offset.raw())
                .ok_or(Invalid("pasted meter point overflow"))?,
        );
        result.captured(beat, meter, authored);
    }
    result.seam(end, old.meter_at(at));
    for point in old.points() {
        if point.beat() >= at {
            let beat = BeatTime::from_raw(
                point
                    .beat()
                    .raw()
                    .checked_add(len)
                    .ok_or(Invalid("shifted meter point overflow"))?,
            );
            result.original(beat, *point);
        }
    }
    let initial = if at == BeatTime::ZERO {
        clipboard.meter_start
    } else {
        old.meter_at(BeatTime::ZERO)
    };
    result.finish(initial)
}

fn splice_gain_lane(
    lane: &GainLane,
    fallback: f32,
    at: BeatTime,
    end: BeatTime,
    length: u64,
    captured: Option<&CapturedTrack>,
) -> Result<GainLane, Invalid> {
    let Some(cap) = captured else {
        return super::splice::transform_gain_lane(
            lane,
            fallback,
            super::splice::Transform::Insert { at, end, length },
        );
    };
    if lane.base().is_empty()
        && lane.spans().is_empty()
        && !cap.gain_base_present
        && cap.gain_spans.is_empty()
    {
        return Ok(lane.clone());
    }
    let mut points: Vec<GainPoint> = Vec::new();
    if !lane.base().is_empty() || cap.gain_base_present {
        let mut transformed = Vec::new();
        let reserve = lane
            .base()
            .len()
            .saturating_add(cap.gain_points.len())
            .saturating_add(6);
        transformed
            .try_reserve(reserve)
            .map_err(|_| Invalid("could not reserve pasted section gain points"))?;
        if at > BeatTime::ZERO {
            let (g0, o0) = super::reorder::base_value(lane.base(), fallback, BeatTime::ZERO, false);
            transformed.push(GainPoint {
                beat: BeatTime::ZERO,
                gain: g0,
                outgoing: o0,
                incoming_gain: Some(g0),
            });
            for point in lane.base() {
                if BeatTime::ZERO < point.beat && point.beat < at {
                    transformed.push(*point);
                }
            }
        }
        let prefix_incoming = super::reorder::base_value(lane.base(), fallback, at, true).0;
        transformed.push(GainPoint {
            beat: at,
            gain: cap.gain_start.0,
            outgoing: cap.gain_start.1,
            incoming_gain: Some(if at == BeatTime::ZERO {
                cap.gain_start.0
            } else {
                prefix_incoming
            }),
        });
        for point in &cap.gain_points {
            transformed.push(GainPoint {
                beat: BeatTime::from_raw(
                    at.raw()
                        .checked_add(point.beat.raw())
                        .ok_or(Invalid("pasted gain point overflow"))?,
                ),
                ..*point
            });
        }
        let (suffix_gain, suffix_out) =
            super::reorder::base_value(lane.base(), fallback, at, false);
        transformed.push(GainPoint {
            beat: end,
            gain: suffix_gain,
            outgoing: suffix_out,
            incoming_gain: Some(cap.gain_end_incoming),
        });
        for point in lane.base() {
            if point.beat > at {
                transformed.push(GainPoint {
                    beat: BeatTime::from_raw(
                        point
                            .beat
                            .raw()
                            .checked_add(length)
                            .ok_or(Invalid("shifted gain point overflow"))?,
                    ),
                    ..*point
                });
            }
        }
        transformed.sort_by_key(|p| p.beat);
        points
            .try_reserve_exact(transformed.len())
            .map_err(|_| Invalid("could not reserve pasted gain result"))?;
        for point in transformed {
            if let Some(prev) = points.last_mut()
                && prev.beat == point.beat
            {
                *prev = point;
            } else {
                points.push(point);
            }
        }
    }

    let mut spans = Vec::new();
    let push_span = |spans: &mut Vec<GainTouchSpan>, span: GainTouchSpan| -> Result<(), Invalid> {
        if spans.len() >= crate::MAX_GAIN_TOUCH_SPANS_PER_TRACK {
            return Err(Invalid("gain touch span limit reached"));
        }
        spans
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve pasted gain touch spans"))?;
        spans.push(span);
        Ok(())
    };
    for span in lane.spans() {
        let b = span.end.min(at);
        if span.start < b {
            push_span(&mut spans, span.fragment(span.start, b)?)?;
        }
    }
    for span in &cap.gain_spans {
        let destination = BeatTime::from_raw(
            at.raw()
                .checked_add(span.start.raw())
                .ok_or(Invalid("pasted gain touch start overflow"))?,
        );
        push_span(&mut spans, span.clone().placed(destination)?)?;
    }
    for span in lane.spans() {
        let a = span.start.max(at);
        if a < span.end {
            let destination = BeatTime::from_raw(
                a.raw()
                    .checked_add(length)
                    .ok_or(Invalid("shifted gain touch start overflow"))?,
            );
            push_span(&mut spans, span.fragment(a, span.end)?.placed(destination)?)?;
        }
    }
    spans.sort_by_key(|span| span.start);
    GainLane::new(points, spans, lane.recording_epoch())
}

pub(in crate::arrangement_sections) fn preview(
    project: &Project,
    clipboard: &SectionClipboard,
    at: BeatTime,
    gap_name: &str,
    gap_color: ElementColor,
) -> Result<SectionSplicePreview, Invalid> {
    let plan = plan_layout(project, clipboard, at, gap_name, gap_color, None)?;
    Ok(SectionSplicePreview {
        sections: plan.sections,
        tempo_map: plan.tempo_map.into(),
    })
}

pub(in crate::arrangement_sections) fn paste(
    project: &mut Project,
    clipboard: &SectionClipboard,
    at: BeatTime,
    gap_name: String,
    gap_color: ElementColor,
) -> Result<Created, Invalid> {
    if project.has_frozen_tracks() {
        return Err(Invalid(
            "unfreeze tracks before editing arrangement sections",
        ));
    }
    for (id, expected) in &clipboard.assets {
        if project.asset(*id) != Some(expected) {
            return Err(Invalid(
                "copied section media no longer matches the project",
            ));
        }
    }
    let mut next_id = project.next_id;
    let plan = plan_layout(
        project,
        clipboard,
        at,
        &gap_name,
        gap_color,
        Some(&mut next_id),
    )?;
    let old_tempo = Arc::clone(&project.tempo_map);
    let new_tempo = plan.tempo_map;
    let start_frame = old_tempo.beat_to_frame(at)?;
    let frame_length = clipboard.frame_length;
    let end_frame = start_frame
        .checked_add(frame_length)
        .ok_or(Invalid("pasted section frame end overflow"))?;
    let length = clipboard.length.raw();
    let transform = super::splice::Transform::Insert {
        at,
        end: plan.end,
        length,
    };
    let frame_splice = super::splice::FrameSplice {
        start: start_frame,
        end: end_frame,
        length: frame_length,
        copy_length: None,
    };
    let new_meter = pasted_meter(&project.meter_map, clipboard, at, plan.end)?;
    let loop_region = super::splice::transformed_loop(project.loop_region, &old_tempo, &new_tempo)?;

    let mut clip_count = project
        .session
        .cells
        .iter()
        .filter(|cell| !matches!(cell.content, crate::SessionCellContent::Stop))
        .count();
    let mut note_count = crate::midi::NoteBudget::with_session(project)?;

    let mut tracks = Vec::new();
    let mut gain_units = 0_usize;
    let mut mixer_units = 0_usize;
    tracks
        .try_reserve_exact(project.tracks.len())
        .map_err(|_| Invalid("could not reserve pasted section track plan"))?;

    let valid_mark_types: std::collections::BTreeSet<_> = project
        .mark_types()
        .iter()
        .map(crate::MarkType::id)
        .chain([crate::MarkTypeId::MUTE])
        .collect();
    let valid_returns: std::collections::BTreeSet<_> = project
        .return_tracks()
        .iter()
        .map(crate::ReturnTrack::id)
        .collect();
    for source in &project.tracks {
        let captured = clipboard
            .tracks
            .iter()
            .find(|item| item.track == source.id());
        let mut track = source.clone();
        track.focal_ranges = crate::focal_points::splice_captured(
            source.focal_ranges(),
            at,
            length,
            captured.map_or(&[], |item| item.focal_ranges.as_slice()),
            &valid_mark_types,
        )?;
        track.gain_lane = splice_gain_lane(
            &source.gain_lane,
            source.gain,
            at,
            plan.end,
            length,
            captured,
        )?;
        gain_units = gain_units
            .checked_add(track.gain_lane.units()?)
            .filter(|&units| units <= crate::MAX_GAIN_POINTS)
            .ok_or(Invalid("project gain envelope point limit reached"))?;
        super::super::mixer_and_mutes::paste_track_mixer_and_mutes(
            &mut track,
            super::super::mixer_and_mutes::PasteWindow {
                at,
                end: plan.end,
                length: clipboard.length,
                start_frame,
                frame_length,
            },
            &valid_returns,
            captured.map(|item| &item.mixer_and_mutes),
        )?;
        mixer_units = mixer_units
            .checked_add(super::super::mixer_and_mutes::track_mixer_point_count(
                &track,
            )?)
            .filter(|&units| units <= crate::MAX_MIXER_AUTOMATION_POINTS)
            .ok_or(Invalid("project mixer automation point limit reached"))?;

        let mut audio = super::splice::transform_audio(
            source.clips(),
            transform,
            &frame_splice,
            &old_tempo,
            &new_tempo,
            &mut next_id,
            &mut clip_count,
        )?;
        if let Some(cap) = captured {
            for item in &cap.audio {
                let id = ClipId(super::reorder::take_id(&mut next_id)?);
                let mut fragment = item.clip.clone();
                let duration = fragment.duration();
                fragment.id = id;
                let mut destination = start_frame
                    .checked_add(item.frame_offset)
                    .ok_or(Invalid("pasted section audio start overflow"))?;
                if let Some(beat_offset) = item.musical_beat_offset
                    && let Some(edit) = fragment.audio_edit_mut()
                {
                    let destination_beat = BeatTime::from_raw(
                        at.raw()
                            .checked_add(beat_offset.raw())
                            .ok_or(Invalid("pasted section audio beat overflow"))?,
                    );
                    edit.timing = crate::AudioClipTiming::Musical(destination_beat);
                    destination =
                        edit.retain_moved_frame_span(destination, duration, &new_tempo)?;
                }
                fragment.start = destination;
                crate::audio_edit::project_clip(&mut fragment, &new_tempo)?;
                if fragment.start() != destination || fragment.duration() != duration {
                    return Err(Invalid("pasted section audio changed retained sample span"));
                }
                clip_count = clip_count
                    .checked_add(1)
                    .filter(|&count| count <= crate::MAX_CLIPS)
                    .ok_or(Invalid("clip limit reached"))?;
                audio
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve pasted section audio"))?;
                audio.push(fragment);
            }
        }
        finish_audio_row(&mut audio, &new_tempo)?;

        let mut midi = super::splice::transform_midi(
            source.midi_clips(),
            transform,
            &new_tempo,
            &mut next_id,
            &mut note_count,
            &mut clip_count,
        )?;
        if let Some(cap) = captured {
            for item in &cap.midi {
                let destination = BeatTime::from_raw(
                    at.raw()
                        .checked_add(item.beat_offset.raw())
                        .ok_or(Invalid("pasted section midi start overflow"))?,
                );
                let mut fragment = item.clip.clone();
                if let Some(original) = &item.cut_source {
                    fragment = super::splice::resolve_midi_slice(
                        original,
                        fragment,
                        destination,
                        &new_tempo,
                    )?;
                }
                fragment.id = ClipId(super::reorder::take_id(&mut next_id)?);
                fragment.start = destination;
                note_count.add(fragment.notes().len())?;
                clip_count = clip_count
                    .checked_add(1)
                    .filter(|&count| count <= crate::MAX_CLIPS)
                    .ok_or(Invalid("clip limit reached"))?;
                midi.try_reserve(1)
                    .map_err(|_| Invalid("could not reserve pasted section midi"))?;
                super::splice::assign_note_ids(&mut fragment, &mut next_id)?;
                midi.push(fragment);
            }
        }
        midi.sort_by_key(|clip| clip.start());
        track.content = crate::midi::TrackContent {
            audio_clips: audio,
            midi_clips: midi,
        }
        .into();
        tracks.push(track);
    }

    let locators = crate::arrangement_locators::splice_captured(
        project,
        &new_tempo,
        &mut next_id,
        start_frame,
        frame_length,
        &clipboard.locators,
    )?;

    project.next_id = next_id;
    project.tracks = tracks.into();
    project.tempo_map = new_tempo.into();
    project.meter_map = std::sync::Arc::new(new_meter);
    project.loop_region = loop_region;
    project.arrangement_sections = plan.sections.into();
    project.arrangement_locators = locators;
    crate::device_automation::arrangement::paste_section(
        project,
        at,
        clipboard.length,
        &clipboard.device_automation,
    )?;
    Ok(Created::ArrangementSection(plan.pasted_id))
}
