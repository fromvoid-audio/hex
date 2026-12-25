//! Automation that a track inside a group writes for the group's devices.
//!
//! The lanes belong to the track, so they move, copy and disappear with it.
//! Several tracks and the group itself can cover one control. The result is one
//! curve per control: the group's lane sets the value and each track's lane adds
//! an offset, limited to the control's range. An offset lane stores 0.5 for "no
//! change" and spans the full control travel in each direction. Switches and
//! menu choices cannot be added up. There a track's lane holds plain values, and
//! the group's lane wins, else the topmost track's.
//!
//! The combined curves are derived, never saved. [`Project::sync_combined_automation`]
//! refreshes them inside every edit transaction, so playback, export and the
//! editor read the same points through [`Device::playback_automation`].
use crate::device_automation::{sample_on_provider_scale, target_scale, validate_inventory};
use crate::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue, BeatTime,
    Created, Device, DeviceAutomation, DeviceAutomationTarget, DeviceId, Invalid, Project, TrackId,
};
use hex_lattice_contract::AutomationScale;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Straight pieces used where the sum of several bends has no exact curve.
const CURVE_PIECES: u64 = 32;

/// One track's lanes for one device of the group it plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackDeviceAutomation {
    pub device: DeviceId,
    pub lanes: Vec<DeviceAutomation>,
}

/// Project-level transport of [`TrackDeviceAutomation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackDeviceAutomationSnapshot {
    pub track: u64,
    pub device: u64,
    pub lanes: Vec<DeviceAutomation>,
}

/// What combining needs to know about a control. The project itself has no
/// catalogue of devices, so the host supplies it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParameterReading {
    /// The control's own setting, normalized.
    pub value: f32,
    pub scale: AutomationScale,
}

/// Reads a control that offsets can be added to. `None` for switches, menu
/// choices and controls whose range is unknown.
pub type ParameterReader = fn(&Device, DeviceAutomationTarget) -> Option<ParameterReading>;

/// Every project in one process uses the same catalogue, so it does not take
/// part in comparing projects.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct InstalledReader(Option<ParameterReader>);
impl PartialEq for InstalledReader {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Device {
    /// The curves playback follows: the device's own lanes, combined with those
    /// of the tracks inside its group.
    pub fn playback_automation(&self) -> &[DeviceAutomation] {
        self.combined_automation
            .as_ref()
            .map_or(&self.automation, |lanes| lanes)
    }

    pub fn playback_automation_target(
        &self,
        target: DeviceAutomationTarget,
    ) -> Option<&DeviceAutomation> {
        let lanes = self.playback_automation();
        lanes
            .binary_search_by_key(&target, |lane| lane.target)
            .ok()
            .map(|index| &lanes[index])
    }
}

impl crate::Track {
    /// Lanes this track writes for devices of the group it plays.
    pub fn group_device_automation(&self) -> &[TrackDeviceAutomation] {
        &self.group_device_automation
    }

    pub fn group_device_lane(
        &self,
        device: DeviceId,
        target: DeviceAutomationTarget,
    ) -> Option<&DeviceAutomation> {
        self.group_device_automation
            .iter()
            .find(|entry| entry.device == device)?
            .lanes
            .iter()
            .find(|lane| lane.target == target)
    }
}

impl crate::TrackData {
    /// This track's lanes for `device`, added if there are none yet.
    pub(crate) fn group_device_entry(&mut self, device: DeviceId) -> &mut TrackDeviceAutomation {
        let entries = &mut self.group_device_automation;
        let index = entries.partition_point(|entry| entry.device < device);
        if entries
            .get(index)
            .is_none_or(|entry| entry.device != device)
        {
            entries.insert(
                index,
                TrackDeviceAutomation {
                    device,
                    lanes: Vec::new(),
                },
            );
        }
        &mut entries[index]
    }

    /// Point copied lanes at the copies of their devices. Others stay only where
    /// `keep` still knows the device.
    pub(crate) fn remap_group_device_automation(
        &mut self,
        copies: &BTreeMap<DeviceId, DeviceId>,
        keep: impl Fn(DeviceId) -> bool,
    ) {
        for entry in &mut self.group_device_automation {
            match copies.get(&entry.device) {
                Some(copy) => entry.device = *copy,
                None if keep(entry.device) => {}
                None => entry.lanes.clear(),
            }
        }
        self.prune_group_device_automation();
        self.group_device_automation
            .sort_by_key(|entry| entry.device);
    }

    pub(crate) fn prune_group_device_automation(&mut self) {
        self.group_device_automation
            .retain(|entry| !entry.lanes.is_empty());
    }
}

impl Project {
    /// Install the catalogue used to add offsets, and bring curves up to date.
    pub fn with_parameter_reader(mut self, reader: ParameterReader) -> Result<Self, Invalid> {
        self.parameter_reader = InstalledReader(Some(reader));
        self.sync_combined_automation()?;
        Ok(self)
    }

    /// Whether offsets can be added to this control. Otherwise a lane on a track
    /// inside the group holds plain values.
    pub fn automation_adds_offsets(
        &self,
        device: DeviceId,
        target: DeviceAutomationTarget,
    ) -> bool {
        self.device(device)
            .is_some_and(|device| self.parameter_reading(device, target).is_some())
    }

    fn parameter_reading(
        &self,
        device: &Device,
        target: DeviceAutomationTarget,
    ) -> Option<ParameterReading> {
        self.parameter_reader
            .0
            .and_then(|read| read(device, target))
    }

    /// The group whose devices this track can automate, and is playing.
    pub fn automates_group_device(&self, track: TrackId, device: DeviceId) -> bool {
        self.group_instrument_owner(track)
            .is_some_and(|group| self.group_devices(group).any(|entry| entry.id() == device))
    }

    /// Every device on `group`, including those kept with its instrument.
    pub fn group_devices(&self, group: TrackId) -> impl Iterator<Item = &Device> {
        let track = self.track(group);
        let source = track
            .and_then(crate::Track::source_id)
            .and_then(|source| self.native_source(source));
        track
            .into_iter()
            .flat_map(crate::Track::owned_devices)
            .chain(source.into_iter().flat_map(|source| source.devices()))
    }

    pub fn has_group_device_automation(&self) -> bool {
        self.tracks
            .iter()
            .any(|track| !track.group_device_automation.is_empty())
    }

    pub(crate) fn replace_group_device_automation(
        &mut self,
        track: TrackId,
        device: DeviceId,
        target: DeviceAutomationTarget,
        points: Vec<AutomationPoint>,
    ) -> Result<Created, Invalid> {
        target
            .validate()
            .map_err(|_| Invalid("invalid automation target identity"))?;
        if !points.is_empty() && !self.automates_group_device(track, device) {
            return Err(Invalid(
                "this track does not play the group that holds this device",
            ));
        }
        let vst3_class = self
            .device(device)
            .ok_or(Invalid("device no longer exists"))?
            .automation_target_class(target)?;
        let owner = self.track_mut(track)?;
        let lanes = &mut owner.group_device_entry(device).lanes;
        match lanes.binary_search_by_key(&target, |lane| lane.target) {
            Ok(lane) if points.is_empty() => {
                lanes.remove(lane);
            }
            Ok(lane) => lanes[lane].points = points,
            Err(_) if points.is_empty() => {}
            Err(lane) => lanes.insert(
                lane,
                DeviceAutomation {
                    read_selection: AutomationReadSelection::Authored,
                    target,
                    vst3_class,
                    points,
                    touch: Vec::new(),
                },
            ),
        }
        owner.prune_group_device_automation();
        self.validate_group_device_automation()?;
        Ok(Created::None)
    }

    pub(crate) fn validate_group_device_automation(&self) -> Result<(), Invalid> {
        let mut remaining = crate::MAX_PROJECT_DOCUMENT_BYTES;
        for track in self.tracks.iter() {
            let entries = &track.group_device_automation;
            if entries
                .windows(2)
                .any(|pair| pair[0].device >= pair[1].device)
            {
                return Err(Invalid("group device automation must be ordered by device"));
            }
            for entry in entries {
                if entry.lanes.is_empty() || entry.lanes.iter().any(|lane| !lane.touch.is_empty()) {
                    return Err(Invalid("group device automation lane is invalid"));
                }
                validate_inventory(&entry.lanes, &mut remaining)?;
            }
        }
        Ok(())
    }

    /// Write what plays into the devices of a bounce `snapshot` and drop the
    /// tracks' lanes: a bounce need not contain every track inside a group.
    pub(crate) fn flatten_group_device_automation(&self, snapshot: &mut crate::Snapshot) {
        snapshot.group_device_automation.clear();
        let combined: BTreeMap<_, _> = self
            .devices()
            .filter_map(|device| Some((device.id().0, device.combined_automation.as_ref()?)))
            .collect();
        if combined.is_empty() {
            return;
        }
        // An instrument's automation is stored on its source only.
        let on_tracks = snapshot
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.devices);
        let on_sources = snapshot
            .native_sources
            .iter_mut()
            .flat_map(|source| &mut source.devices);
        let processors = snapshot
            .track_midi_processors
            .iter_mut()
            .map(|entry| &mut entry.device);
        for device in on_tracks.chain(on_sources).chain(processors) {
            if let Some(lanes) = combined.get(&device.id) {
                device.automation = lanes.to_vec();
            }
        }
    }

    /// Refresh the combined curves, and forget lanes whose device is gone.
    pub(crate) fn sync_combined_automation(&mut self) -> Result<(), Invalid> {
        if self.has_group_device_automation() {
            let devices: BTreeSet<_> = self.devices().map(Device::id).collect();
            for index in 0..self.tracks.len() {
                if self.tracks[index]
                    .group_device_automation
                    .iter()
                    .any(|entry| !devices.contains(&entry.device))
                {
                    self.tracks[index]
                        .group_device_automation
                        .retain(|entry| devices.contains(&entry.device));
                }
            }
        }
        let lanes: BTreeSet<_> = self
            .tracks
            .iter()
            .flat_map(|track| &track.group_device_automation)
            .map(|entry| entry.device)
            .collect();
        let mut updates = Vec::new();
        for device in self
            .devices()
            .filter(|device| device.combined_automation.is_some() || lanes.contains(&device.id()))
        {
            let combined = self.combined_lanes(device)?;
            if combined.as_deref() != device.combined_automation.as_deref() {
                updates.push((device.id(), combined));
            }
        }
        for (device, combined) in updates {
            self.edit_device(device, |device| {
                device.combined_automation = combined;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// The tracks inside the group whose lanes for this control are playing.
    pub fn tracks_automating(
        &self,
        device: DeviceId,
        target: DeviceAutomationTarget,
    ) -> impl Iterator<Item = TrackId> {
        self.tracks
            .iter()
            .filter(move |track| track.group_device_lane(device, target).is_some())
            .map(crate::Track::id)
            .filter(move |track| self.automates_group_device(*track, device))
    }

    /// What a group's control plays, when tracks inside the group change it.
    /// `edited` stands in for one lane during a gesture.
    pub fn final_automation(
        &self,
        device: DeviceId,
        target: DeviceAutomationTarget,
        edited: Option<EditedLane<'_>>,
    ) -> Option<Cow<'_, DeviceAutomation>> {
        self.parameter_reader.0?;
        let device = self.device(device)?;
        let own = device.automation_target(target);
        let Some(edited) = edited else {
            self.tracks_automating(device.id(), target).next()?;
            if own.is_some_and(DeviceAutomation::is_reading)
                && self.parameter_reading(device, target).is_none()
            {
                return None;
            }
            return device
                .combined_automation
                .as_ref()?
                .iter()
                .find(|lane| lane.target == target)
                .map(Cow::Borrowed);
        };
        let replacement = (!edited.points.is_empty()).then(|| DeviceAutomation {
            read_selection: AutomationReadSelection::Authored,
            target,
            vst3_class: device.automation_target_class(target).ok().flatten(),
            points: edited.points.to_vec(),
            touch: Vec::new(),
        });
        let reading = own.is_none_or(DeviceAutomation::is_reading);
        let own = match edited.track {
            None => replacement.as_ref(),
            Some(_) => own,
        }
        .filter(|_| reading);
        let offsets: Vec<_> = self
            .tracks
            .iter()
            .filter_map(|track| {
                let lane = if edited.track == Some(track.id()) {
                    replacement.as_ref()
                } else {
                    track.group_device_lane(device.id(), target)
                };
                lane.filter(|_| self.automates_group_device(track.id(), device.id()))
            })
            .collect();
        self.combined_target(device, target, own, &offsets)
            .ok()
            .flatten()
            .map(Cow::Owned)
    }

    /// `None` when the lanes of the tracks change nothing.
    fn combined_target(
        &self,
        device: &Device,
        target: DeviceAutomationTarget,
        own: Option<&DeviceAutomation>,
        offsets: &[&DeviceAutomation],
    ) -> Result<Option<DeviceAutomation>, Invalid> {
        let Some(topmost) = offsets.first() else {
            return Ok(None);
        };
        match self.parameter_reading(device, target) {
            Some(reading) => combine(target, reading, own, offsets).map(Some),
            None if own.is_some() => Ok(None),
            None => Ok(Some((*topmost).clone())),
        }
    }

    fn combined_lanes(
        &self,
        device: &Device,
    ) -> Result<Option<Arc<Vec<DeviceAutomation>>>, Invalid> {
        // Without the catalogue, offsets and plain values look the same.
        if self.parameter_reader.0.is_none() {
            return Ok(None);
        }
        let entries: Vec<_> = self
            .tracks
            .iter()
            .flat_map(|track| {
                track
                    .group_device_automation
                    .iter()
                    .filter(|entry| entry.device == device.id())
                    .map(move |entry| (track.id(), entry))
            })
            .filter(|(track, entry)| self.automates_group_device(*track, entry.device))
            .collect();
        if entries.is_empty() {
            return Ok(None);
        }
        let targets: BTreeSet<_> = entries
            .iter()
            .flat_map(|(_, entry)| entry.lanes.iter().map(|lane| lane.target))
            .collect();
        let mut lanes = device.automation.clone();
        for target in targets {
            let offsets: Vec<_> = entries
                .iter()
                .filter_map(|(_, entry)| entry.lanes.iter().find(|lane| lane.target == target))
                .collect();
            let own = device
                .automation_target(target)
                .filter(|lane| lane.is_reading());
            let Some(combined) = self.combined_target(device, target, own, &offsets)? else {
                continue;
            };
            match lanes.binary_search_by_key(&target, |lane| lane.target) {
                Ok(index) => lanes[index] = combined,
                Err(index) => lanes.insert(index, combined),
            }
        }
        Ok(Some(Arc::new(lanes)))
    }
}

/// Points that replace one lane while it is being edited.
#[derive(Clone, Copy, Debug)]
pub struct EditedLane<'a> {
    /// The track inside the group, or `None` for the group's own lane.
    pub track: Option<TrackId>,
    pub points: &'a [AutomationPoint],
}

/// One input between two neighbouring beats, in control travel.
#[derive(Clone, Copy)]
struct Segment {
    start: f64,
    end: f64,
    shape: AutomationInterpolation,
}

impl Segment {
    fn still(position: f64) -> Self {
        Self {
            start: position,
            end: position,
            shape: AutomationInterpolation::Step,
        }
    }

    /// `resting` applies where the lane has no points of its own.
    fn of(
        lane: &DeviceAutomation,
        scale: AutomationScale,
        resting: f64,
        from: BeatTime,
        to: BeatTime,
    ) -> Self {
        let hold = |value: AutomationValue| Self::still(scale.position(f64::from(value.get())));
        if let Some(value) = crate::device_automation::touch_value(lane, from) {
            return hold(value);
        }
        let sample = |beat, incoming| sample_on_provider_scale(&lane.points, beat, incoming, scale);
        let Some((start, outgoing)) = sample(from, false) else {
            return Self::still(resting);
        };
        match (outgoing, sample(to, true)) {
            (AutomationInterpolation::Step, _) | (_, None) => hold(start),
            (_, Some((end, _))) => Self {
                start: scale.position(f64::from(start.get())),
                end: scale.position(f64::from(end.get())),
                shape: outgoing.for_section(&lane.points, from, Some(to), |point| point.beat),
            },
        }
    }

    fn moves(&self) -> bool {
        self.shape != AutomationInterpolation::Step && self.start != self.end
    }

    fn at(&self, fraction: f64) -> f64 {
        self.shape.interpolate(self.start, self.end, fraction)
    }
}

/// Collects points in control travel, at most two per beat.
struct Curve {
    points: Vec<AutomationPoint>,
    scale: AutomationScale,
}

impl Curve {
    fn push(
        &mut self,
        beat: BeatTime,
        position: f64,
        outgoing: AutomationInterpolation,
    ) -> Result<(), Invalid> {
        let value = AutomationValue::new(self.scale.normalized(position.clamp(0.0, 1.0)) as f32)?;
        if let Some(last) = self.points.last_mut() {
            if last.beat == beat && last.value == value {
                last.outgoing = outgoing;
                return Ok(());
            }
            if last.value == value
                && last.outgoing == AutomationInterpolation::Step
                && outgoing == AutomationInterpolation::Step
            {
                return Ok(());
            }
        }
        self.points
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve combined automation"))?;
        self.points.push(AutomationPoint {
            beat,
            value,
            outgoing,
        });
        Ok(())
    }

    /// A straight piece, split where the sum reaches an end of the range.
    fn line(&mut self, from: BeatTime, to: BeatTime, start: f64, end: f64) -> Result<(), Invalid> {
        use AutomationInterpolation::{Linear, Step};
        let span = (to.raw() - from.raw()) as f64;
        let mut cuts: Vec<_> = [0.0, 1.0]
            .into_iter()
            .filter(|limit| (start < *limit) != (end < *limit) && start != end)
            .map(|limit| (limit - start) / (end - start))
            .filter(|fraction| *fraction > 0.0 && *fraction < 1.0)
            .collect();
        cuts.sort_by(f64::total_cmp);
        self.push(from, start, Linear)?;
        for fraction in cuts {
            let beat = BeatTime::from_raw(from.raw() + (fraction * span).round() as u64);
            if beat > from && beat < to {
                self.push(beat, start + (end - start) * fraction, Linear)?;
            }
        }
        self.push(to, end, Step)
    }
}

fn combine(
    target: DeviceAutomationTarget,
    reading: ParameterReading,
    own: Option<&DeviceAutomation>,
    offsets: &[&DeviceAutomation],
) -> Result<DeviceAutomation, Invalid> {
    use AutomationInterpolation::{Curve as Bend, Linear, Step};
    let scale = target_scale(target, reading.scale);
    let resting = scale.position(f64::from(reading.value));
    let mut beats = BTreeSet::new();
    for lane in own.into_iter().chain(offsets.iter().copied()) {
        beats.extend(lane.points.iter().map(|point| point.beat));
        for span in &lane.touch {
            beats.extend([span.start, span.end]);
            beats.extend(span.steps.iter().map(|step| step.beat));
        }
    }
    let beats: Vec<_> = beats.into_iter().collect();
    let mut curve = Curve {
        points: Vec::new(),
        scale,
    };
    for (index, &from) in beats.iter().enumerate() {
        // Every lane holds its last value after the final beat.
        let to = beats
            .get(index + 1)
            .copied()
            .unwrap_or(BeatTime::from_raw(from.raw().saturating_add(1)));
        let base = own.map_or(Segment::still(resting), |lane| {
            Segment::of(lane, scale, resting, from, to)
        });
        let added: Vec<_> = offsets
            .iter()
            .map(|lane| Segment::of(lane, AutomationScale::IDENTITY, 0.5, from, to))
            .collect();
        let sum = |fraction: f64| {
            base.at(fraction)
                + added
                    .iter()
                    .map(|offset| 2.0 * offset.at(fraction) - 1.0)
                    .sum::<f64>()
        };
        let moving: Vec<_> = std::iter::once(&base)
            .chain(&added)
            .filter(|segment| segment.moves())
            .collect();
        let (start, end) = (sum(0.0), sum(1.0));
        let inside = |position: f64| (0.0..=1.0).contains(&position);
        match moving.as_slice() {
            [] => curve.push(from, start, Step)?,
            // One bend on top of still lanes keeps its exact shape.
            [only] if matches!(only.shape, Bend(_)) && inside(start) && inside(end) => {
                curve.push(from, start, only.shape)?;
                curve.push(to, end, Step)?;
            }
            all if all.iter().all(|segment| segment.shape == Linear) => {
                curve.line(from, to, start, end)?;
            }
            _ => {
                let span = to.raw() - from.raw();
                let pieces = CURVE_PIECES.min(span);
                let mut left = (from, start);
                for piece in 1..=pieces {
                    let raw = u128::from(span) * u128::from(piece) / u128::from(pieces);
                    let offset =
                        u64::try_from(raw).map_err(|_| Invalid("automation beat overflow"))?;
                    let right = (
                        BeatTime::from_raw(from.raw() + offset),
                        sum(offset as f64 / span as f64),
                    );
                    curve.line(left.0, right.0, left.1, right.1)?;
                    left = right;
                }
            }
        }
    }
    Ok(DeviceAutomation {
        read_selection: AutomationReadSelection::Authored,
        target,
        vst3_class: own
            .or(offsets.first().copied())
            .and_then(|lane| lane.vst3_class),
        points: curve.points,
        touch: Vec::new(),
    })
}

#[cfg(test)]
#[path = "track_device_automation_tests.rs"]
mod tests;
