use super::{
    CanonicalValue, DeviceAutomationTarget, Error, NativeParameterAutomation,
    ParameterAutomationBlock, ParameterDescriptor, ParameterId, ParameterValue, PreparedLaneSource,
    advance_point_cursor, interpolate_curve_normalized,
};

impl ParameterAutomationBlock<'_> {
    /// Apply the other coordinate of a live instrument gesture to the same block.
    pub fn set_second_parameter(
        &mut self,
        input: super::NativeTransientValue,
    ) -> Result<(), Error> {
        let super::NativeTransientValue::Parameter { value, .. } = input else {
            return Err(Error::InvalidDescriptor);
        };
        if self
            .input
            .is_some_and(|(target, _)| target == input.target())
        {
            return Err(Error::InvalidDescriptor);
        }
        self.program.validate_input(input)?;
        self.second_input = Some((input.target(), CanonicalValue::Provider(value)));
        Ok(())
    }

    fn provider_input(&self, target: DeviceAutomationTarget) -> Option<CanonicalValue> {
        self.input
            .filter(|(id, _)| *id == target)
            .or_else(|| self.second_input.filter(|(id, _)| *id == target))
            .map(|(_, value)| value)
    }

    fn clockless_lane_value(&self, index: usize) -> Option<ParameterValue> {
        if let Some(input) =
            self.provider_input(DeviceAutomationTarget::Parameter(self.program.ids[index]))
        {
            input.provider()
        } else {
            None
        }
    }

    fn constant_lane_value_in_range(
        &self,
        index: usize,
        min_beat: u64,
        max_beat: u64,
    ) -> Option<Option<ParameterValue>> {
        if let Some(input) =
            self.provider_input(DeviceAutomationTarget::Parameter(self.program.ids[index]))
        {
            return Some(input.provider());
        }
        if self.editing(index) {
            return None;
        }
        let constant = self.constant_canonical_in_range(index, min_beat, max_beat)?;
        Some(constant.and_then(CanonicalValue::provider))
    }
}

impl NativeParameterAutomation for ParameterAutomationBlock<'_> {
    fn is_live_transient_override(&self, parameter: ParameterId) -> bool {
        self.provider_input(DeviceAutomationTarget::Parameter(parameter))
            .is_some()
    }

    fn parameter_ids(&self) -> &[ParameterId] {
        self.program.parameter_ids()
    }

    fn guarantees_valid_values(&self, descriptors: &[ParameterDescriptor], frames: usize) -> bool {
        if frames > self.frames {
            return false;
        }
        for (target, input) in [self.input, self.second_input].into_iter().flatten() {
            let DeviceAutomationTarget::Parameter(input_id) = target else {
                continue;
            };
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
        if let Some(input) = self.provider_input(DeviceAutomationTarget::Parameter(parameter)) {
            return input.provider();
        }
        let index = self.program.ids.binary_search(&parameter).ok()?;
        self.external_value(index, DeviceAutomationTarget::Parameter(parameter), offset)
            .or_else(|| {
                self.provider_at(
                    index,
                    self.clock?.arrangement_beat_at_offset(offset)?,
                    offset,
                )
            })?
            .provider()
    }

    fn normalized_value_at(&self, parameter: ParameterId, offset: usize) -> Option<f32> {
        if offset >= self.frames {
            return None;
        }
        let target = DeviceAutomationTarget::Parameter(parameter);
        if self.provider_input(target).is_some() {
            return None;
        }
        let index = self.program.ids.binary_search(&parameter).ok()?;
        self.external_normalized(target, offset).or_else(|| {
            self.edited_normalized(
                index,
                self.clock?.arrangement_beat_at_offset(offset)?,
                offset,
            )
        })
    }

    fn fill_normalized_slice(&self, parameter: ParameterId, output: &mut [Option<f32>]) -> bool {
        let target = DeviceAutomationTarget::Parameter(parameter);
        if self.provider_input(target).is_some() {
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
        if self.editing(index) {
            for (offset, slot) in output[..valid_len].iter_mut().enumerate() {
                *slot = self.normalized_value_at(parameter, offset);
            }
            return true;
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
            let next = advance_point_cursor(points, beat, &mut cursor, &mut last_beat);
            if next == 0 {
                *slot = points.first().map(|p| p.point.normalized);
                continue;
            }
            let left = &points[next - 1];
            *slot = match points.get(next) {
                Some(right) if !left.point.step && !discrete && beat != left.point.beat_raw => {
                    interpolate_curve_normalized(&lane.mapping, left, right, beat)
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
        if let Some(input) = self.provider_input(target) {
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
        if self.editing(index) {
            for (offset, slot) in output[..valid_len].iter_mut().enumerate() {
                *slot = self.value_at(parameter, offset);
            }
            return Ok(());
        }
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
        // Single-segment fast path when monotonic beat range stays inside one segment.
        if !has_external
            && !has_touch
            && valid_len > 0
            && let Some(clock) = self.clock
            && let Some((min_beat, max_beat)) = clock.arrangement_beat_range(0, valid_len)
        {
            match curve_points {
                None | Some((None, None)) => {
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
                                let left_val = left.canonical.provider();
                                let mapping = lane.mapping;
                                for (offset, slot) in output[..valid_len].iter_mut().enumerate() {
                                    let Some(beat) = clock.arrangement_beat_at_offset(offset)
                                    else {
                                        *slot = None;
                                        continue;
                                    };
                                    if beat == left.point.beat_raw {
                                        *slot = left_val;
                                    } else {
                                        *slot = interpolate_curve_normalized(
                                            &mapping, left, right, beat,
                                        )
                                        .and_then(|norm| mapping.value(norm).ok())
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
                    .provider_at(index, beat, offset)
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
            let next = advance_point_cursor(points, beat, &mut cursor, &mut last_beat);
            if next == 0 {
                *slot = points.first().and_then(|p| p.canonical.provider());
                continue;
            }
            let left = &points[next - 1];
            *slot = match points.get(next) {
                Some(right) if !left.point.step && !discrete && beat != left.point.beat_raw => {
                    interpolate_curve_normalized(&lane.mapping, left, right, beat)
                        .and_then(|norm| lane.mapping.value(norm).ok())
                        .and_then(CanonicalValue::provider)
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
        let has_input = self.input.is_some() || self.second_input.is_some();
        let has_external = self.external.is_some();
        if !has_input && !has_external {
            let Some(beat) = beat else {
                output.fill(None);
                return Ok(());
            };
            for (index, slot) in output.iter_mut().enumerate() {
                *slot = self
                    .provider_at(index, beat, offset)
                    .and_then(CanonicalValue::provider);
            }
            return Ok(());
        }
        for (index, slot) in output.iter_mut().enumerate() {
            *slot = if let Some(input) =
                self.provider_input(DeviceAutomationTarget::Parameter(self.program.ids[index]))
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
                    .or_else(|| beat.and_then(|beat| self.provider_at(index, beat, offset)))
                    .and_then(CanonicalValue::provider)
            };
        }
        Ok(())
    }
}
