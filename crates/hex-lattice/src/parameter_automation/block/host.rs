use super::{
    CanonicalValue, DeviceAutomationTarget, HostGain, Mapping, NormalizedAutomationValue,
    ParameterAutomationBlock, PreparedLaneSource, PreparedParameterAutomationPoint,
    advance_point_cursor, interpolate_curve_normalized,
};

/// Forward-scanning cursor for automated host input/output gain blocks.
/// Avoids per-sample binary searches on monotonic clocks and caches `(millidb, linear)`
/// so adjacent samples quantizing to the same integer millidB skip `powf`.
pub(crate) struct HostGainCursor<'a> {
    block: &'a ParameterAutomationBlock<'a>,
    target: DeviceAutomationTarget,
    base: f32,
    input_linear: Option<f32>,
    lane_index: Option<usize>,
    has_external: bool,
    has_touch: bool,
    curve_points: Option<(
        &'a [PreparedParameterAutomationPoint],
        Option<CanonicalValue>,
    )>,
    cursor: usize,
    last_beat: Option<u64>,
    last_millidb: Option<i32>,
    last_linear: f32,
}

impl HostGainCursor<'_> {
    fn linear_for_normalized(&mut self, normalized: f32) -> Option<f32> {
        let gain = HostGain::from_normalized(normalized).ok()?;
        let millidb = gain.millidb();
        if self.last_millidb == Some(millidb) {
            return Some(self.last_linear);
        }
        let linear = gain.linear();
        self.last_millidb = Some(millidb);
        self.last_linear = linear;
        Some(linear)
    }

    /// Evaluate the exact linear host gain at `offset`, falling back to `base`.
    pub(crate) fn next_linear(&mut self, offset: usize) -> f32 {
        if offset >= self.block.frames {
            return self.base;
        }
        if let Some(linear) = self.input_linear {
            return linear;
        }
        let Some(index) = self.lane_index else {
            return self.base;
        };
        if self.has_external
            && let Some(ext) = self.block.external
            && let Some(val) = ext.value_at(self.target, offset)
        {
            return self.linear_for_normalized(val.get()).unwrap_or(self.base);
        }
        let Some(beat) = self
            .block
            .clock
            .and_then(|clock| clock.arrangement_beat_at_offset(offset))
        else {
            return self.base;
        };
        if self.has_touch {
            return self
                .block
                .value_at_beat(index, beat)
                .and_then(CanonicalValue::host_gain)
                .map_or(self.base, |(_, linear)| linear);
        }
        let Some((points, constant)) = self.curve_points else {
            return self.base;
        };
        if let Some(value) = constant {
            return value.host_gain().map_or(self.base, |(_, linear)| linear);
        }
        let next = advance_point_cursor(points, beat, &mut self.cursor, &mut self.last_beat);
        if next == 0 {
            return points
                .first()
                .and_then(|p| p.canonical.host_gain())
                .map_or(self.base, |(_, linear)| linear);
        }
        let left = &points[next - 1];
        match points.get(next) {
            Some(right) if !left.point.step && beat != left.point.beat_raw => {
                if let Some(normalized) =
                    interpolate_curve_normalized(&Mapping::HostGain, left, right, beat)
                {
                    self.linear_for_normalized(normalized).unwrap_or(self.base)
                } else {
                    self.base
                }
            }
            _ => left
                .canonical
                .host_gain()
                .map_or(self.base, |(_, linear)| linear),
        }
    }
}

impl ParameterAutomationBlock<'_> {
    fn host_gain_lane_index(&self, target: DeviceAutomationTarget) -> Option<usize> {
        match target {
            DeviceAutomationTarget::HostInputGain => self.program.host_input,
            DeviceAutomationTarget::HostOutputGain => self.program.host_output,
            DeviceAutomationTarget::HostBypass
            | DeviceAutomationTarget::Parameter(_)
            | DeviceAutomationTarget::Vst3 { .. } => None,
        }
    }

    /// Native host gain in linear amplitude units, from the same exact integer
    /// HostGain conversion used by base state. Missing origin uses base fallback.
    pub fn host_gain_at(&self, target: DeviceAutomationTarget, offset: usize) -> Option<f32> {
        self.host_gain_frame(target, offset)
            .map(|(_, linear)| linear)
    }

    /// Host trim in normalized dB space before millidB rounding. This uses the
    /// same host target, precedence and clock as the linear amplitude read.
    pub fn host_gain_normalized_at(
        &self,
        target: DeviceAutomationTarget,
        offset: usize,
    ) -> Option<NormalizedAutomationValue> {
        self.host_gain_frame(target, offset)
            .map(|(normalized, _)| normalized)
    }

    /// Returns `Some(linear)` when the effective host gain for `target` is constant
    /// across all `0..self.frames`, avoiding per-sample evaluation in `RuntimeEntry`.
    pub fn host_gain_constant_in_block(
        &self,
        target: DeviceAutomationTarget,
        default_linear: f32,
    ) -> Option<f32> {
        if self.frames == 0 {
            return Some(default_linear);
        }
        if let Some((input_target, input)) = self.input
            && input_target == target
        {
            return Some(
                input
                    .host_gain()
                    .map_or(default_linear, |(_, linear)| linear),
            );
        }
        let Some(index) = self.host_gain_lane_index(target) else {
            return Some(default_linear);
        };
        if self
            .external
            .is_some_and(|ext| ext.targets().binary_search(&target).is_ok())
        {
            return None;
        }
        let Some(clock) = self.clock else {
            return Some(default_linear);
        };
        let (min_beat, max_beat) = clock.arrangement_beat_range(0, self.frames)?;
        let constant = self.constant_canonical_in_range(index, min_beat, max_beat)?;
        Some(
            constant
                .and_then(CanonicalValue::host_gain)
                .map_or(default_linear, |(_, linear)| linear),
        )
    }

    /// Build a zero-allocation forward cursor for a ramping or varying host-gain block.
    pub(crate) fn host_gain_cursor(
        &self,
        target: DeviceAutomationTarget,
        base: f32,
    ) -> HostGainCursor<'_> {
        let input_linear = self.input.and_then(|(input_target, input)| {
            (input_target == target).then(|| input.host_gain().map_or(base, |(_, linear)| linear))
        });
        let lane_index = self.host_gain_lane_index(target);
        let has_external = self
            .external
            .is_some_and(|ext| ext.targets().binary_search(&target).is_ok());
        let (has_touch, curve_points) = lane_index
            .and_then(|index| self.program.lanes.get(index))
            .map_or((false, None), |lane| {
                let curve = match &lane.source {
                    PreparedLaneSource::Curve { points, constant } => self
                        .program
                        .points
                        .get(points.clone())
                        .map(|slice| (slice, *constant)),
                    PreparedLaneSource::BaseFallback => None,
                };
                (!lane.touch.is_empty(), curve)
            });
        HostGainCursor {
            block: self,
            target,
            base,
            input_linear,
            lane_index,
            has_external,
            has_touch,
            curve_points,
            cursor: 0,
            last_beat: None,
            last_millidb: None,
            last_linear: base,
        }
    }

    /// Host-owned device bypass automation (`true` = bypassed, `false` = active).
    /// Returns `None` when no `HostBypass` lane/input is active or content origin
    /// is unavailable; callers fall back to static authored `bypassed`.
    pub fn host_bypass_at(&self, offset: usize) -> Option<bool> {
        if offset >= self.frames {
            return None;
        }
        if let Some((input_target, input)) = self.input
            && input_target == DeviceAutomationTarget::HostBypass
        {
            return input.host_bypass();
        }
        let index = self.program.host_bypass?;
        self.external_value(index, DeviceAutomationTarget::HostBypass, offset)
            .or_else(|| self.value_at_beat(index, self.clock?.arrangement_beat_at_offset(offset)?))?
            .host_bypass()
    }

    /// Returns `Some(bypassed)` when the effective host-bypass state is constant
    /// across all `0..self.frames`, avoiding per-sample binary searches in
    /// `RuntimeEntry`. Returns `None` when per-sample evaluation is required.
    pub fn host_bypass_constant_in_block(&self, default_bypassed: bool) -> Option<bool> {
        if self.frames == 0 {
            return Some(default_bypassed);
        }
        if let Some((input_target, input)) = self.input
            && input_target == DeviceAutomationTarget::HostBypass
        {
            return Some(input.host_bypass().unwrap_or(default_bypassed));
        }
        let Some(index) = self.program.host_bypass else {
            return Some(default_bypassed);
        };
        if self.external.is_some_and(|ext| {
            ext.targets()
                .binary_search(&DeviceAutomationTarget::HostBypass)
                .is_ok()
        }) {
            return None;
        }
        let Some(clock) = self.clock else {
            return Some(default_bypassed);
        };
        let (min_beat, max_beat) = clock.arrangement_beat_range(0, self.frames)?;
        let constant = self.constant_canonical_in_range(index, min_beat, max_beat)?;
        Some(
            constant
                .and_then(CanonicalValue::host_bypass)
                .unwrap_or(default_bypassed),
        )
    }

    fn host_gain_frame(
        &self,
        target: DeviceAutomationTarget,
        offset: usize,
    ) -> Option<(NormalizedAutomationValue, f32)> {
        if offset >= self.frames {
            return None;
        }
        if let Some((input_target, input)) = self.input
            && input_target == target
        {
            return input.host_gain();
        }
        let index = self.host_gain_lane_index(target)?;
        self.external_value(index, target, offset)
            .or_else(|| self.value_at_beat(index, self.clock?.arrangement_beat_at_offset(offset)?))?
            .host_gain()
    }
}
