//! Distinct physical attacks and exact-map protected neighborhoods for resident Beats renders.
use super::*;

pub(super) fn prepare(
    request: &Request<'_>,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Anchor>, Error> {
    let rate = request.input.sample_rate;
    let source_only = !request.attacks.is_empty()
        || matches!(
            request.mode,
            Mode::Beats {
                division_frames: Some(_),
                ..
            }
        );
    let mut scanner = onsets::OnsetScanner::new_resident(
        rate,
        request.input.region_length,
        request.input.looping,
        true,
        onset_limit(request.input),
    )?;
    let mut scratch_buf = buffer(onsets::fft_length(rate), [0.0; 2])?;
    let mut source = InputSource(request.input);
    let boundary_attack =
        scanner.detect_full(&mut source, &mut scratch_buf, &mut WorkBudget(work))?;
    let starts = scanner.onsets();

    let Some((first_segment, rest_segments)) = request.map.segments().split_first() else {
        return Err(Error::Invalid("time map requires at least one segment"));
    };
    let first = first_segment.source_start_q32;
    let end = rest_segments.last().unwrap_or(first_segment).source_end_q32;
    let region = i128::from(request.input.region_length);
    let first_cycle = first.div_euclid(Q32).div_euclid(region);
    let first_cycle = if request.input.looping {
        first_cycle
    } else {
        first_cycle.max(0)
    };
    let last_cycle = end.div_euclid(Q32).div_euclid(region);
    if last_cycle - first_cycle > MAX_MAP_SEGMENTS as i128 {
        return Err(Error::Invalid("transient cycle count exceeds bounded plan"));
    }
    let mut anchors = Vec::new();
    let limit = anchor_limit(request);
    let capacity = ((last_cycle - first_cycle + 1).max(0) as usize)
        .saturating_mul(starts.len())
        .saturating_add(2)
        .min(limit);
    anchors
        .try_reserve_exact(capacity)
        .map_err(|_| Error::Allocation)?;
    push_physical_anchor(
        &mut anchors,
        first as f64 / Q32 as f64,
        0,
        false,
        source_only,
        Some(limit),
    )?;
    for cycle in first_cycle..=last_cycle {
        work.check(starts.len() as u64)?;
        if cycle > 0 && !request.input.looping {
            break;
        }
        for &at in starts {
            let source_pos = cycle * region + i128::from(at);
            if let Some(output) = request.map.output_for_source(source_pos * Q32)
                && output < (request.output_frames as u64)
            {
                let attack = at != 0 || output != 0 && boundary_attack;
                push_physical_anchor(
                    &mut anchors,
                    source_pos as f64,
                    output,
                    attack,
                    source_only,
                    Some(limit),
                )?;
            }
        }
    }
    push_physical_anchor(
        &mut anchors,
        end as f64 / Q32 as f64,
        request.output_frames as u64,
        false,
        source_only,
        Some(limit),
    )?;
    // Chosen groups schedule the audible first pass. Here all physical source
    // barriers survive, even if a global map would collide or omit their
    // audible times. Their global output projections are not timing authority.
    if source_only {
        return Ok(anchors);
    }
    work.check(anchors.len() as u64 * 8)?;
    let last_index = anchors.len().saturating_sub(1);
    for i in 0..last_index {
        if i > 0 && !anchors[i].attack {
            continue;
        }
        let previous = (0..i)
            .rev()
            .find(|&j| j == 0 || anchors[j].attack)
            .unwrap_or(0);
        let next = (i + 1..anchors.len())
            .find(|&j| anchors[j].attack)
            .unwrap_or(last_index);
        compute_anchor_guards(&mut anchors, rate, pitch, previous, i, next);
    }
    Ok(anchors)
}
