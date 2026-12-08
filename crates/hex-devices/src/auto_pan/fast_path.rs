//! Settled Sine LFO fast paths for Auto Pan Hz/Phase processing.
use super::*;

const CHUNK: usize = 64;

#[inline(always)]
pub(super) fn advance_phase_step(phase: &mut f64, cycle: &mut u64, phase_step: f64) {
    let (next_phase, left_carry) = wrap_unit_phase(*phase + phase_step);
    if left_carry > 0 {
        *cycle = cycle.wrapping_add(left_carry as u64);
    }
    *phase = next_phase;
}

/// Single-pass branchless scan over stereo `f32` frames returning
/// `(all_finite, any_nonzero_bits)`.
///
/// Uses exponent-carry bit arithmetic: for any IEEE-754 `f32` bit pattern `x`,
/// `(x & 0x7FFF_FFFF).wrapping_add(0x0080_0000)` has bit 31 set iff exponent
/// == `0xFF` (`NaN` or `±Inf`).
#[inline]
pub(super) fn scan_frames_finite_and_nonzero(frames: &[StereoFrame]) -> (bool, bool) {
    let mut nonfinite = 0u32;
    let mut or_bits = 0u32;
    for frame in frames {
        let l = frame[0].to_bits();
        let r = frame[1].to_bits();
        or_bits |= l | r;
        nonfinite |= (l & 0x7FFF_FFFF).wrapping_add(0x0080_0000);
        nonfinite |= (r & 0x7FFF_FFFF).wrapping_add(0x0080_0000);
    }
    ((nonfinite & 0x8000_0000) == 0, or_bits != 0)
}

/// Advances `(phase, cycle)` by `n` steps bit-identically to calling
/// `advance_phase_step` `n` times.
#[inline]
pub(super) fn advance_phase_n_all_finite(
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    n: usize,
) {
    if n == 0 {
        return;
    }
    let p0 = *phase;
    if p0 >= 0.0 && phase_step >= 0.0 && p0 + (n as f64) * phase_step < 0.999_999 {
        if phase_step == 0.0 && p0.is_sign_positive() {
            return;
        }
        let mut p = p0;
        for _ in 0..n {
            p += phase_step;
        }
        *phase = p;
        return;
    }
    for _ in 0..n {
        advance_phase_step(phase, cycle, phase_step);
    }
}

/// Dedicated vector-register-only leaf that replaces each phase in `[0.0, 1.0)`
/// with `sine_lfo(phase)` in place. Outlining keeps all 15 polynomial/folding
/// constants resident in NEON registers outside the loop with zero spills and
/// zero scalar tail.
#[inline(never)]
fn eval_sine_lfo_in_place_chunk(buf: &mut [f64; CHUNK]) {
    for p in buf.iter_mut() {
        *p = sine_lfo(*p);
    }
}

#[inline(never)]
fn apply_settled_sine_opposite_phase_linear(
    frames: &mut [StereoFrame],
    phase_start: f64,
    phase_step: f64,
    amount: f64,
    base_gain: f64,
) -> f64 {
    let mut p = phase_start;
    let (chunks, rem) = frames.as_chunks_mut::<CHUNK>();
    for chunk in chunks {
        let mut buf = [0.0f64; CHUNK];
        for slot in &mut buf {
            *slot = p;
            p += phase_step;
        }
        eval_sine_lfo_in_place_chunk(&mut buf);
        for (frame, &lfo) in chunk.iter_mut().zip(buf.iter()) {
            let g_l = base_gain + amount * lfo;
            let g_r = base_gain + amount * (1.0 - lfo);
            frame[0] = (f64::from(frame[0]) * g_l) as f32;
            frame[1] = (f64::from(frame[1]) * g_r) as f32;
        }
    }
    for frame in rem {
        let lfo = sine_lfo(p);
        p += phase_step;
        frame[0] = (f64::from(frame[0]) * (base_gain + amount * lfo)) as f32;
        frame[1] = (f64::from(frame[1]) * (base_gain + amount * (1.0 - lfo))) as f32;
    }
    p
}

#[inline(never)]
fn apply_settled_sine_in_phase_linear(
    frames: &mut [StereoFrame],
    phase_start: f64,
    phase_step: f64,
    amount: f64,
    base_gain: f64,
) -> f64 {
    let mut p = phase_start;
    let (chunks, rem) = frames.as_chunks_mut::<CHUNK>();
    for chunk in chunks {
        let mut buf = [0.0f64; CHUNK];
        for slot in &mut buf {
            *slot = p;
            p += phase_step;
        }
        eval_sine_lfo_in_place_chunk(&mut buf);
        for (frame, &lfo) in chunk.iter_mut().zip(buf.iter()) {
            let g = base_gain + amount * lfo;
            frame[0] = (f64::from(frame[0]) * g) as f32;
            frame[1] = (f64::from(frame[1]) * g) as f32;
        }
    }
    for frame in rem {
        let g = base_gain + amount * sine_lfo(p);
        p += phase_step;
        frame[0] = (f64::from(frame[0]) * g) as f32;
        frame[1] = (f64::from(frame[1]) * g) as f32;
    }
    p
}

#[inline(never)]
fn apply_settled_sine_general_phase_linear(
    frames: &mut [StereoFrame],
    phase_start: f64,
    phase_step: f64,
    right_phase_offset: f64,
    amount: f64,
    base_gain: f64,
) -> f64 {
    let mut p = phase_start;
    let (chunks, rem) = frames.as_chunks_mut::<CHUNK>();
    for chunk in chunks {
        let mut left_buf = [0.0f64; CHUNK];
        let mut right_buf = [0.0f64; CHUNK];
        for (l_slot, r_slot) in left_buf.iter_mut().zip(right_buf.iter_mut()) {
            *l_slot = p;
            let s = p + right_phase_offset;
            *r_slot = if s < 1.0 { s } else { s - 1.0 };
            p += phase_step;
        }
        eval_sine_lfo_in_place_chunk(&mut left_buf);
        eval_sine_lfo_in_place_chunk(&mut right_buf);
        for ((frame, &l_lfo), &r_lfo) in chunk.iter_mut().zip(left_buf.iter()).zip(right_buf.iter())
        {
            let g_l = base_gain + amount * l_lfo;
            let g_r = base_gain + amount * r_lfo;
            frame[0] = (f64::from(frame[0]) * g_l) as f32;
            frame[1] = (f64::from(frame[1]) * g_r) as f32;
        }
    }
    for frame in rem {
        let g_l = base_gain + amount * sine_lfo(p);
        let s = p + right_phase_offset;
        let r = if s < 1.0 { s } else { s - 1.0 };
        let g_r = base_gain + amount * sine_lfo(r);
        p += phase_step;
        frame[0] = (f64::from(frame[0]) * g_l) as f32;
        frame[1] = (f64::from(frame[1]) * g_r) as f32;
    }
    p
}

#[cold]
#[inline(never)]
fn process_settled_sine_opposite_phase_scalar(
    frames: &mut [StereoFrame],
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    amount: f64,
    base_gain: f64,
) -> bool {
    let mut processed_any = false;
    for frame in frames {
        if !frame[0].is_finite() {
            frame[0] = 0.0;
        }
        if !frame[1].is_finite() {
            frame[1] = 0.0;
        }
        processed_any = true;
        if (frame[0].to_bits() | frame[1].to_bits()) != 0 {
            let left = f64::from(frame[0]);
            let right = f64::from(frame[1]);
            let left_lfo = sine_lfo(*phase);
            frame[0] = (left * (base_gain + amount * left_lfo)) as f32;
            frame[1] = (right * (base_gain + amount * (1.0 - left_lfo))) as f32;
        }
        advance_phase_step(phase, cycle, phase_step);
    }
    processed_any
}

#[cold]
#[inline(never)]
fn process_settled_sine_in_phase_scalar(
    frames: &mut [StereoFrame],
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    amount: f64,
    base_gain: f64,
) -> bool {
    let mut processed_any = false;
    for frame in frames {
        if !frame[0].is_finite() {
            frame[0] = 0.0;
        }
        if !frame[1].is_finite() {
            frame[1] = 0.0;
        }
        processed_any = true;
        if (frame[0].to_bits() | frame[1].to_bits()) != 0 {
            let left = f64::from(frame[0]);
            let right = f64::from(frame[1]);
            let gain = base_gain + amount * sine_lfo(*phase);
            frame[0] = (left * gain) as f32;
            frame[1] = (right * gain) as f32;
        }
        advance_phase_step(phase, cycle, phase_step);
    }
    processed_any
}

#[cold]
#[inline(never)]
fn process_settled_sine_general_phase_scalar(
    frames: &mut [StereoFrame],
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    right_phase_offset: f64,
    amount: f64,
    base_gain: f64,
) -> bool {
    let mut processed_any = false;
    for frame in frames {
        if !frame[0].is_finite() {
            frame[0] = 0.0;
        }
        if !frame[1].is_finite() {
            frame[1] = 0.0;
        }
        processed_any = true;
        if (frame[0].to_bits() | frame[1].to_bits()) != 0 {
            let left = f64::from(frame[0]);
            let right = f64::from(frame[1]);
            let left_lfo = sine_lfo(*phase);
            let (right_phase, _) = wrap_unit_phase(*phase + right_phase_offset);
            let right_lfo = sine_lfo(right_phase);
            frame[0] = (left * (base_gain + amount * left_lfo)) as f32;
            frame[1] = (right * (base_gain + amount * right_lfo)) as f32;
        }
        advance_phase_step(phase, cycle, phase_step);
    }
    processed_any
}

#[inline(never)]
pub(super) fn process_settled_sine_opposite_phase(
    frames: &mut [StereoFrame],
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    amount: f64,
    base_gain: f64,
) -> bool {
    if frames.is_empty() {
        return false;
    }
    let (all_finite, any_nonzero) = scan_frames_finite_and_nonzero(frames);
    if !all_finite {
        return process_settled_sine_opposite_phase_scalar(
            frames, phase, cycle, phase_step, amount, base_gain,
        );
    }
    if !any_nonzero {
        advance_phase_n_all_finite(phase, cycle, phase_step, frames.len());
        return true;
    }
    let p0 = *phase;
    if p0 >= 0.0 && phase_step >= 0.0 && p0 + (frames.len() as f64) * phase_step < 0.999_999 {
        *phase =
            apply_settled_sine_opposite_phase_linear(frames, p0, phase_step, amount, base_gain);
        return true;
    }
    process_settled_sine_opposite_phase_scalar(frames, phase, cycle, phase_step, amount, base_gain)
}

#[inline(never)]
pub(super) fn process_settled_sine_in_phase(
    frames: &mut [StereoFrame],
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    amount: f64,
    base_gain: f64,
) -> bool {
    if frames.is_empty() {
        return false;
    }
    let (all_finite, any_nonzero) = scan_frames_finite_and_nonzero(frames);
    if !all_finite {
        return process_settled_sine_in_phase_scalar(
            frames, phase, cycle, phase_step, amount, base_gain,
        );
    }
    if !any_nonzero {
        advance_phase_n_all_finite(phase, cycle, phase_step, frames.len());
        return true;
    }
    let p0 = *phase;
    if p0 >= 0.0 && phase_step >= 0.0 && p0 + (frames.len() as f64) * phase_step < 0.999_999 {
        *phase = apply_settled_sine_in_phase_linear(frames, p0, phase_step, amount, base_gain);
        return true;
    }
    process_settled_sine_in_phase_scalar(frames, phase, cycle, phase_step, amount, base_gain)
}

#[inline(never)]
pub(super) fn process_settled_sine_general_phase(
    frames: &mut [StereoFrame],
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    right_phase_offset: f64,
    amount: f64,
    base_gain: f64,
) -> bool {
    if frames.is_empty() {
        return false;
    }
    let (all_finite, any_nonzero) = scan_frames_finite_and_nonzero(frames);
    if !all_finite {
        return process_settled_sine_general_phase_scalar(
            frames,
            phase,
            cycle,
            phase_step,
            right_phase_offset,
            amount,
            base_gain,
        );
    }
    if !any_nonzero {
        advance_phase_n_all_finite(phase, cycle, phase_step, frames.len());
        return true;
    }
    let p0 = *phase;
    if (0.0..1.0).contains(&right_phase_offset)
        && p0 >= 0.0
        && phase_step >= 0.0
        && p0 + (frames.len() as f64) * phase_step < 0.999_999
    {
        *phase = apply_settled_sine_general_phase_linear(
            frames,
            p0,
            phase_step,
            right_phase_offset,
            amount,
            base_gain,
        );
        return true;
    }
    process_settled_sine_general_phase_scalar(
        frames,
        phase,
        cycle,
        phase_step,
        right_phase_offset,
        amount,
        base_gain,
    )
}
