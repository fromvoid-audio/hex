//! 4-frame chunked settled Sine LFO fast paths for Auto Pan Hz/Phase processing.
use super::*;

#[inline(always)]
pub(super) fn advance_phase_step(phase: &mut f64, cycle: &mut u64, phase_step: f64) {
    let (next_phase, left_carry) = wrap_unit_phase(*phase + phase_step);
    if left_carry > 0 {
        *cycle = cycle.wrapping_add(left_carry as u64);
    }
    *phase = next_phase;
}

#[inline(always)]
pub(super) fn chunk4_all_finite(
    f0: &StereoFrame,
    f1: &StereoFrame,
    f2: &StereoFrame,
    f3: &StereoFrame,
) -> bool {
    const EXP_MASK: u32 = 0x7F80_0000;
    ((f0[0].to_bits() & EXP_MASK) != EXP_MASK)
        & ((f0[1].to_bits() & EXP_MASK) != EXP_MASK)
        & ((f1[0].to_bits() & EXP_MASK) != EXP_MASK)
        & ((f1[1].to_bits() & EXP_MASK) != EXP_MASK)
        & ((f2[0].to_bits() & EXP_MASK) != EXP_MASK)
        & ((f2[1].to_bits() & EXP_MASK) != EXP_MASK)
        & ((f3[0].to_bits() & EXP_MASK) != EXP_MASK)
        & ((f3[1].to_bits() & EXP_MASK) != EXP_MASK)
}

#[inline(always)]
pub(super) fn chunk4_all_positive_zero(
    f0: &StereoFrame,
    f1: &StereoFrame,
    f2: &StereoFrame,
    f3: &StereoFrame,
) -> bool {
    (f0[0].to_bits()
        | f0[1].to_bits()
        | f1[0].to_bits()
        | f1[1].to_bits()
        | f2[0].to_bits()
        | f2[1].to_bits()
        | f3[0].to_bits()
        | f3[1].to_bits())
        == 0
}

#[inline]
pub(super) fn process_settled_sine_opposite_phase(
    frames: &mut [StereoFrame],
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    amount: f64,
    base_gain: f64,
) -> bool {
    let mut processed_any = false;
    let mut chunks = frames.chunks_exact_mut(4);
    for chunk in &mut chunks {
        let [f0, f1, f2, f3] = chunk else {
            continue;
        };
        if chunk4_all_finite(f0, f1, f2, f3) {
            processed_any = true;
            if chunk4_all_positive_zero(f0, f1, f2, f3) {
                advance_phase_step(phase, cycle, phase_step);
                advance_phase_step(phase, cycle, phase_step);
                advance_phase_step(phase, cycle, phase_step);
                advance_phase_step(phase, cycle, phase_step);
                continue;
            }
            let p0 = *phase;
            advance_phase_step(phase, cycle, phase_step);
            let p1 = *phase;
            advance_phase_step(phase, cycle, phase_step);
            let p2 = *phase;
            advance_phase_step(phase, cycle, phase_step);
            let p3 = *phase;
            advance_phase_step(phase, cycle, phase_step);

            let lfo0 = sine_lfo(p0);
            let lfo1 = sine_lfo(p1);
            let lfo2 = sine_lfo(p2);
            let lfo3 = sine_lfo(p3);

            f0[0] = (f64::from(f0[0]) * (base_gain + amount * lfo0)) as f32;
            f0[1] = (f64::from(f0[1]) * (base_gain + amount * (1.0 - lfo0))) as f32;
            f1[0] = (f64::from(f1[0]) * (base_gain + amount * lfo1)) as f32;
            f1[1] = (f64::from(f1[1]) * (base_gain + amount * (1.0 - lfo1))) as f32;
            f2[0] = (f64::from(f2[0]) * (base_gain + amount * lfo2)) as f32;
            f2[1] = (f64::from(f2[1]) * (base_gain + amount * (1.0 - lfo2))) as f32;
            f3[0] = (f64::from(f3[0]) * (base_gain + amount * lfo3)) as f32;
            f3[1] = (f64::from(f3[1]) * (base_gain + amount * (1.0 - lfo3))) as f32;
        } else {
            for frame in [f0, f1, f2, f3] {
                let left = f64::from(frame[0]);
                let right = f64::from(frame[1]);
                if !left.is_finite() || !right.is_finite() {
                    continue;
                }
                processed_any = true;
                if (frame[0].to_bits() | frame[1].to_bits()) != 0 {
                    let left_lfo = sine_lfo(*phase);
                    frame[0] = (left * (base_gain + amount * left_lfo)) as f32;
                    frame[1] = (right * (base_gain + amount * (1.0 - left_lfo))) as f32;
                }
                advance_phase_step(phase, cycle, phase_step);
            }
        }
    }
    for frame in chunks.into_remainder() {
        let left = f64::from(frame[0]);
        let right = f64::from(frame[1]);
        if !left.is_finite() || !right.is_finite() {
            continue;
        }
        processed_any = true;
        if (frame[0].to_bits() | frame[1].to_bits()) != 0 {
            let left_lfo = sine_lfo(*phase);
            frame[0] = (left * (base_gain + amount * left_lfo)) as f32;
            frame[1] = (right * (base_gain + amount * (1.0 - left_lfo))) as f32;
        }
        advance_phase_step(phase, cycle, phase_step);
    }
    processed_any
}

#[inline]
pub(super) fn process_settled_sine_in_phase(
    frames: &mut [StereoFrame],
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    amount: f64,
    base_gain: f64,
) -> bool {
    let mut processed_any = false;
    let mut chunks = frames.chunks_exact_mut(4);
    for chunk in &mut chunks {
        let [f0, f1, f2, f3] = chunk else {
            continue;
        };
        if chunk4_all_finite(f0, f1, f2, f3) {
            processed_any = true;
            if chunk4_all_positive_zero(f0, f1, f2, f3) {
                advance_phase_step(phase, cycle, phase_step);
                advance_phase_step(phase, cycle, phase_step);
                advance_phase_step(phase, cycle, phase_step);
                advance_phase_step(phase, cycle, phase_step);
                continue;
            }
            let p0 = *phase;
            advance_phase_step(phase, cycle, phase_step);
            let p1 = *phase;
            advance_phase_step(phase, cycle, phase_step);
            let p2 = *phase;
            advance_phase_step(phase, cycle, phase_step);
            let p3 = *phase;
            advance_phase_step(phase, cycle, phase_step);

            let g0 = base_gain + amount * sine_lfo(p0);
            let g1 = base_gain + amount * sine_lfo(p1);
            let g2 = base_gain + amount * sine_lfo(p2);
            let g3 = base_gain + amount * sine_lfo(p3);

            f0[0] = (f64::from(f0[0]) * g0) as f32;
            f0[1] = (f64::from(f0[1]) * g0) as f32;
            f1[0] = (f64::from(f1[0]) * g1) as f32;
            f1[1] = (f64::from(f1[1]) * g1) as f32;
            f2[0] = (f64::from(f2[0]) * g2) as f32;
            f2[1] = (f64::from(f2[1]) * g2) as f32;
            f3[0] = (f64::from(f3[0]) * g3) as f32;
            f3[1] = (f64::from(f3[1]) * g3) as f32;
        } else {
            for frame in [f0, f1, f2, f3] {
                let left = f64::from(frame[0]);
                let right = f64::from(frame[1]);
                if !left.is_finite() || !right.is_finite() {
                    continue;
                }
                processed_any = true;
                if (frame[0].to_bits() | frame[1].to_bits()) != 0 {
                    let gain = base_gain + amount * sine_lfo(*phase);
                    frame[0] = (left * gain) as f32;
                    frame[1] = (right * gain) as f32;
                }
                advance_phase_step(phase, cycle, phase_step);
            }
        }
    }
    for frame in chunks.into_remainder() {
        let left = f64::from(frame[0]);
        let right = f64::from(frame[1]);
        if !left.is_finite() || !right.is_finite() {
            continue;
        }
        processed_any = true;
        if (frame[0].to_bits() | frame[1].to_bits()) != 0 {
            let gain = base_gain + amount * sine_lfo(*phase);
            frame[0] = (left * gain) as f32;
            frame[1] = (right * gain) as f32;
        }
        advance_phase_step(phase, cycle, phase_step);
    }
    processed_any
}

#[inline]
pub(super) fn process_settled_sine_general_phase(
    frames: &mut [StereoFrame],
    phase: &mut f64,
    cycle: &mut u64,
    phase_step: f64,
    right_phase_offset: f64,
    amount: f64,
    base_gain: f64,
) -> bool {
    let mut processed_any = false;
    let mut chunks = frames.chunks_exact_mut(4);
    for chunk in &mut chunks {
        let [f0, f1, f2, f3] = chunk else {
            continue;
        };
        if chunk4_all_finite(f0, f1, f2, f3) {
            processed_any = true;
            if chunk4_all_positive_zero(f0, f1, f2, f3) {
                advance_phase_step(phase, cycle, phase_step);
                advance_phase_step(phase, cycle, phase_step);
                advance_phase_step(phase, cycle, phase_step);
                advance_phase_step(phase, cycle, phase_step);
                continue;
            }
            let p0 = *phase;
            advance_phase_step(phase, cycle, phase_step);
            let p1 = *phase;
            advance_phase_step(phase, cycle, phase_step);
            let p2 = *phase;
            advance_phase_step(phase, cycle, phase_step);
            let p3 = *phase;
            advance_phase_step(phase, cycle, phase_step);

            let (r0, _) = wrap_unit_phase(p0 + right_phase_offset);
            let (r1, _) = wrap_unit_phase(p1 + right_phase_offset);
            let (r2, _) = wrap_unit_phase(p2 + right_phase_offset);
            let (r3, _) = wrap_unit_phase(p3 + right_phase_offset);

            f0[0] = (f64::from(f0[0]) * (base_gain + amount * sine_lfo(p0))) as f32;
            f0[1] = (f64::from(f0[1]) * (base_gain + amount * sine_lfo(r0))) as f32;
            f1[0] = (f64::from(f1[0]) * (base_gain + amount * sine_lfo(p1))) as f32;
            f1[1] = (f64::from(f1[1]) * (base_gain + amount * sine_lfo(r1))) as f32;
            f2[0] = (f64::from(f2[0]) * (base_gain + amount * sine_lfo(p2))) as f32;
            f2[1] = (f64::from(f2[1]) * (base_gain + amount * sine_lfo(r2))) as f32;
            f3[0] = (f64::from(f3[0]) * (base_gain + amount * sine_lfo(p3))) as f32;
            f3[1] = (f64::from(f3[1]) * (base_gain + amount * sine_lfo(r3))) as f32;
        } else {
            for frame in [f0, f1, f2, f3] {
                let left = f64::from(frame[0]);
                let right = f64::from(frame[1]);
                if !left.is_finite() || !right.is_finite() {
                    continue;
                }
                processed_any = true;
                if (frame[0].to_bits() | frame[1].to_bits()) != 0 {
                    let left_lfo = sine_lfo(*phase);
                    let (right_phase, _) = wrap_unit_phase(*phase + right_phase_offset);
                    let right_lfo = sine_lfo(right_phase);
                    frame[0] = (left * (base_gain + amount * left_lfo)) as f32;
                    frame[1] = (right * (base_gain + amount * right_lfo)) as f32;
                }
                advance_phase_step(phase, cycle, phase_step);
            }
        }
    }
    for frame in chunks.into_remainder() {
        let left = f64::from(frame[0]);
        let right = f64::from(frame[1]);
        if !left.is_finite() || !right.is_finite() {
            continue;
        }
        processed_any = true;
        if (frame[0].to_bits() | frame[1].to_bits()) != 0 {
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
