//! Outlined, register-resident chunked settled mature block kernels for Reverb.
//!
//! Splits the settled mature loop into three dataflow-independent 64-frame stages
//! (input SVF + early reflections, 8-line FDN tank, and 4-stage allpass diffuser +
//! stereo mix) with tap-outer / line-outer bulk contiguous ring I/O whenever the
//! delay bounds guarantee non-overlapping chunk reads and writes, preserving
//! 0-ULP bit-exact parity with `ReverbRuntime::frame`.
use super::ring::{clean, push_slice_mature, read_slice_mature_precomputed};
use super::*;

const CHUNK: usize = 64;

mod delay_spans;
mod stage1;
mod stage2;
mod stage3;

use delay_spans::{
    push_span_cleaned, read_fixed_span, read_fixed_span_scaled, read_modulated_line_span,
    read_modulated_tap_span,
};
use stage1::{reverb_stage1_early_and_late, reverb_stage1_input_filters_stereo};
use stage2::reverb_stage2_fdn_tank;
use stage3::reverb_stage3_allpass_and_mix;

/// Reusable per-block chunk scratch hoisted once at the top of
/// `ReverbRuntime::process_settled_mature_block`, eliminating per-chunk stack
/// zeroing across FDN line reads/writes, 8-lane shaping, and allpass stages.
struct ReverbSettledScratch {
    spin_sin: [f32; CHUNK],
    spin_cos: [f32; CHUNK],
    neg_spin_sin: [f32; CHUNK],
    chorus_sin: [f32; CHUNK],
    chorus_cos: [f32; CHUNK],
    clamped_in0: [f32; CHUNK],
    clamped_in1: [f32; CHUNK],
    filtered0: [f32; CHUNK],
    filtered1: [f32; CHUNK],
    early0: [f32; CHUNK],
    early1: [f32; CHUNK],
    late0: [f32; CHUNK],
    late1: [f32; CHUNK],
    diff0: [f32; CHUNK],
    diff1: [f32; CHUNK],
    line_buf: [[f32; CHUNK]; 8],
    fdn_lanes0: [[f32; 4]; CHUNK],
    fdn_lanes1: [[f32; 4]; CHUNK],
    ap_scratch: [f32; CHUNK],
}

impl ReverbSettledScratch {
    #[inline]
    fn zeroed() -> Self {
        Self {
            spin_sin: [0.0; CHUNK],
            spin_cos: [0.0; CHUNK],
            neg_spin_sin: [0.0; CHUNK],
            chorus_sin: [0.0; CHUNK],
            chorus_cos: [0.0; CHUNK],
            clamped_in0: [0.0; CHUNK],
            clamped_in1: [0.0; CHUNK],
            filtered0: [0.0; CHUNK],
            filtered1: [0.0; CHUNK],
            early0: [0.0; CHUNK],
            early1: [0.0; CHUNK],
            late0: [0.0; CHUNK],
            late1: [0.0; CHUNK],
            diff0: [0.0; CHUNK],
            diff1: [0.0; CHUNK],
            line_buf: [[0.0; CHUNK]; 8],
            fdn_lanes0: [[0.0; 4]; CHUNK],
            fdn_lanes1: [[0.0; 4]; CHUNK],
            ap_scratch: [0.0; CHUNK],
        }
    }
}

#[inline(never)]
fn fill_lfo_trig_chunk(
    n: usize,
    phase_io: &mut f32,
    step: f32,
    sin_out: &mut [f32; CHUNK],
    cos_out: &mut [f32; CHUNK],
    neg_sin_out: Option<&mut [f32; CHUNK]>,
) -> ((f32, f32), (f32, f32)) {
    let n = n.min(CHUNK);
    let mut phase = *phase_io;
    let mut sin_bounds = (f32::INFINITY, f32::NEG_INFINITY);
    let mut cos_bounds = (f32::INFINITY, f32::NEG_INFINITY);
    for k in 0..n {
        let (si, co) = (std::f32::consts::TAU * phase).sin_cos();
        sin_out[k] = si;
        cos_out[k] = co;
        sin_bounds.0 = sin_bounds.0.min(si);
        sin_bounds.1 = sin_bounds.1.max(si);
        cos_bounds.0 = cos_bounds.0.min(co);
        cos_bounds.1 = cos_bounds.1.max(co);
        let next = phase + step;
        phase = if next >= 1.0 { next - 1.0 } else { next };
    }
    if let Some(neg) = neg_sin_out {
        for k in 0..n {
            neg[k] = -sin_out[k];
        }
    }
    *phase_io = phase;
    (sin_bounds, cos_bounds)
}

#[inline(always)]
fn advance_lfo_phase_only(n: usize, phase_io: &mut f32, step: f32) {
    let mut phase = *phase_io;
    for _ in 0..n {
        let next = phase + step;
        phase = if next >= 1.0 { next - 1.0 } else { next };
    }
    *phase_io = phase;
}

impl ReverbRuntime {
    #[inline(never)]
    pub(super) fn process_settled_mature_block(
        &mut self,
        frames: &mut [StereoFrame],
        dry_gain: f32,
        wet: f32,
    ) {
        let tank = &self.settled_tank;
        let [high_filter, low_filter] = tank.filters;
        let excitation = tank.excitation;
        let lo_cut = tank.lo_cut;
        let hi_cut = tank.hi_cut;
        let predelay = tank.predelay;
        let late_delay_whole = tank.late_delay_whole;
        let late_delay_frac = tank.late_delay_frac;
        let spin_scale = tank.spin_scale;
        let spin_step = tank.spin_step;
        let early_base = tank.early_base;
        let early_weight_signed = tank.early_weight_signed;
        let chorus_depth = tank.chorus_depth;
        let chorus_step = tank.chorus_step;
        let line_base = tank.line_base;
        let rotations = tank.rotations;
        let lo_alpha = tank.lo_alpha;
        let one_minus_lo_alpha = tank.one_minus_lo_alpha;
        let hi_alpha = tank.hi_alpha;
        let one_minus_hi_alpha = tank.one_minus_hi_alpha;
        let fb_mid = tank.fb_mid;
        let fb_low_minus_mid = tank.fb_low_minus_mid;
        let fb_high_ratio = tank.fb_high_ratio;
        let fb_norm = tank.fb_norm;
        let allpass_a = tank.allpass_a;
        let allpass_whole = tank.allpass_whole;
        let allpass_frac = tank.allpass_frac;
        let reflect = tank.reflect;
        let diffuse_gain = tank.diffuse;
        let stereo_scale = tank.stereo;

        let s = &mut self.speculative;
        s.silent_frames = 0;
        let input_low = s.input_low;
        let input_high = s.input_high;
        let mut feedback_low = s.feedback_low;
        let mut feedback_high = s.feedback_high;
        let mut spin_phase = s.spin_phase;
        let mut chorus_phase = s.chorus_phase;
        let mut previous = s.previous;
        let mut next = s.next;

        let [in0, in1] = &mut self.inputs;
        let (mut in_cur0, mut in_cur1) = (in0.cursor, in1.cursor);
        let in_buf0 = &mut in0.scratch[..];
        let in_buf1 = &mut in1.scratch[..];
        let in_max0 = (in_buf0.len() - 2) as f32;
        let in_max1 = (in_buf1.len() - 2) as f32;

        let [l0, l1, l2, l3, l4, l5, l6, l7] = &mut self.lines;
        let mut line_cur = [
            l0.cursor, l1.cursor, l2.cursor, l3.cursor, l4.cursor, l5.cursor, l6.cursor, l7.cursor,
        ];
        let mut line_bufs: [&mut [f32]; 8] = [
            &mut l0.scratch[..],
            &mut l1.scratch[..],
            &mut l2.scratch[..],
            &mut l3.scratch[..],
            &mut l4.scratch[..],
            &mut l5.scratch[..],
            &mut l6.scratch[..],
            &mut l7.scratch[..],
        ];
        let line_max: [f32; 8] = std::array::from_fn(|i| (line_bufs[i].len() - 2) as f32);

        let [[ap00, ap01], [ap10, ap11]] = &mut self.allpasses;
        let (mut ap_cur00, mut ap_cur01, mut ap_cur10, mut ap_cur11) =
            (ap00.cursor, ap01.cursor, ap10.cursor, ap11.cursor);
        let ap_buf00 = &mut ap00.scratch[..];
        let ap_buf01 = &mut ap01.scratch[..];
        let ap_buf10 = &mut ap10.scratch[..];
        let ap_buf11 = &mut ap11.scratch[..];

        let has_spin = spin_scale != 0.0;
        let has_chorus = chorus_depth != 0.0;
        let static_early0: [(usize, f32); 8] = if has_spin {
            [(0, 0.0); 8]
        } else {
            std::array::from_fn(|i| {
                let d = (predelay + early_base[i].max(0.0) + 1.0).clamp(1.0, in_max0);
                let wf = d.floor();
                (wf as usize, d - wf)
            })
        };
        let static_early1: [(usize, f32); 8] = if has_spin {
            [(0, 0.0); 8]
        } else {
            std::array::from_fn(|i| {
                let d = (predelay + early_base[i].max(0.0) + 1.0).clamp(1.0, in_max1);
                let wf = d.floor();
                (wf as usize, d - wf)
            })
        };
        let static_line: [(usize, f32); 8] = if has_chorus {
            [(0, 0.0); 8]
        } else {
            std::array::from_fn(|i| {
                let d = line_base[i].clamp(1.0, line_max[i]);
                let wf = d.floor();
                (wf as usize, d - wf)
            })
        };

        let max_in_delay0 = {
            let mut m = late_delay_whole;
            for &base in &early_base {
                let d = (predelay + (base + spin_scale.abs()).max(0.0) + 1.0).clamp(1.0, in_max0);
                m = m.max(d.floor() as usize);
            }
            m
        };
        let max_in_delay1 = {
            let mut m = late_delay_whole;
            for &base in &early_base {
                let d = (predelay + (base + spin_scale.abs()).max(0.0) + 1.0).clamp(1.0, in_max1);
                m = m.max(d.floor() as usize);
            }
            m
        };
        let line_max_delay: [usize; 8] = std::array::from_fn(|i| {
            let d = (line_base[i] + chorus_depth.abs()).clamp(1.0, line_max[i]);
            d.floor() as usize
        });
        let line_min_delay: [usize; 8] = std::array::from_fn(|i| {
            let d = (line_base[i] - chorus_depth.abs()).clamp(1.0, line_max[i]);
            d.floor() as usize
        });

        let mut scratch = ReverbSettledScratch::zeroed();

        let mut low_s0 = [input_low[0][0], input_low[1][0]];
        let mut low_s1 = [input_low[0][1], input_low[1][1]];
        let mut high_s0 = [input_high[0][0], input_high[1][0]];
        let mut high_s1 = [input_high[0][1], input_high[1][1]];

        for chunk in frames.chunks_mut(CHUNK) {
            let n = chunk.len();
            let (spin_sin_bounds, spin_cos_bounds) = if has_spin {
                fill_lfo_trig_chunk(
                    n,
                    &mut spin_phase,
                    spin_step,
                    &mut scratch.spin_sin,
                    &mut scratch.spin_cos,
                    Some(&mut scratch.neg_spin_sin),
                )
            } else {
                advance_lfo_phase_only(n, &mut spin_phase, spin_step);
                (
                    (f32::INFINITY, f32::NEG_INFINITY),
                    (f32::INFINITY, f32::NEG_INFINITY),
                )
            };
            let (chorus_sin_bounds, chorus_cos_bounds) = if has_chorus {
                fill_lfo_trig_chunk(
                    n,
                    &mut chorus_phase,
                    chorus_step,
                    &mut scratch.chorus_sin,
                    &mut scratch.chorus_cos,
                    None,
                )
            } else {
                advance_lfo_phase_only(n, &mut chorus_phase, chorus_step);
                (
                    (f32::INFINITY, f32::NEG_INFINITY),
                    (f32::INFINITY, f32::NEG_INFINITY),
                )
            };

            reverb_stage1_input_filters_stereo(
                chunk,
                n,
                excitation,
                high_filter,
                low_filter,
                lo_cut,
                hi_cut,
                &mut low_s0,
                &mut low_s1,
                &mut high_s0,
                &mut high_s1,
                &mut scratch.clamped_in0,
                &mut scratch.clamped_in1,
                &mut scratch.filtered0,
                &mut scratch.filtered1,
            );

            let neg_spin_sin_bounds = (-spin_sin_bounds.1, -spin_sin_bounds.0);
            if has_spin {
                reverb_stage1_early_and_late::<true>(
                    &scratch.filtered0,
                    n,
                    in_buf0,
                    &mut in_cur0,
                    in_max0,
                    late_delay_whole,
                    late_delay_frac,
                    &scratch.spin_sin,
                    &scratch.spin_cos,
                    spin_sin_bounds,
                    spin_cos_bounds,
                    spin_scale,
                    predelay,
                    &early_base,
                    &early_weight_signed,
                    &static_early0,
                    max_in_delay0,
                    &mut scratch.early0,
                    &mut scratch.late0,
                );
                reverb_stage1_early_and_late::<true>(
                    &scratch.filtered1,
                    n,
                    in_buf1,
                    &mut in_cur1,
                    in_max1,
                    late_delay_whole,
                    late_delay_frac,
                    &scratch.spin_cos,
                    &scratch.neg_spin_sin,
                    spin_cos_bounds,
                    neg_spin_sin_bounds,
                    spin_scale,
                    predelay,
                    &early_base,
                    &early_weight_signed,
                    &static_early1,
                    max_in_delay1,
                    &mut scratch.early1,
                    &mut scratch.late1,
                );
            } else {
                reverb_stage1_early_and_late::<false>(
                    &scratch.filtered0,
                    n,
                    in_buf0,
                    &mut in_cur0,
                    in_max0,
                    late_delay_whole,
                    late_delay_frac,
                    &scratch.spin_sin,
                    &scratch.spin_cos,
                    spin_sin_bounds,
                    spin_cos_bounds,
                    spin_scale,
                    predelay,
                    &early_base,
                    &early_weight_signed,
                    &static_early0,
                    max_in_delay0,
                    &mut scratch.early0,
                    &mut scratch.late0,
                );
                reverb_stage1_early_and_late::<false>(
                    &scratch.filtered1,
                    n,
                    in_buf1,
                    &mut in_cur1,
                    in_max1,
                    late_delay_whole,
                    late_delay_frac,
                    &scratch.spin_cos,
                    &scratch.neg_spin_sin,
                    spin_cos_bounds,
                    neg_spin_sin_bounds,
                    spin_scale,
                    predelay,
                    &early_base,
                    &early_weight_signed,
                    &static_early1,
                    max_in_delay1,
                    &mut scratch.early1,
                    &mut scratch.late1,
                );
            }

            let can_batch_lines = (0..8)
                .all(|i| line_min_delay[i] >= n && line_max_delay[i] + n < line_bufs[i].len());
            if has_chorus {
                reverb_stage2_fdn_tank::<true>(
                    n,
                    &scratch.late0,
                    &scratch.late1,
                    &scratch.chorus_sin,
                    &scratch.chorus_cos,
                    chorus_sin_bounds,
                    chorus_cos_bounds,
                    chorus_depth,
                    &line_base,
                    &line_max,
                    &static_line,
                    can_batch_lines,
                    &mut line_bufs,
                    &mut line_cur,
                    rotations,
                    lo_alpha,
                    one_minus_lo_alpha,
                    hi_alpha,
                    one_minus_hi_alpha,
                    &fb_mid,
                    &fb_low_minus_mid,
                    &fb_high_ratio,
                    &fb_norm,
                    &mut feedback_low,
                    &mut feedback_high,
                    &mut scratch.line_buf,
                    &mut scratch.fdn_lanes0,
                    &mut scratch.fdn_lanes1,
                    &mut scratch.diff0,
                    &mut scratch.diff1,
                );
            } else {
                reverb_stage2_fdn_tank::<false>(
                    n,
                    &scratch.late0,
                    &scratch.late1,
                    &scratch.chorus_sin,
                    &scratch.chorus_cos,
                    chorus_sin_bounds,
                    chorus_cos_bounds,
                    chorus_depth,
                    &line_base,
                    &line_max,
                    &static_line,
                    can_batch_lines,
                    &mut line_bufs,
                    &mut line_cur,
                    rotations,
                    lo_alpha,
                    one_minus_lo_alpha,
                    hi_alpha,
                    one_minus_hi_alpha,
                    &fb_mid,
                    &fb_low_minus_mid,
                    &fb_high_ratio,
                    &fb_norm,
                    &mut feedback_low,
                    &mut feedback_high,
                    &mut scratch.line_buf,
                    &mut scratch.fdn_lanes0,
                    &mut scratch.fdn_lanes1,
                    &mut scratch.diff0,
                    &mut scratch.diff1,
                );
            }

            reverb_stage3_allpass_and_mix(
                chunk,
                &scratch.clamped_in0,
                &scratch.clamped_in1,
                &scratch.early0,
                &scratch.early1,
                &mut scratch.diff0,
                &mut scratch.diff1,
                &mut scratch.ap_scratch,
                ap_buf00,
                &mut ap_cur00,
                ap_buf01,
                &mut ap_cur01,
                ap_buf10,
                &mut ap_cur10,
                ap_buf11,
                &mut ap_cur11,
                allpass_a,
                allpass_whole,
                allpass_frac,
                reflect,
                diffuse_gain,
                stereo_scale,
                dry_gain,
                wet,
                &mut previous,
                &mut next,
            );
        }

        in0.cursor = in_cur0;
        in1.cursor = in_cur1;
        l0.cursor = line_cur[0];
        l1.cursor = line_cur[1];
        l2.cursor = line_cur[2];
        l3.cursor = line_cur[3];
        l4.cursor = line_cur[4];
        l5.cursor = line_cur[5];
        l6.cursor = line_cur[6];
        l7.cursor = line_cur[7];
        ap00.cursor = ap_cur00;
        ap01.cursor = ap_cur01;
        ap10.cursor = ap_cur10;
        ap11.cursor = ap_cur11;

        s.input_low = [[low_s0[0], low_s1[0]], [low_s0[1], low_s1[1]]];
        s.input_high = [[high_s0[0], high_s1[0]], [high_s0[1], high_s1[1]]];
        s.feedback_low = feedback_low;
        s.feedback_high = feedback_high;
        s.spin_phase = spin_phase;
        s.chorus_phase = chorus_phase;
        s.previous = previous;
        s.next = next;

        let count = frames.len();
        for ring in self.rings_mut() {
            ring.record_uncleared_writes(count);
        }
    }
}
