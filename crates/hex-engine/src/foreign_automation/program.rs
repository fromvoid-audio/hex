use super::*;

impl Program {
    pub(super) fn prepare_arrangement_source(
        lanes: &[DeviceAutomation],
        source: hex_lattice::foreign::ForeignAutomationSource<'_>,
        tempo: &TempoMap,
        region: Option<hex_project::LoopRegion>,
        instrument: bool,
    ) -> Result<Option<Self>, Invalid> {
        let frames = source.quantum_frames;
        if instrument {
            let profile = QuantumProfile::for_arrangement_instrument(frames, region);
            return Self::prepare_source(lanes, source, tempo, profile);
        }
        if region.is_none_or(|region| !region.enabled()) {
            // Disabling retains delayed old loop origins. Enabling a loop may
            // add a wrap while the original worker still has a partial quantum.
            let retained = QuantumProfile::arrangement_with_loop(frames, region).with_one_wrap();
            match Self::prepare_source(lanes, source, tempo, retained) {
                // A project already saved with its loop disabled can contain
                // denser automation than an enabled loop could have admitted.
                Err(AUTOMATION_POINT_LIMIT) => {}
                result => return result,
            }
        }
        Self::prepare_source(
            lanes,
            source,
            tempo,
            QuantumProfile::arrangement(frames, region),
        )
    }

    pub(super) fn prepare_source(
        lanes: &[DeviceAutomation],
        source: hex_lattice::foreign::ForeignAutomationSource<'_>,
        tempo: &TempoMap,
        profile: QuantumProfile,
    ) -> Result<Option<Self>, Invalid> {
        if source.unpersisted_parameters.len() > MAX_TARGETS
            || source
                .unpersisted_parameters
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
            || source.parameters.len() > MAX_TARGETS
            || source
                .parameters
                .windows(2)
                .any(|pair| pair[0].id >= pair[1].id)
            || source.unpersisted_parameters.iter().any(|&raw_id| {
                source
                    .parameters
                    .binary_search_by_key(&raw_id, |parameter| parameter.id)
                    .is_err()
            })
        {
            return Err(Invalid(
                "invalid foreign automation unpersisted parameter set",
            ));
        }
        if source.dense_parameters.is_empty() {
            return Self::prepare_with_unpersisted(
                lanes,
                source.class,
                source.parameters,
                source.unpersisted_parameters,
                tempo,
                profile,
            );
        }
        if source.dense_parameters.len() > hex_lattice::foreign::MAX_FOREIGN_MODULATION_TARGETS
            || source
                .dense_parameters
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
            || source.dense_parameters.iter().any(|&raw_id| {
                !source
                    .parameters
                    .iter()
                    .any(|parameter| parameter.id == raw_id && parameter.steps == 0)
                    || lanes.iter().any(|lane| {
                        lane.is_reading()
                            && lane.target == (DeviceAutomationTarget::Vst3 { parameter: raw_id })
                    })
            })
        {
            return Err(Invalid(
                "dense vst3 modulation conflicts with the authored queue",
            ));
        }
        // Dense lanes already supply their raw IDs at every sample. Other
        // metadata keeps its original sparse authored or static-base path.
        let mut sparse = [ParameterCapability {
            id: 0,
            steps: 0,
            normalized_base_bits: 0,
        }; MAX_TARGETS];
        let mut count = 0;
        for &parameter in source.parameters.iter().filter(|parameter| {
            source
                .dense_parameters
                .binary_search(&parameter.id)
                .is_err()
        }) {
            sparse[count] = parameter;
            count += 1;
        }
        let mut sparse_unpersisted = [0u32; MAX_TARGETS];
        let mut unpersisted_count = 0;
        for &raw_id in source
            .unpersisted_parameters
            .iter()
            .filter(|&&raw_id| source.dense_parameters.binary_search(&raw_id).is_err())
        {
            sparse_unpersisted[unpersisted_count] = raw_id;
            unpersisted_count += 1;
        }
        Self::prepare_with_unpersisted(
            lanes,
            source.class,
            &sparse[..count],
            &sparse_unpersisted[..unpersisted_count],
            tempo,
            profile,
        )
    }

    /// Compile authored read and exact canonical bases for the armed source.
    /// Parameters outside authored read receive constant SDK bases; stepped
    /// authored parameters use quantized holds. Every point shares the same
    /// physical quantum budget and origin-run admission.
    pub fn prepare(
        lanes: &[DeviceAutomation],
        class: [u8; 16],
        capabilities: &[ParameterCapability],
        tempo: &TempoMap,
        profile: QuantumProfile,
    ) -> Result<Option<Self>, Invalid> {
        Self::prepare_with_unpersisted(lanes, class, capabilities, &[], tempo, profile)
    }

    fn prepare_with_unpersisted(
        lanes: &[DeviceAutomation],
        class: [u8; 16],
        capabilities: &[ParameterCapability],
        unpersisted: &[u32],
        tempo: &TempoMap,
        profile: QuantumProfile,
    ) -> Result<Option<Self>, Invalid> {
        if class == [0; 16]
            || profile.frames == 0
            || profile.frames > MAX_QUANTUM_FRAMES
            || profile.max_runs == 0
            || profile.max_runs > profile.frames
            || profile.max_traversals == 0
            || profile.max_traversals > profile.max_runs
            || capabilities.windows(2).any(|pair| pair[0].id >= pair[1].id)
            || capabilities.iter().any(|parameter| {
                let value = f64::from_bits(parameter.normalized_base_bits);
                !value.is_finite() || !(0.0..=1.0).contains(&value)
            })
        {
            return Err(Invalid("invalid foreign automation admission profile"));
        }
        hex_project::validate_device_automation(lanes).map_err(|error| Invalid(error.0))?;
        let authored = lanes.iter().filter_map(|lane| match lane.target {
            DeviceAutomationTarget::Vst3 { parameter } if lane.is_reading() => {
                Some((parameter, lane))
            }
            _ => None,
        });
        for (id, lane) in authored.clone() {
            if lane.vst3_class != Some(class) {
                return Err(Invalid("foreign automation differs from the loaded class"));
            }
            if capabilities
                .binary_search_by_key(&id, |parameter| parameter.id)
                .is_err()
            {
                return Err(Invalid("foreign automation parameter is unavailable"));
            }
        }
        if capabilities.is_empty() {
            return Ok(None);
        }
        if capabilities.len() > MAX_TARGETS {
            return Err(Invalid("vst3 automation exceeds the armed parameter limit"));
        }
        let mut prepared = Vec::new();
        prepared
            .try_reserve_exact(capabilities.len())
            .map_err(|_| Invalid("could not reserve foreign automation lanes"))?;
        let mut arrangement_budget = 0;
        let mut physical_budget = 0;
        for parameter in capabilities {
            let id = parameter.id;
            let authored_lane = authored
                .clone()
                .find_map(|(candidate, lane)| (candidate == id).then_some(lane));
            let has_authored_points = authored_lane.is_some_and(|lane| !lane.points.is_empty());
            let has_touch = authored_lane.is_some_and(|lane| !lane.touch.is_empty());
            if !has_authored_points && !has_touch && unpersisted.binary_search(&id).is_ok() {
                continue;
            }
            let knots = if let Some(lane) = authored_lane.filter(|lane| !lane.points.is_empty()) {
                prepare_knots(&lane.points, parameter.steps, tempo)?
            } else {
                let mut knots = Vec::new();
                knots
                    .try_reserve_exact(1)
                    .map_err(|_| Invalid("could not reserve foreign canonical base"))?;
                knots.push(Knot {
                    frame: 0,
                    value: f64::from_bits(parameter.normalized_base_bits),
                    linear: false,
                    tension_millis: 0,
                });
                knots
            };
            let overlay = authored_lane
                .map(|lane| touch::Overlay::prepare(&lane.touch, &knots, parameter.steps, tempo))
                .transpose()?
                .flatten();
            let (arrangement_points, physical_points) = if let Some(overlay) = &overlay {
                overlay.point_bounds(profile)
            } else if knots.len() == 1 {
                // The SDK retains a constant value across slices and origin runs.
                (1, 1)
            } else {
                authored_point_bounds(&knots, profile)
            };
            arrangement_budget += arrangement_points;
            physical_budget += physical_points;
            prepared.push(Lane {
                id,
                knots,
                overlay,
                previewable: has_authored_points && !has_touch && parameter.steps == 0,
            });
        }
        let shared_peak = arrangement_budget > MAX_POINTS;
        if shared_peak && !sparse::fits(&prepared, profile, None)? {
            return Err(AUTOMATION_POINT_LIMIT);
        }
        Ok(Some(Self {
            shared_peak,
            lanes: prepared,
            profile,
            // A seek can splice another origin into a partially staged quantum.
            // Check the actual output against the entire fixed queue in that
            // case. The PCM caller stages the queue and discards it on failure.
            point_budget: physical_budget.min(MAX_POINTS),
        }))
    }

    pub fn point_budget(&self) -> usize {
        self.point_budget
    }

    /// Retained lane, knot and touch-overlay allocation bytes. The outer owner accounts for
    /// its own inline or boxed storage separately.
    pub fn backing_bytes(&self) -> Option<usize> {
        self.lanes.iter().try_fold(
            self.lanes
                .capacity()
                .checked_mul(std::mem::size_of::<Lane>())?,
            |size, lane| {
                size.checked_add(
                    lane.knots
                        .capacity()
                        .checked_mul(std::mem::size_of::<Knot>())?,
                )?
                .checked_add(
                    lane.overlay
                        .as_ref()
                        .map_or(Some(0), touch::Overlay::backing_bytes)?,
                )
            },
        )
    }

    /// Fill caller-owned storage in physical frame order. The SDK interpolates
    /// between points for one parameter. Points on both sides of each adjacent
    /// discontinuity prevent an unintended ramp. Missing origins emit nothing.
    /// A missing span requires an SDK slice cut before chasing again. Constant
    /// lanes need only one value at the first valid origin: the SDK retains it
    /// across slices, wraps and missing spans within this physical quantum.
    pub fn render_quantum(
        &self,
        origins: &[Option<u64>],
        slice_cuts: &[u16],
        output: &mut [ForeignParameterPoint],
    ) -> Result<usize, Invalid> {
        self.render(origins, slice_cuts, output, None)
    }

    fn render(
        &self,
        origins: &[Option<u64>],
        slice_cuts: &[u16],
        output: &mut [ForeignParameterPoint],
        preview: Option<&ForeignCurve>,
    ) -> Result<usize, Invalid> {
        if origins.len() != usize::from(self.profile.frames)
            || output.len() < self.point_budget
            || slice_cuts.windows(2).any(|pair| pair[0] >= pair[1])
            || slice_cuts.first() == Some(&0)
            || slice_cuts
                .last()
                .is_some_and(|&cut| cut >= self.profile.frames)
        {
            return Err(Invalid(
                "foreign automation quantum differs from its admission",
            ));
        }

        let mut run_count = 0;
        for (index, origin) in origins.iter().enumerate() {
            if origin.is_none() {
                continue;
            }
            let cut = slice_cuts.binary_search(&(index as u16)).is_ok();
            if index > 0 && origins[index - 1].is_none() && !cut {
                return Err(Invalid(
                    "foreign automation origin resumed without a slice cut",
                ));
            }
            if cut || index == 0 || !continuous(origins[index - 1], *origin) {
                run_count += 1;
            }
        }
        if run_count > self.profile.max_runs {
            return Err(Invalid("foreign automation origin runs exceed admission"));
        }

        let output = &mut output[..self.point_budget];
        let first_origin = origins.iter().position(Option::is_some);
        // A held Arrangement value survives SDK slices regardless of how
        // much room happens to remain in the worker packet.
        let compact_holds = self.shared_peak || self.profile.max_runs > self.profile.max_traversals;
        let mut opening = true;
        let mut count = 0;
        let mut start = 0;
        while start < origins.len() {
            let Some(origin) = origins[start] else {
                start += 1;
                continue;
            };
            let mut end = start + 1;
            while end < origins.len()
                && continuous(origins[end - 1], origins[end])
                && slice_cuts.binary_search(&(end as u16)).is_err()
            {
                end += 1;
            }
            let jump = compact_holds && sparse::jump_after(origins, start, end, origin);
            for lane in &self.lanes {
                let knots = Knots {
                    base: &lane.knots,
                    edit: preview.filter(|p| p.parameter() == lane.id),
                };
                if lane.knots.len() == 1 && lane.overlay.is_none() {
                    if first_origin == Some(start) {
                        lane.emit(start, knots.at(0).value, output, &mut count)?;
                    }
                } else if compact_holds
                    && lane.overlay.is_none()
                    && let Some(value) = knots.held_value(origin, start, origins.len())
                {
                    // A held value persists across SDK timing cuts, just like
                    // a canonical base. Guard both sides of any origin jump
                    // so the plug-in cannot interpolate across the wrap.
                    if opening {
                        lane.emit(start, value, output, &mut count)?;
                    }
                    if jump && (!opening || end > start + 1) {
                        lane.emit(end - 1, value, output, &mut count)?;
                    }
                } else {
                    lane.render_run(knots, start, end, origin, output, &mut count)?;
                }
            }
            opening = jump;
            start = end;
        }
        output[..count].sort_unstable_by_key(|point| (point.frame, point.id));
        Ok(count)
    }
}

impl hex_lattice::foreign::ForeignAutomationProgram for Program {
    fn same_curves_on_control(&self, other: &dyn std::any::Any) -> bool {
        other.downcast_ref::<Self>() == Some(self)
    }

    fn prepare_curve(&self, parameter: u32, knots: &[Knot]) -> Option<ForeignCurve> {
        let lane = self
            .lanes
            .iter()
            .find(|lane| lane.id == parameter && lane.previewable)?;
        let curve = ForeignCurve::between(parameter, &lane.knots, knots)?;
        // Both normal traversals and arbitrary physical cuts must still fit
        // the immutable program's original reservation.
        let (old, physical) = authored_point_bounds(&lane.knots, self.profile);
        let (new, required) = authored_point_bounds(knots, self.profile);
        if new > old || required > physical {
            return None;
        }
        if self.shared_peak
            && !sparse::fits(&self.lanes, self.profile, Some((parameter, knots))).ok()?
        {
            return None;
        }
        Some(curve)
    }

    fn render_curve(
        &self,
        curve: &ForeignCurve,
        origins: &[Option<u64>],
        cuts: &[u16],
        output: &mut [ForeignParameterPoint],
    ) -> Result<usize, DeviceContractError> {
        if !self
            .lanes
            .iter()
            .any(|lane| lane.id == curve.parameter() && lane.previewable && curve.fits(&lane.knots))
        {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        self.render(origins, cuts, output, Some(curve))
            .map_err(|_| DeviceContractError::ForeignProcessingFailed)
    }

    fn quantum_point_budget(&self) -> Option<usize> {
        Some(self.point_budget())
    }

    fn render_quantum(
        &self,
        origins: &[Option<u64>],
        slice_cuts: &[u16],
        output: &mut [ForeignParameterPoint],
    ) -> Result<usize, hex_lattice_contract::DeviceContractError> {
        self.render_quantum(origins, slice_cuts, output)
            .map_err(|_| hex_lattice_contract::DeviceContractError::ForeignProcessingFailed)
    }
}

fn continuous(previous: Option<u64>, next: Option<u64>) -> bool {
    previous
        .and_then(|frame| frame.checked_add(1))
        .is_some_and(|frame| Some(frame) == next)
}

pub(super) fn knot_reservation(points: &[AutomationPoint], tempo: &TempoMap) -> Option<usize> {
    points.windows(2).try_fold(points.len(), |count, pair| {
        if pair[0].outgoing == AutomationInterpolation::Step || pair[0].beat == pair[1].beat {
            return Some(count);
        }
        let markers = tempo.points();
        let start = markers.partition_point(|marker| marker.beat() <= pair[0].beat);
        let end = markers.partition_point(|marker| marker.beat() < pair[1].beat);
        count.checked_add(end.checked_sub(start)?)
    })
}

pub(crate) fn prepare_knots(
    points: &[AutomationPoint],
    steps: u32,
    tempo: &TempoMap,
) -> Result<Vec<Knot>, Invalid> {
    let mut knots = Vec::<Knot>::new();
    let capacity = if steps == 0 {
        knot_reservation(points, tempo).ok_or(Invalid("foreign automation knot count overflow"))?
    } else {
        points.len()
    };
    knots
        .try_reserve_exact(capacity)
        .map_err(|_| Invalid("could not reserve foreign automation knots"))?;
    let mut push = |beat, value, linear, tension_millis, coincident: bool| -> Result<(), Invalid> {
        let frame = tempo
            .beat_to_frame(beat)
            .map_err(|error| Invalid(error.0))?;
        let knot = Knot {
            frame,
            value,
            linear,
            tension_millis,
        };
        if let Some(last) = knots
            .last_mut()
            .filter(|last| last.frame == frame && !coincident)
        {
            *last = knot;
        } else {
            knots.push(knot);
        }
        Ok(())
    };
    for (index, point) in points.iter().enumerate() {
        let value = f64::from(point.value.get());
        let next = points.get(index + 1);
        let continuous_seg = steps == 0
            && point.outgoing != AutomationInterpolation::Step
            && next.is_some_and(|next| next.beat > point.beat);
        let value = if steps == 0 {
            value
        } else {
            let steps = f64::from(steps);
            (value * steps).round() / steps
        };
        let coincident = index > 0 && points[index - 1].beat == point.beat;
        let markers = tempo.points();
        let split_markers = if continuous_seg && let Some(next) = next {
            let first = markers.partition_point(|marker| marker.beat() <= point.beat);
            let end = markers.partition_point(|marker| marker.beat() < next.beat);
            &markers[first..end]
        } else {
            &[]
        };
        // If no tempo markers split this segment, preserve exact curve tension on
        // the single frame span; across tempo changes, sample curve values at each
        // tempo marker and connect piecewise linearly.
        let tension = if split_markers.is_empty() {
            point.outgoing.curve_tension_millis()
        } else {
            0
        };
        push(point.beat, value, continuous_seg, tension, coincident)?;
        if continuous_seg && let Some(next) = next {
            for marker in split_markers {
                let fraction = (marker.beat().raw() - point.beat.raw()) as f64
                    / (next.beat.raw() - point.beat.raw()) as f64;
                let marker_value =
                    point
                        .outgoing
                        .interpolate(value, f64::from(next.value.get()), fraction);
                push(marker.beat(), marker_value, true, 0, false)?;
            }
        }
    }
    Ok(knots)
}

fn authored_point_bounds(knots: &[Knot], profile: QuantumProfile) -> (usize, usize) {
    // Two endpoints per run (also needed across adjacent origin jumps).
    // An interior corner costs one point, plus one for the old value just
    // before a step. A sliding window bounds those costs for any run.
    let view = Knots {
        base: knots,
        edit: None,
    };
    let cost = |index: usize| 1 + usize::from(view.step_before(index).is_some());
    let mut first = 0;
    let mut window = 0;
    let mut most_interior = 0;
    for (index, knot) in knots.iter().enumerate() {
        window += cost(index);
        while knot.frame - knots[first].frame >= u64::from(profile.frames) {
            window -= cost(first);
            first += 1;
        }
        most_interior = most_interior.max(window);
    }
    profile.point_bounds(most_interior)
}

pub(super) fn touch_point_bounds(
    frames: impl Iterator<Item = u64> + Clone,
    profile: QuantumProfile,
) -> (usize, usize) {
    // Each SDK/origin run has two endpoint points. Every interior cut adds
    // at most two more. Splitting a traversal into SDK runs does not repeat
    // the cuts; a wrap can revisit them. Bound each traversal using one
    // sliding window as wide as the physical quantum.
    let mut first = frames.clone().peekable();
    let mut window = 0usize;
    let mut most_knots = 0;
    for frame in frames {
        window += 1;
        while first
            .peek()
            .is_some_and(|&start| frame - start >= u64::from(profile.frames))
        {
            first.next();
            window -= 1;
        }
        most_knots = most_knots.max(window);
    }
    profile.point_bounds(2 * most_knots)
}

/// Random access to the prepared lane with a small, reversible replacement.
/// A long envelope still needs just one binary search at each origin run.
#[derive(Clone, Copy)]
struct Knots<'a> {
    base: &'a [Knot],
    edit: Option<&'a ForeignCurve>,
}
impl Knots<'_> {
    fn at(&self, index: usize) -> Knot {
        if let Some(edit) = self.edit {
            let (first, points) = edit.replacements();
            if let Some(knot) = index
                .checked_sub(first)
                .and_then(|offset| points.get(offset))
            {
                return *knot;
            }
        }
        self.base[index]
    }

    fn get(&self, index: usize) -> Option<Knot> {
        (index < self.base.len()).then(|| self.at(index))
    }

    /// Project this uninterrupted clock across the whole quantum. Every
    /// SDK slice on it makes the same decision, independent of cut positions.
    fn held_value(&self, origin: u64, offset: usize, frames: usize) -> Option<f64> {
        let first = self.at(0);
        if origin.saturating_add((frames - 1 - offset) as u64) < first.frame {
            return Some(first.value);
        }
        let last = self.at(self.base.len() - 1);
        (origin.saturating_sub(offset as u64) > last.frame).then_some(last.value)
    }

    fn after(&self, frame: u64) -> usize {
        let Some(edit) = self.edit else {
            return self.base.partition_point(|k| k.frame <= frame);
        };
        let (first, points) = edit.replacements();
        let end = first + points.len();
        if frame < points[0].frame {
            self.base[..first].partition_point(|k| k.frame <= frame)
        } else if frame >= points[points.len() - 1].frame {
            end + self.base[end..].partition_point(|k| k.frame <= frame)
        } else {
            first + points.partition_point(|k| k.frame <= frame)
        }
    }

    fn step_before(&self, index: usize) -> Option<f64> {
        let previous = self.get(index.checked_sub(1)?)?;
        (!previous.linear && previous.value != self.at(index).value).then_some(previous.value)
    }

    fn value(&self, frame: u64, next: usize) -> f64 {
        if next == 0 {
            return self.at(0).value;
        }
        let left = self.at(next - 1);
        if !left.linear {
            return left.value;
        }
        let Some(right) = self.get(next) else {
            return left.value;
        };
        let fraction = (frame - left.frame) as f64 / (right.frame - left.frame) as f64;
        let shaped = hex_lattice::curve_shape(fraction, left.tension_millis);
        (left.value + (right.value - left.value) * shaped).clamp(0.0, 1.0)
    }
}

impl Lane {
    fn render_run(
        &self,
        knots: Knots,
        start: usize,
        end: usize,
        origin: u64,
        output: &mut [ForeignParameterPoint],
        count: &mut usize,
    ) -> Result<(), Invalid> {
        if let Some(overlay) = self.overlay.as_ref() {
            return overlay.render_run(self, start, end, origin, output, count);
        }
        let last = origin
            .checked_add((end - start - 1) as u64)
            .ok_or(Invalid("foreign automation origin exceeds frame range"))?;
        let mut next = knots.after(origin);
        self.emit(start, knots.value(origin, next), output, count)?;
        let mut emitted = start;
        while let Some(knot) = knots.get(next).filter(|knot| knot.frame <= last) {
            let offset = start + (knot.frame - origin) as usize;
            let paired = knots
                .get(next + 1)
                .filter(|outgoing| outgoing.frame == knot.frame);
            let previous = if paired.is_some() {
                // VST3 queues cannot hold two values at one offset. Preserve the
                // incoming ramp to the sample immediately before the jump.
                Some(knots.value(knot.frame - 1, next))
            } else {
                knots.step_before(next)
            };
            if let Some(previous) = previous
                && offset - 1 > emitted
            {
                self.emit(offset - 1, previous, output, count)?;
            }
            self.emit(offset, paired.unwrap_or(knot).value, output, count)?;
            next += usize::from(paired.is_some());
            emitted = offset;
            next += 1;
        }
        if emitted < end - 1 {
            self.emit(end - 1, knots.value(last, next), output, count)?;
        }
        Ok(())
    }

    pub(super) fn value(&self, frame: u64, next: usize) -> f64 {
        Knots {
            base: &self.knots,
            edit: None,
        }
        .value(frame, next)
    }

    pub(super) fn emit(
        &self,
        offset: usize,
        normalized: f64,
        output: &mut [ForeignParameterPoint],
        count: &mut usize,
    ) -> Result<(), Invalid> {
        let slot = output
            .get_mut(*count)
            .ok_or(Invalid("foreign automation output exceeds admission"))?;
        *slot = ForeignParameterPoint {
            frame: offset as u16,
            id: self.id,
            normalized,
        };
        *count += 1;
        Ok(())
    }
}
