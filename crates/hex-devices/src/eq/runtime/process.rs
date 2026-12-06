use super::*;

const RECIP_TABLE_LEN: usize = 257;
const RECIP_TABLE: [f64; RECIP_TABLE_LEN] = {
    let mut table = [0.0; RECIP_TABLE_LEN];
    let mut i = 1;
    while i < RECIP_TABLE_LEN {
        table[i] = 1.0 / (i as f64);
        i += 1;
    }
    table
};

mod blocks;

#[inline]
fn resolve_contiguous_running_frames(
    clock: &dyn NativeInstrumentClock,
    first_offset: usize,
    len: usize,
) -> Option<(u64, u64)> {
    if let Some(pair) = clock.contiguous_running_frames(first_offset, len) {
        return Some(pair);
    }
    let arr0 = clock.arrangement_frame_at_offset(first_offset)?;
    let perf0 = clock
        .performance_frame_at_offset(first_offset)
        .unwrap_or(arr0);
    arr0.checked_add((len - 1) as u64)?;
    perf0.checked_add((len - 1) as u64)?;
    for i in 1..len {
        let offset = first_offset + i;
        let arr = clock.arrangement_frame_at_offset(offset)?;
        let perf = clock.performance_frame_at_offset(offset).unwrap_or(arr);
        if arr != arr0 + i as u64 || perf != perf0 + i as u64 {
            return None;
        }
    }
    Some((arr0, perf0))
}

#[inline(always)]
fn recip_u16(remaining: u16) -> f64 {
    let idx = usize::from(remaining);
    if idx < RECIP_TABLE_LEN {
        RECIP_TABLE[idx]
    } else {
        1.0 / f64::from(remaining)
    }
}

#[inline(always)]
fn run_stereo_biquad_single(
    working: &mut [[f64; 2]],
    c: Coefficients,
    hl: &mut [f64; 2],
    hr: &mut [f64; 2],
) {
    let mut h0_l = hl[0];
    let mut h1_l = hl[1];
    let mut h0_r = hr[0];
    let mut h1_r = hr[1];
    for frame in working.iter_mut() {
        let x_l = frame[0];
        let y_l = c.b0 * x_l + h0_l;
        h0_l = quiet(c.b1 * x_l - c.a1 * y_l + h1_l);
        h1_l = quiet(c.b2 * x_l - c.a2 * y_l);
        frame[0] = quiet(y_l);

        let x_r = frame[1];
        let y_r = c.b0 * x_r + h0_r;
        h0_r = quiet(c.b1 * x_r - c.a1 * y_r + h1_r);
        h1_r = quiet(c.b2 * x_r - c.a2 * y_r);
        frame[1] = quiet(y_r);
    }
    *hl = [h0_l, h1_l];
    *hr = [h0_r, h1_r];
}

#[inline(always)]
fn run_stereo_biquad_pair(
    working: &mut [[f64; 2]],
    c0: Coefficients,
    hl0: &mut [f64; 2],
    hr0: &mut [f64; 2],
    c1: Coefficients,
    hl1: &mut [f64; 2],
    hr1: &mut [f64; 2],
) {
    let mut h0_l0 = hl0[0];
    let mut h1_l0 = hl0[1];
    let mut h0_r0 = hr0[0];
    let mut h1_r0 = hr0[1];
    let mut h0_l1 = hl1[0];
    let mut h1_l1 = hl1[1];
    let mut h0_r1 = hr1[0];
    let mut h1_r1 = hr1[1];
    for frame in working.iter_mut() {
        let x_l0 = frame[0];
        let y_l0 = c0.b0 * x_l0 + h0_l0;
        h0_l0 = quiet(c0.b1 * x_l0 - c0.a1 * y_l0 + h1_l0);
        h1_l0 = quiet(c0.b2 * x_l0 - c0.a2 * y_l0);
        let x_l1 = quiet(y_l0);
        let y_l1 = c1.b0 * x_l1 + h0_l1;
        h0_l1 = quiet(c1.b1 * x_l1 - c1.a1 * y_l1 + h1_l1);
        h1_l1 = quiet(c1.b2 * x_l1 - c1.a2 * y_l1);
        frame[0] = quiet(y_l1);

        let x_r0 = frame[1];
        let y_r0 = c0.b0 * x_r0 + h0_r0;
        h0_r0 = quiet(c0.b1 * x_r0 - c0.a1 * y_r0 + h1_r0);
        h1_r0 = quiet(c0.b2 * x_r0 - c0.a2 * y_r0);
        let x_r1 = quiet(y_r0);
        let y_r1 = c1.b0 * x_r1 + h0_r1;
        h0_r1 = quiet(c1.b1 * x_r1 - c1.a1 * y_r1 + h1_r1);
        h1_r1 = quiet(c1.b2 * x_r1 - c1.a2 * y_r1);
        frame[1] = quiet(y_r1);
    }
    *hl0 = [h0_l0, h1_l0];
    *hr0 = [h0_r0, h1_r0];
    *hl1 = [h0_l1, h1_l1];
    *hr1 = [h0_r1, h1_r1];
}

#[inline(always)]
fn run_stereo_biquad_triple(
    working: &mut [[f64; 2]],
    c: [Coefficients; 3],
    hl: &mut [[f64; 2]; 3],
    hr: &mut [[f64; 2]; 3],
) {
    let [c0, c1, c2] = c;
    let mut h0_l0 = hl[0][0];
    let mut h1_l0 = hl[0][1];
    let mut h0_r0 = hr[0][0];
    let mut h1_r0 = hr[0][1];
    let mut h0_l1 = hl[1][0];
    let mut h1_l1 = hl[1][1];
    let mut h0_r1 = hr[1][0];
    let mut h1_r1 = hr[1][1];
    let mut h0_l2 = hl[2][0];
    let mut h1_l2 = hl[2][1];
    let mut h0_r2 = hr[2][0];
    let mut h1_r2 = hr[2][1];
    for frame in working.iter_mut() {
        let x_l0 = frame[0];
        let y_l0 = c0.b0 * x_l0 + h0_l0;
        h0_l0 = quiet(c0.b1 * x_l0 - c0.a1 * y_l0 + h1_l0);
        h1_l0 = quiet(c0.b2 * x_l0 - c0.a2 * y_l0);
        let x_l1 = quiet(y_l0);
        let y_l1 = c1.b0 * x_l1 + h0_l1;
        h0_l1 = quiet(c1.b1 * x_l1 - c1.a1 * y_l1 + h1_l1);
        h1_l1 = quiet(c1.b2 * x_l1 - c1.a2 * y_l1);
        let x_l2 = quiet(y_l1);
        let y_l2 = c2.b0 * x_l2 + h0_l2;
        h0_l2 = quiet(c2.b1 * x_l2 - c2.a1 * y_l2 + h1_l2);
        h1_l2 = quiet(c2.b2 * x_l2 - c2.a2 * y_l2);
        frame[0] = quiet(y_l2);

        let x_r0 = frame[1];
        let y_r0 = c0.b0 * x_r0 + h0_r0;
        h0_r0 = quiet(c0.b1 * x_r0 - c0.a1 * y_r0 + h1_r0);
        h1_r0 = quiet(c0.b2 * x_r0 - c0.a2 * y_r0);
        let x_r1 = quiet(y_r0);
        let y_r1 = c1.b0 * x_r1 + h0_r1;
        h0_r1 = quiet(c1.b1 * x_r1 - c1.a1 * y_r1 + h1_r1);
        h1_r1 = quiet(c1.b2 * x_r1 - c1.a2 * y_r1);
        let x_r2 = quiet(y_r1);
        let y_r2 = c2.b0 * x_r2 + h0_r2;
        h0_r2 = quiet(c2.b1 * x_r2 - c2.a1 * y_r2 + h1_r2);
        h1_r2 = quiet(c2.b2 * x_r2 - c2.a2 * y_r2);
        frame[1] = quiet(y_r2);
    }
    hl[0] = [h0_l0, h1_l0];
    hr[0] = [h0_r0, h1_r0];
    hl[1] = [h0_l1, h1_l1];
    hr[1] = [h0_r1, h1_r1];
    hl[2] = [h0_l2, h1_l2];
    hr[2] = [h0_r2, h1_r2];
}

#[derive(Default)]
struct StereoQueue {
    items: [(usize, usize); 3],
    len: usize,
}

impl StereoQueue {
    #[inline]
    fn push(
        &mut self,
        bands: &mut [RuntimeBand],
        working: &mut [[f64; 2]],
        band_idx: usize,
        stage: usize,
    ) {
        self.items[self.len] = (band_idx, stage);
        self.len += 1;
        if self.len == 3 {
            self.flush(bands, working);
        }
    }

    #[inline]
    fn flush(&mut self, bands: &mut [RuntimeBand], working: &mut [[f64; 2]]) {
        match self.len {
            0 => return,
            1 => {
                let (b0, s0) = self.items[0];
                let band = &mut bands[b0];
                let c0 = band.current[s0];
                let [hl, hr] = &mut band.history;
                run_stereo_biquad_single(working, c0, &mut hl[s0], &mut hr[s0]);
            }
            2 => {
                let (b0, s0) = self.items[0];
                let (b1, s1) = self.items[1];
                let c0 = bands[b0].current[s0];
                let c1 = bands[b1].current[s1];
                let mut hl0 = bands[b0].history[0][s0];
                let mut hr0 = bands[b0].history[1][s0];
                let mut hl1 = bands[b1].history[0][s1];
                let mut hr1 = bands[b1].history[1][s1];
                run_stereo_biquad_pair(working, c0, &mut hl0, &mut hr0, c1, &mut hl1, &mut hr1);
                bands[b0].history[0][s0] = hl0;
                bands[b0].history[1][s0] = hr0;
                bands[b1].history[0][s1] = hl1;
                bands[b1].history[1][s1] = hr1;
            }
            _ => {
                let (b0, s0) = self.items[0];
                let (b1, s1) = self.items[1];
                let (b2, s2) = self.items[2];
                let c = [
                    bands[b0].current[s0],
                    bands[b1].current[s1],
                    bands[b2].current[s2],
                ];
                let mut hl = [
                    bands[b0].history[0][s0],
                    bands[b1].history[0][s1],
                    bands[b2].history[0][s2],
                ];
                let mut hr = [
                    bands[b0].history[1][s0],
                    bands[b1].history[1][s1],
                    bands[b2].history[1][s2],
                ];
                run_stereo_biquad_triple(working, c, &mut hl, &mut hr);
                bands[b0].history[0][s0] = hl[0];
                bands[b0].history[1][s0] = hr[0];
                bands[b1].history[0][s1] = hl[1];
                bands[b1].history[1][s1] = hr[1];
                bands[b2].history[0][s2] = hl[2];
                bands[b2].history[1][s2] = hr[2];
            }
        }
        self.len = 0;
    }
}

#[inline]
fn run_stereo_ramping_single(working: &mut [[f64; 2]], band: &mut RuntimeBand) {
    let mut c = band.current[0];
    let target = band.target[0];
    let mut rem = band.remaining;
    let mut h0_l = band.history[0][0][0];
    let mut h1_l = band.history[0][0][1];
    let mut h0_r = band.history[1][0][0];
    let mut h1_r = band.history[1][0][1];
    let sub_len = working.len();
    let ramp_frames = usize::from(rem).min(sub_len);
    for frame in &mut working[..ramp_frames] {
        let t = recip_u16(rem);
        c.b0 += (target.b0 - c.b0) * t;
        c.b1 += (target.b1 - c.b1) * t;
        c.b2 += (target.b2 - c.b2) * t;
        c.a1 += (target.a1 - c.a1) * t;
        c.a2 += (target.a2 - c.a2) * t;
        rem -= 1;
        if rem == 0 {
            c = target;
        }
        let x_l = frame[0];
        let y_l = c.b0 * x_l + h0_l;
        h0_l = quiet(c.b1 * x_l - c.a1 * y_l + h1_l);
        h1_l = quiet(c.b2 * x_l - c.a2 * y_l);
        frame[0] = quiet(y_l);

        let x_r = frame[1];
        let y_r = c.b0 * x_r + h0_r;
        h0_r = quiet(c.b1 * x_r - c.a1 * y_r + h1_r);
        h1_r = quiet(c.b2 * x_r - c.a2 * y_r);
        frame[1] = quiet(y_r);
    }
    if ramp_frames < sub_len {
        for frame in &mut working[ramp_frames..] {
            let x_l = frame[0];
            let y_l = c.b0 * x_l + h0_l;
            h0_l = quiet(c.b1 * x_l - c.a1 * y_l + h1_l);
            h1_l = quiet(c.b2 * x_l - c.a2 * y_l);
            frame[0] = quiet(y_l);

            let x_r = frame[1];
            let y_r = c.b0 * x_r + h0_r;
            h0_r = quiet(c.b1 * x_r - c.a1 * y_r + h1_r);
            h1_r = quiet(c.b2 * x_r - c.a2 * y_r);
            frame[1] = quiet(y_r);
        }
    }
    band.current[0] = c;
    if rem == 0 {
        band.current = band.target;
    }
    band.remaining = rem;
    band.history[0][0] = [h0_l, h1_l];
    band.history[1][0] = [h0_r, h1_r];
}

#[inline]
fn run_stereo_ramping_pair(working: &mut [[f64; 2]], b0: &mut RuntimeBand, b1: &mut RuntimeBand) {
    let mut c0 = b0.current[0];
    let t0 = b0.target[0];
    let mut c1 = b1.current[0];
    let t1 = b1.target[0];
    let mut rem = b0.remaining;
    let mut h0_l0 = b0.history[0][0][0];
    let mut h1_l0 = b0.history[0][0][1];
    let mut h0_r0 = b0.history[1][0][0];
    let mut h1_r0 = b0.history[1][0][1];
    let mut h0_l1 = b1.history[0][0][0];
    let mut h1_l1 = b1.history[0][0][1];
    let mut h0_r1 = b1.history[1][0][0];
    let mut h1_r1 = b1.history[1][0][1];
    for frame in working.iter_mut() {
        let t = recip_u16(rem);
        c0.b0 += (t0.b0 - c0.b0) * t;
        c0.b1 += (t0.b1 - c0.b1) * t;
        c0.b2 += (t0.b2 - c0.b2) * t;
        c0.a1 += (t0.a1 - c0.a1) * t;
        c0.a2 += (t0.a2 - c0.a2) * t;
        c1.b0 += (t1.b0 - c1.b0) * t;
        c1.b1 += (t1.b1 - c1.b1) * t;
        c1.b2 += (t1.b2 - c1.b2) * t;
        c1.a1 += (t1.a1 - c1.a1) * t;
        c1.a2 += (t1.a2 - c1.a2) * t;
        rem -= 1;

        let x_l0 = frame[0];
        let y_l0 = c0.b0 * x_l0 + h0_l0;
        h0_l0 = quiet(c0.b1 * x_l0 - c0.a1 * y_l0 + h1_l0);
        h1_l0 = quiet(c0.b2 * x_l0 - c0.a2 * y_l0);
        let x_l1 = quiet(y_l0);
        let y_l1 = c1.b0 * x_l1 + h0_l1;
        h0_l1 = quiet(c1.b1 * x_l1 - c1.a1 * y_l1 + h1_l1);
        h1_l1 = quiet(c1.b2 * x_l1 - c1.a2 * y_l1);
        frame[0] = quiet(y_l1);

        let x_r0 = frame[1];
        let y_r0 = c0.b0 * x_r0 + h0_r0;
        h0_r0 = quiet(c0.b1 * x_r0 - c0.a1 * y_r0 + h1_r0);
        h1_r0 = quiet(c0.b2 * x_r0 - c0.a2 * y_r0);
        let x_r1 = quiet(y_r0);
        let y_r1 = c1.b0 * x_r1 + h0_r1;
        h0_r1 = quiet(c1.b1 * x_r1 - c1.a1 * y_r1 + h1_r1);
        h1_r1 = quiet(c1.b2 * x_r1 - c1.a2 * y_r1);
        frame[1] = quiet(y_r1);
    }
    b0.current[0] = c0;
    b1.current[0] = c1;
    b0.remaining = rem;
    b1.remaining = rem;
    b0.history[0][0] = [h0_l0, h1_l0];
    b0.history[1][0] = [h0_r0, h1_r0];
    b1.history[0][0] = [h0_l1, h1_l1];
    b1.history[1][0] = [h0_r1, h1_r1];
}

impl EqRuntime {
    /// Control-side storage observation: inline runtime bytes plus committed
    /// and preallocated rollback heap slices.
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        let committed = std::mem::size_of_val(self.bands.as_ref())
            .checked_add(std::mem::size_of_val(self.mode_fade.bands.as_ref()))?;
        let scratch = std::mem::size_of_val(self.rollback.bands.as_ref()).checked_add(
            std::mem::size_of_val(self.rollback.mode_fade.bands.as_ref()),
        )?;
        Some((EQ_RUNTIME_BYTES, [committed, scratch]))
    }

    pub(super) fn snapshot_scalars(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & EQ_DIRTY_SCALARS) == 0 {
            self.rollback.last_frame = self.last_frame;
            self.rollback.fallback_frame = self.fallback_frame;
            self.rollback.refresh_target = self.refresh_target;
            self.rollback.live_override_mask = self.live_override_mask;
            self.rollback.gain = self.gain;
            self.rollback.mode = self.mode;
            self.rollback.effective_enabled = self.effective_enabled;
            self.rollback.effective_banks = self.effective_banks;
            self.rollback.pristine = self.pristine;
            self.rollback.dirty_flags |= EQ_DIRTY_SCALARS;
        }
    }

    pub(super) fn snapshot_band(&mut self, index: usize) {
        let bit = 1_u64 << index;
        if self.rollback.open && (self.rollback.dirty_bands & bit) == 0 {
            self.rollback.bands[index] = self.bands[index];
            self.rollback.dirty_bands |= bit;
        }
    }

    pub(super) fn snapshot_all_bands(&mut self) {
        if !self.rollback.open {
            return;
        }
        let count = self.bands.len();
        for index in 0..count {
            self.snapshot_band(index);
        }
    }

    pub(super) fn snapshot_audition(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & EQ_DIRTY_AUDITION) == 0 {
            self.rollback.audition = self.audition;
            self.rollback.audition_request = self.audition_request;
            self.rollback.audition_mix = self.audition_mix;
            self.rollback.audition_history = self.audition_history;
            self.rollback.dirty_flags |= EQ_DIRTY_AUDITION;
        }
    }

    pub(super) fn snapshot_mode_fade(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & EQ_DIRTY_MODE_FADE) == 0 {
            self.rollback.mode_fade.copy_from(&self.mode_fade);
            self.rollback.dirty_flags |= EQ_DIRTY_MODE_FADE;
        }
    }

    pub(super) fn is_quiescent_live(&self) -> bool {
        !self.mode_fade.is_active()
            && self.audition.is_none()
            && self.audition_request.is_none()
            && self.audition_mix == 0.0
            && self
                .bands
                .iter()
                .all(|b| b.history.iter().flatten().flatten().all(|v| *v == 0.0))
            && self
                .audition_history
                .iter()
                .flatten()
                .flatten()
                .all(|v| *v == 0.0)
    }

    pub(super) fn mode_is_automated(&self) -> bool {
        self.configuration
            .parameters
            .first()
            .is_some_and(|grant| grant.descriptor.id == MODE)
    }
    pub(super) fn select_routing(&mut self, target: u8, discontinuity: bool) {
        if discontinuity || (self.pristine && self.mode_is_automated()) {
            if self.mode != target {
                self.snapshot_scalars();
                self.snapshot_audition();
                self.audition = None;
                self.audition_request = None;
                self.audition_mix = 0.0;
                self.audition_history = [[[0.0; 2]; 4]; 2];
                self.refresh_target = true;
            }
            if self.mode != target {
                self.snapshot_scalars();
                self.mode = target;
            }
            if self.pristine && self.mode_is_automated() && self.mode_fade.is_active() {
                self.snapshot_mode_fade();
                self.mode_fade.clear();
            }
            return;
        }
        // One frozen outgoing branch. New readings coalesce while occupied;
        // the first frame after its fade samples the latest current target.
        if self.mode == target || self.mode_fade.is_active() {
            return;
        }
        self.snapshot_mode_fade();
        self.snapshot_scalars();
        self.snapshot_all_bands();
        self.snapshot_audition();
        self.mode_fade.capture(
            Routing {
                mode: self.mode,
                nodes: &self.configuration.nodes,
                bands: &self.bands,
                banks: &self.effective_banks,
                audition: self.audition,
                audition_mix: self.audition_mix,
                audition_history: &self.audition_history,
                gain: self.gain,
            },
            self.sample_rate,
        );
        self.mode = target;
        for band in &mut self.bands {
            band.history = [[[0.0; 2]; 4]; 2];
        }
        self.audition = None;
        self.audition_request = None;
        self.audition_mix = 0.0;
        self.audition_history = [[[0.0; 2]; 4]; 2];
        // Routing is independent of node coefficients. Keep their existing
        // target cadence and in-flight trajectories through a mode switch.
    }
}

pub(super) fn stages_used(stages: &BandStages) -> u8 {
    // Always run one section so even an identity band applies the existing
    // finite-value and denormal law. Further untouched identity sections
    // have zero history and would repeat that same operation.
    stages
        .iter()
        .rposition(|stage| *stage != Coefficients::IDENTITY)
        .map_or(1, |index| (index + 1) as u8)
}

pub(super) fn filter(mut input: f64, stages: &[Coefficients], history: &mut [[f64; 2]]) -> f64 {
    for (c, h) in stages.iter().zip(history) {
        input = c.process_tdf2_with_floor(input, h, hex_dsp::POWER_FLOOR);
    }
    input
}
pub(super) fn bank(mode: u8, channel: usize) -> u8 {
    match mode {
        1 => 1 + channel as u8,
        2 => 3 + channel as u8,
        _ => 0,
    }
}
