use super::*;

enum BeatSample<'a> {
    Point(&'a PreparedParameterAutomationPoint),
    Constant {
        normalized: f32,
        canonical: CanonicalValue,
    },
    Interpolated {
        lane: &'a PreparedParameterAutomationLane,
        normalized: f32,
    },
}

pub struct ParameterAutomationBlock<'a> {
    pub(super) program: &'a PreparedParameterAutomation,
    pub(super) clock: Option<&'a dyn NativeInstrumentClock>,
    pub(super) frames: usize,
    pub(super) input: Option<(DeviceAutomationTarget, CanonicalValue)>,
    pub(super) external: Option<&'a dyn ExternalParameterAutomation>,
}
impl ParameterAutomationBlock<'_> {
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
        let lane = self.program.lanes.get(index)?;
        if !lane.touch.is_empty() {
            let spans = self.program.touch.get(lane.touch.clone())?;
            if min_beat == max_beat {
                return Some(
                    self.value_at_beat(index, min_beat)
                        .and_then(CanonicalValue::host_bypass)
                        .unwrap_or(default_bypassed),
                );
            }
            let pos = spans.partition_point(|span| span.end_beat <= min_beat);
            if spans
                .get(pos)
                .is_some_and(|span| span.start_beat <= max_beat)
            {
                return None;
            }
        }
        match &lane.source {
            PreparedLaneSource::BaseFallback => Some(default_bypassed),
            PreparedLaneSource::Curve {
                constant: Some(value),
                ..
            } => Some(value.host_bypass().unwrap_or(default_bypassed)),
            PreparedLaneSource::Curve {
                points,
                constant: None,
            } => {
                if min_beat == max_beat {
                    return Some(
                        self.value_at_beat(index, min_beat)
                            .and_then(CanonicalValue::host_bypass)
                            .unwrap_or(default_bypassed),
                    );
                }
                let points = self.program.points.get(points.clone())?;
                let next_min = points.partition_point(|p| p.point.beat_raw <= min_beat);
                let next_max = points.partition_point(|p| p.point.beat_raw <= max_beat);
                if next_min != next_max {
                    return None;
                }
                if next_min == 0 {
                    Some(
                        points
                            .first()
                            .and_then(|p| p.canonical.host_bypass())
                            .unwrap_or(default_bypassed),
                    )
                } else {
                    let left = &points[next_min - 1];
                    match points.get(next_min) {
                        Some(right)
                            if !left.point.step
                                && !lane.mapping.discrete()
                                && left.point.normalized != right.point.normalized =>
                        {
                            None
                        }
                        _ => Some(left.canonical.host_bypass().unwrap_or(default_bypassed)),
                    }
                }
            }
        }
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
        let index = match target {
            DeviceAutomationTarget::HostInputGain => self.program.host_input?,
            DeviceAutomationTarget::HostOutputGain => self.program.host_output?,
            DeviceAutomationTarget::HostBypass
            | DeviceAutomationTarget::Parameter(_)
            | DeviceAutomationTarget::Vst3 { .. } => {
                return None;
            }
        };
        self.external_value(index, target, offset)
            .or_else(|| self.value_at_beat(index, self.clock?.arrangement_beat_at_offset(offset)?))?
            .host_gain()
    }
    fn external_normalized(&self, target: DeviceAutomationTarget, offset: usize) -> Option<f32> {
        let external = self.external?;
        external.targets().binary_search(&target).ok()?;
        Some(external.value_at(target, offset)?.get())
    }
    fn evaluate_at_beat(&self, index: usize, beat: u64) -> Option<BeatSample<'_>> {
        let lane = self.program.lanes.get(index)?;
        if !lane.touch.is_empty() {
            let spans = self.program.touch.get(lane.touch.clone())?;
            let next = spans.partition_point(|span| span.start_beat <= beat);
            if let Some(span) = next.checked_sub(1).and_then(|i| spans.get(i))
                && beat < span.end_beat
            {
                let steps = self.program.points.get(span.points.clone())?;
                let point = steps.partition_point(|point| point.point.beat_raw <= beat);
                return steps.get(point.checked_sub(1)?).map(BeatSample::Point);
            }
        }
        let PreparedLaneSource::Curve { points, constant } = &lane.source else {
            return None;
        };
        let points = self.program.points.get(points.clone())?;
        if let Some(value) = constant {
            return Some(BeatSample::Constant {
                normalized: points.first()?.point.normalized,
                canonical: *value,
            });
        }
        let next = points.partition_point(|point| point.point.beat_raw <= beat);
        if next == 0 {
            return points.first().map(BeatSample::Point);
        }
        let left = points.get(next - 1)?;
        match points.get(next) {
            Some(right)
                if !left.point.step && !lane.mapping.discrete() && beat != left.point.beat_raw =>
            {
                let span = right.point.beat_raw.checked_sub(left.point.beat_raw)?;
                let elapsed = beat.checked_sub(left.point.beat_raw)?;
                let shaped = curve_shape(
                    elapsed as f64 / span as f64,
                    left.point.curve_tension_millis,
                );
                let normalized = (f64::from(left.point.normalized)
                    + (f64::from(right.point.normalized) - f64::from(left.point.normalized))
                        * shaped) as f32;
                Some(BeatSample::Interpolated { lane, normalized })
            }
            _ => Some(BeatSample::Point(left)),
        }
    }
    fn normalized_at_beat(&self, index: usize, beat: u64) -> Option<f32> {
        match self.evaluate_at_beat(index, beat)? {
            BeatSample::Point(point) => Some(point.point.normalized),
            BeatSample::Constant { normalized, .. } => Some(normalized),
            BeatSample::Interpolated { normalized, .. } => Some(normalized),
        }
    }
    fn external_value(
        &self,
        index: usize,
        target: DeviceAutomationTarget,
        offset: usize,
    ) -> Option<CanonicalValue> {
        let normalized = self.external_normalized(target, offset)?;
        self.program
            .lanes
            .get(index)?
            .mapping
            .value(normalized)
            .ok()
    }
    fn value_at_beat(&self, index: usize, beat: u64) -> Option<CanonicalValue> {
        match self.evaluate_at_beat(index, beat)? {
            BeatSample::Point(point) => Some(point.canonical),
            BeatSample::Constant { canonical, .. } => Some(canonical),
            BeatSample::Interpolated { lane, normalized } => lane.mapping.value(normalized).ok(),
        }
    }
    fn clockless_lane_value(&self, index: usize) -> Option<ParameterValue> {
        if let Some((input_target, input)) = self.input
            && input_target == DeviceAutomationTarget::Parameter(self.program.ids[index])
        {
            input.provider()
        } else {
            None
        }
    }
    /// Returns `Some(constant_value)` if lane `index` evaluates to an identical
    /// `Option<ParameterValue>` across all beats in `min_beat..=max_beat`.
    fn constant_lane_value_in_range(
        &self,
        index: usize,
        min_beat: u64,
        max_beat: u64,
    ) -> Option<Option<ParameterValue>> {
        if let Some((input_target, input)) = self.input
            && input_target == DeviceAutomationTarget::Parameter(self.program.ids[index])
        {
            return Some(input.provider());
        }
        let lane = self.program.lanes.get(index)?;
        if !lane.touch.is_empty() {
            let spans = self.program.touch.get(lane.touch.clone())?;
            if min_beat == max_beat {
                return Some(
                    self.value_at_beat(index, min_beat)
                        .and_then(CanonicalValue::provider),
                );
            }
            let pos = spans.partition_point(|span| span.end_beat <= min_beat);
            if spans
                .get(pos)
                .is_some_and(|span| span.start_beat <= max_beat)
            {
                return None;
            }
        }
        match &lane.source {
            PreparedLaneSource::BaseFallback => Some(None),
            PreparedLaneSource::Curve {
                constant: Some(value),
                ..
            } => Some(value.provider()),
            PreparedLaneSource::Curve {
                points,
                constant: None,
            } => {
                if min_beat == max_beat {
                    return Some(
                        self.value_at_beat(index, min_beat)
                            .and_then(CanonicalValue::provider),
                    );
                }
                let points = self.program.points.get(points.clone())?;
                let next_min = points.partition_point(|p| p.point.beat_raw <= min_beat);
                let next_max = points.partition_point(|p| p.point.beat_raw <= max_beat);
                if next_min != next_max {
                    return None;
                }
                if next_min == 0 {
                    Some(points.first().and_then(|p| p.canonical.provider()))
                } else {
                    let left = &points[next_min - 1];
                    match points.get(next_min) {
                        Some(right)
                            if !left.point.step
                                && !lane.mapping.discrete()
                                && left.point.normalized != right.point.normalized =>
                        {
                            None
                        }
                        _ => Some(left.canonical.provider()),
                    }
                }
            }
        }
    }
}
impl NativeParameterAutomation for ParameterAutomationBlock<'_> {
    fn parameter_ids(&self) -> &[ParameterId] {
        self.program.parameter_ids()
    }
    fn guarantees_valid_values(&self, descriptors: &[ParameterDescriptor], frames: usize) -> bool {
        if frames > self.frames {
            return false;
        }
        if let Some((DeviceAutomationTarget::Parameter(input_id), input)) = self.input {
            let Ok(index) = descriptors.binary_search_by_key(&input_id, |d| d.id) else {
                return false;
            };
            let Some(value) = input.provider() else {
                return false;
            };
            if descriptors[index].validate(value).is_err() {
                return false;
            }
        }
        self.program
            .ids
            .iter()
            .zip(&self.program.lanes)
            .all(|(id, lane)| {
                descriptors
                    .binary_search_by_key(id, |d| d.id)
                    .ok()
                    .is_some_and(|index| lane.mapping.matches_descriptor(descriptors[index]))
            })
    }
    fn value_at(&self, parameter: ParameterId, offset: usize) -> Option<ParameterValue> {
        if offset >= self.frames {
            return None;
        }
        if let Some((input_target, input)) = self.input
            && input_target == DeviceAutomationTarget::Parameter(parameter)
        {
            return input.provider();
        }
        let index = self.program.ids.binary_search(&parameter).ok()?;
        self.external_value(index, DeviceAutomationTarget::Parameter(parameter), offset)
            .or_else(|| self.value_at_beat(index, self.clock?.arrangement_beat_at_offset(offset)?))?
            .provider()
    }
    fn normalized_value_at(&self, parameter: ParameterId, offset: usize) -> Option<f32> {
        if offset >= self.frames {
            return None;
        }
        let target = DeviceAutomationTarget::Parameter(parameter);
        if self
            .input
            .is_some_and(|(input_target, _)| input_target == target)
        {
            return None;
        }
        let index = self.program.ids.binary_search(&parameter).ok()?;
        self.external_normalized(target, offset).or_else(|| {
            self.normalized_at_beat(index, self.clock?.arrangement_beat_at_offset(offset)?)
        })
    }
    fn fill_normalized_slice(&self, parameter: ParameterId, output: &mut [Option<f32>]) -> bool {
        let target = DeviceAutomationTarget::Parameter(parameter);
        if self
            .input
            .is_some_and(|(input_target, _)| input_target == target)
        {
            return false;
        }
        let Ok(index) = self.program.ids.binary_search(&parameter) else {
            output.fill(None);
            return true;
        };
        let Some(lane) = self.program.lanes.get(index) else {
            output.fill(None);
            return true;
        };
        let valid_len = output.len().min(self.frames);
        if valid_len < output.len() {
            output[valid_len..].fill(None);
        }
        let has_external = self
            .external
            .is_some_and(|ext| ext.targets().binary_search(&target).is_ok());
        let has_touch = !lane.touch.is_empty();
        let curve_points = match &lane.source {
            PreparedLaneSource::Curve { points, constant } => {
                let slice = self.program.points.get(points.clone());
                Some((slice, constant.is_some()))
            }
            PreparedLaneSource::BaseFallback => None,
        };
        // Fast cursor-tracked beat walk avoids O(log P) binary search per sample.
        let mut cursor = 0usize;
        let mut last_beat: Option<u64> = None;
        let discrete = lane.mapping.discrete();
        for (offset, slot) in output[..valid_len].iter_mut().enumerate() {
            if has_external
                && let Some(ext) = self.external
                && let Some(val) = ext.value_at(target, offset)
            {
                *slot = Some(val.get());
                continue;
            }
            let Some(beat) = self
                .clock
                .and_then(|c| c.arrangement_beat_at_offset(offset))
            else {
                *slot = None;
                continue;
            };
            if has_touch {
                *slot = self.normalized_at_beat(index, beat);
                continue;
            }
            let Some((Some(points), is_constant)) = curve_points else {
                *slot = None;
                continue;
            };
            if is_constant {
                *slot = points.first().map(|p| p.point.normalized);
                continue;
            }
            let next = if last_beat.is_some_and(|prev| beat >= prev) {
                while cursor < points.len() && points[cursor].point.beat_raw <= beat {
                    cursor += 1;
                }
                cursor
            } else {
                cursor = points.partition_point(|p| p.point.beat_raw <= beat);
                cursor
            };
            last_beat = Some(beat);
            if next == 0 {
                *slot = points.first().map(|p| p.point.normalized);
                continue;
            }
            let left = &points[next - 1];
            *slot = match points.get(next) {
                Some(right) if !left.point.step && !discrete && beat != left.point.beat_raw => {
                    let span = right.point.beat_raw.saturating_sub(left.point.beat_raw);
                    if span == 0 {
                        Some(left.point.normalized)
                    } else {
                        let elapsed = beat.saturating_sub(left.point.beat_raw);
                        let shaped = curve_shape(
                            elapsed as f64 / span as f64,
                            left.point.curve_tension_millis,
                        );
                        Some(
                            (f64::from(left.point.normalized)
                                + (f64::from(right.point.normalized)
                                    - f64::from(left.point.normalized))
                                    * shaped) as f32,
                        )
                    }
                }
                _ => Some(left.point.normalized),
            };
        }
        true
    }
    fn fill_values(
        &self,
        parameter: ParameterId,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), Error> {
        let valid_len = output.len().min(self.frames);
        if valid_len < output.len() {
            output[valid_len..].fill(None);
        }
        let target = DeviceAutomationTarget::Parameter(parameter);
        if let Some((input_target, input)) = self.input
            && input_target == target
        {
            output[..valid_len].fill(input.provider());
            return Ok(());
        }
        let Ok(index) = self.program.ids.binary_search(&parameter) else {
            output[..valid_len].fill(None);
            return Ok(());
        };
        let Some(lane) = self.program.lanes.get(index) else {
            output[..valid_len].fill(None);
            return Ok(());
        };
        // Fast path: constant curve without external/touch maps zero times per block.
        let has_external = self
            .external
            .is_some_and(|ext| ext.targets().binary_search(&target).is_ok());
        if !has_external
            && lane.touch.is_empty()
            && let PreparedLaneSource::Curve {
                constant: Some(constant),
                ..
            } = lane.source
        {
            let value = constant.provider();
            if self
                .clock
                .and_then(|c| c.arrangement_beat_range(0, valid_len))
                .is_some()
            {
                output[..valid_len].fill(value);
                return Ok(());
            }
            for (offset, slot) in output[..valid_len].iter_mut().enumerate() {
                *slot = if self
                    .clock
                    .and_then(|c| c.arrangement_beat_at_offset(offset))
                    .is_some()
                {
                    value
                } else {
                    None
                };
            }
            return Ok(());
        }
        let has_touch = !lane.touch.is_empty();
        let curve_points = match &lane.source {
            PreparedLaneSource::Curve { points, constant } => {
                Some((self.program.points.get(points.clone()), *constant))
            }
            PreparedLaneSource::BaseFallback => None,
        };
        // Single-segment fast path: when the clock provides a monotonic beat range
        // across `0..valid_len` and the curve stays within one segment (no external
        // or touch overrides), avoid per-sample cursor/branch overhead while keeping
        // bit-exact parity with `value_at`.
        if !has_external
            && !has_touch
            && valid_len > 0
            && let Some(clock) = self.clock
            && let Some((min_beat, max_beat)) = clock.arrangement_beat_range(0, valid_len)
        {
            match curve_points {
                None => {
                    output[..valid_len].fill(None);
                    return Ok(());
                }
                Some((_, Some(value))) => {
                    output[..valid_len].fill(value.provider());
                    return Ok(());
                }
                Some((Some(points), None)) => {
                    let next_min = points.partition_point(|p| p.point.beat_raw <= min_beat);
                    let next_max = points.partition_point(|p| p.point.beat_raw <= max_beat);
                    if next_min == next_max {
                        if next_min == 0 {
                            output[..valid_len]
                                .fill(points.first().and_then(|p| p.canonical.provider()));
                            return Ok(());
                        }
                        let left = &points[next_min - 1];
                        let discrete = lane.mapping.discrete();
                        match points.get(next_min) {
                            Some(right)
                                if !left.point.step
                                    && !discrete
                                    && left.point.normalized != right.point.normalized =>
                            {
                                let left_beat = left.point.beat_raw;
                                let span = right.point.beat_raw.saturating_sub(left_beat);
                                if span == 0 {
                                    output[..valid_len].fill(left.canonical.provider());
                                    return Ok(());
                                }
                                let span_f64 = span as f64;
                                let left_norm = f64::from(left.point.normalized);
                                let delta_norm = f64::from(right.point.normalized) - left_norm;
                                let tension = left.point.curve_tension_millis;
                                let mapping = lane.mapping;
                                let left_val = left.canonical.provider();
                                for (offset, slot) in output[..valid_len].iter_mut().enumerate() {
                                    let Some(beat) = clock.arrangement_beat_at_offset(offset)
                                    else {
                                        *slot = None;
                                        continue;
                                    };
                                    if beat == left_beat {
                                        *slot = left_val;
                                    } else {
                                        let elapsed = beat.saturating_sub(left_beat);
                                        let shaped =
                                            curve_shape(elapsed as f64 / span_f64, tension);
                                        let normalized = (left_norm + delta_norm * shaped) as f32;
                                        *slot = mapping
                                            .value(normalized)
                                            .ok()
                                            .and_then(CanonicalValue::provider);
                                    }
                                }
                                return Ok(());
                            }
                            _ => {
                                output[..valid_len].fill(left.canonical.provider());
                                return Ok(());
                            }
                        }
                    }
                }
                Some((None, None)) => {
                    output[..valid_len].fill(None);
                    return Ok(());
                }
            }
        }
        let mut cursor = 0usize;
        let mut last_beat: Option<u64> = None;
        let discrete = lane.mapping.discrete();
        for (offset, slot) in output[..valid_len].iter_mut().enumerate() {
            if has_external && let Some(val) = self.external_value(index, target, offset) {
                *slot = val.provider();
                continue;
            }
            let Some(beat) = self
                .clock
                .and_then(|c| c.arrangement_beat_at_offset(offset))
            else {
                *slot = None;
                continue;
            };
            if has_touch {
                *slot = self
                    .value_at_beat(index, beat)
                    .and_then(CanonicalValue::provider);
                continue;
            }
            let Some((Some(points), constant)) = curve_points else {
                *slot = None;
                continue;
            };
            if let Some(value) = constant {
                *slot = value.provider();
                continue;
            }
            let next = if last_beat.is_some_and(|prev| beat >= prev) {
                while cursor < points.len() && points[cursor].point.beat_raw <= beat {
                    cursor += 1;
                }
                cursor
            } else {
                cursor = points.partition_point(|p| p.point.beat_raw <= beat);
                cursor
            };
            last_beat = Some(beat);
            if next == 0 {
                *slot = points.first().and_then(|p| p.canonical.provider());
                continue;
            }
            let left = &points[next - 1];
            *slot = match points.get(next) {
                Some(right) if !left.point.step && !discrete && beat != left.point.beat_raw => {
                    let span = right.point.beat_raw.saturating_sub(left.point.beat_raw);
                    if span == 0 {
                        left.canonical.provider()
                    } else {
                        let elapsed = beat.saturating_sub(left.point.beat_raw);
                        let shaped = curve_shape(
                            elapsed as f64 / span as f64,
                            left.point.curve_tension_millis,
                        );
                        let normalized = (f64::from(left.point.normalized)
                            + (f64::from(right.point.normalized)
                                - f64::from(left.point.normalized))
                                * shaped) as f32;
                        lane.mapping
                            .value(normalized)
                            .ok()
                            .and_then(CanonicalValue::provider)
                    }
                }
                _ => left.canonical.provider(),
            };
        }
        Ok(())
    }
    fn constant_block_values(
        &self,
        frames: usize,
        output: &mut [Option<ParameterValue>],
    ) -> Result<bool, Error> {
        if output.len() != self.program.ids.len() {
            return Err(Error::InvalidParameterValue);
        }
        if frames == 0 || frames > self.frames || self.external.is_some() {
            return Ok(false);
        }
        let Some(clock) = self.clock else {
            for (index, slot) in output.iter_mut().enumerate() {
                *slot = self.clockless_lane_value(index);
            }
            return Ok(true);
        };
        let Some((min_beat, max_beat)) = clock.arrangement_beat_range(0, frames) else {
            return Ok(false);
        };
        for (index, slot) in output.iter_mut().enumerate() {
            let Some(constant) = self.constant_lane_value_in_range(index, min_beat, max_beat)
            else {
                return Ok(false);
            };
            *slot = constant;
        }
        Ok(true)
    }
    fn classify_block_lanes(
        &self,
        frames: usize,
        output: &mut [Option<ParameterValue>],
        is_constant: &mut [bool],
    ) -> Result<(), Error> {
        let len = self.program.ids.len();
        if output.len() != len || is_constant.len() != len {
            return Err(Error::InvalidParameterValue);
        }
        if frames == 0 || frames > self.frames || self.external.is_some() {
            is_constant.fill(false);
            return Ok(());
        }
        let Some(clock) = self.clock else {
            for (index, (slot, flag)) in output.iter_mut().zip(is_constant.iter_mut()).enumerate() {
                *slot = self.clockless_lane_value(index);
                *flag = true;
            }
            return Ok(());
        };
        let Some((min_beat, max_beat)) = clock.arrangement_beat_range(0, frames) else {
            is_constant.fill(false);
            return Ok(());
        };
        for (index, (slot, flag)) in output.iter_mut().zip(is_constant.iter_mut()).enumerate() {
            if let Some(constant) = self.constant_lane_value_in_range(index, min_beat, max_beat) {
                *slot = constant;
                *flag = true;
            } else {
                *flag = false;
            }
        }
        Ok(())
    }
    fn values_at(&self, offset: usize, output: &mut [Option<ParameterValue>]) -> Result<(), Error> {
        if output.len() != self.program.ids.len() || offset >= self.frames {
            return Err(Error::InvalidParameterValue);
        }
        let beat = self
            .clock
            .and_then(|clock| clock.arrangement_beat_at_offset(offset));
        let has_input = self.input.is_some();
        let has_external = self.external.is_some();
        if !has_input && !has_external {
            let Some(beat) = beat else {
                output.fill(None);
                return Ok(());
            };
            for (index, slot) in output.iter_mut().enumerate() {
                *slot = self
                    .value_at_beat(index, beat)
                    .and_then(CanonicalValue::provider);
            }
            return Ok(());
        }
        for (index, slot) in output.iter_mut().enumerate() {
            *slot = if let Some((input_target, input)) = self.input
                && input_target == DeviceAutomationTarget::Parameter(self.program.ids[index])
            {
                input.provider()
            } else {
                let external = if has_external {
                    self.external_value(
                        index,
                        DeviceAutomationTarget::Parameter(self.program.ids[index]),
                        offset,
                    )
                } else {
                    None
                };
                external
                    .or_else(|| beat.and_then(|beat| self.value_at_beat(index, beat)))
                    .and_then(CanonicalValue::provider)
            };
        }
        Ok(())
    }
}
