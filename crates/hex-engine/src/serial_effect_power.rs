//! Control-side effective power over a bounded canonical effect preorder.
//! Uses a fixed ancestor stack; authored state and callback ownership never change.
//! Model validation owns identities and membership. A missing active ancestor
//! still refuses here so a sliced or misordered chain cannot silently lose power.
use crate::Invalid;
use hex_lattice_contract::DeviceAutomationTarget;
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue, BeatTime,
    Device, DeviceAutomation, DeviceId, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
    MAX_SERIAL_DEVICE_DEPTH,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EffectiveBypassAutomation {
    /// Device uses its own authored `HostBypass` lane (if any) unchanged.
    Unchanged,
    /// An ancestor is statically bypassed without a reading `HostBypass` lane,
    /// so this device is unconditionally bypassed regardless of its own lane.
    SuppressedByStaticAncestor,
    /// At least one ancestor has a reading `HostBypass` lane; this lane is the
    /// exact boolean OR of all active ancestor `HostBypass` lanes and this
    /// device's own bypass state/lane.
    Merged(DeviceAutomation),
}

#[derive(Clone, Copy)]
struct AncestorPower<'a> {
    id: DeviceId,
    static_suppressed: bool,
    bypassed: bool,
    lane: Option<&'a DeviceAutomation>,
}

pub(crate) struct EffectPower<'a> {
    devices: &'a [Device],
    cursor: usize,
    ancestors: [Option<AncestorPower<'a>>; MAX_SERIAL_DEVICE_DEPTH],
    depth: usize,
    chain_bypassed: bool,
}
impl<'a> EffectPower<'a> {
    pub(crate) fn new(devices: &'a [Device]) -> Result<Self, Invalid> {
        if devices.len() > hex_project::MAX_DEVICES_PER_TRACK {
            return Err(Invalid("effect chain exceeds its device limit"));
        }
        Ok(Self {
            devices,
            cursor: 0,
            ancestors: [None; MAX_SERIAL_DEVICE_DEPTH],
            depth: 0,
            chain_bypassed: false,
        })
    }

    /// Force every device in this chain into static bypass (e.g. when a track
    /// or Main has processing bypass enabled) without mutating authored device
    /// power states.
    pub(crate) fn with_chain_bypass(mut self, bypassed: bool) -> Self {
        self.chain_bypassed = bypassed;
        self
    }

    /// Seed the suffix with the omitted instrument. A root sibling still
    /// resets inherited power, just as in the full authored preorder.
    pub(crate) fn after_instrument(
        devices: &'a [Device],
        instrument: &'a Device,
    ) -> Result<Self, Invalid> {
        let mut power = Self::new(devices)?;
        let inst_lane = instrument
            .playback_automation_target(DeviceAutomationTarget::HostBypass)
            .filter(|lane| lane.is_reading());
        let inst_static = instrument.bypassed() && inst_lane.is_none();
        power.ancestors[0] = Some(AncestorPower {
            id: instrument.id(),
            static_suppressed: inst_static,
            bypassed: instrument.bypassed(),
            lane: inst_lane,
        });
        power.depth = 1;
        Ok(power)
    }

    /// Count the contiguous descendants of the entry just yielded. Project
    /// validation guarantees preorder, so the first outside parent ends it.
    pub(crate) fn current_descendants(&self) -> usize {
        let start = self.cursor.saturating_sub(1);
        let mut end = self.cursor;
        while let Some(parent) = self.devices.get(end).and_then(Device::parent) {
            if !self.devices[start..end].iter().any(|d| d.id() == parent) {
                break;
            }
            end += 1;
        }
        end - self.cursor
    }

    pub(crate) fn remaining(&self) -> usize {
        self.devices.len() - self.cursor
    }

    /// Advance one preorder entry, returning `(device, static_bypassed, effective_bypass_automation)`.
    pub(crate) fn next_with_automation(
        &mut self,
    ) -> Option<Result<(&'a Device, bool, EffectiveBypassAutomation), Invalid>> {
        let device = self.devices.get(self.cursor)?;
        self.cursor += 1;
        let parent = match device.parent() {
            None => Some((0, false)),
            Some(parent) => {
                self.ancestors[..self.depth]
                    .iter()
                    .enumerate()
                    .find_map(|(index, ancestor)| match ancestor {
                        Some(entry) if entry.id == parent => {
                            Some((index + 1, entry.static_suppressed))
                        }
                        _ => None,
                    })
            }
        };
        let Some((depth, inherited_static)) = parent else {
            self.cursor = self.devices.len();
            return Some(Err(Invalid(
                "effect parent is outside the active ancestor chain",
            )));
        };
        let Some(slot) = self.ancestors.get_mut(depth) else {
            self.cursor = self.devices.len();
            return Some(Err(Invalid("effect unit exceeds its depth limit")));
        };
        let own_lane = device
            .playback_automation_target(DeviceAutomationTarget::HostBypass)
            .filter(|lane| lane.is_reading());
        let own_static = device.bypassed() && own_lane.is_none();
        let node_static = self.chain_bypassed || inherited_static || own_static;
        *slot = Some(AncestorPower {
            id: device.id(),
            static_suppressed: node_static,
            bypassed: device.bypassed(),
            lane: own_lane,
        });
        self.depth = depth + 1;

        if self.chain_bypassed || inherited_static {
            return Some(Ok((
                device,
                true,
                EffectiveBypassAutomation::SuppressedByStaticAncestor,
            )));
        }
        let mut ancestor_lanes: [Option<(bool, &DeviceAutomation)>; MAX_SERIAL_DEVICE_DEPTH] =
            [None; MAX_SERIAL_DEVICE_DEPTH];
        let mut ancestor_lane_count = 0usize;
        for ancestor in &self.ancestors[..depth] {
            if let Some(entry) = ancestor
                && let Some(lane) = entry.lane
            {
                ancestor_lanes[ancestor_lane_count] = Some((entry.bypassed, lane));
                ancestor_lane_count += 1;
            }
        }
        if ancestor_lane_count == 0 {
            return Some(Ok((
                device,
                device.bypassed(),
                EffectiveBypassAutomation::Unchanged,
            )));
        }
        if own_static {
            return Some(Ok((
                device,
                true,
                EffectiveBypassAutomation::SuppressedByStaticAncestor,
            )));
        }
        match merge_host_bypass_lanes(
            &ancestor_lanes[..ancestor_lane_count],
            (device.bypassed(), own_lane),
        ) {
            Ok(merged) => Some(Ok((
                device,
                device.bypassed(),
                EffectiveBypassAutomation::Merged(merged),
            ))),
            Err(error) => {
                self.cursor = self.devices.len();
                Some(Err(error))
            }
        }
    }
}

fn lane_bypassed_at(static_bypassed: bool, lane: &DeviceAutomation, beat: BeatTime) -> bool {
    lane.value_at(beat)
        .map_or(static_bypassed, |v| v.get() >= 0.5)
}

fn collect_lane_beats(lane: &DeviceAutomation, beats: &mut Vec<BeatTime>) {
    for point in &lane.points {
        beats.push(point.beat);
    }
    for span in &lane.touch {
        beats.push(span.start);
        beats.push(span.end);
        for step in &span.steps {
            beats.push(step.beat);
        }
    }
}

fn merge_host_bypass_lanes(
    ancestors: &[Option<(bool, &DeviceAutomation)>],
    own: (bool, Option<&DeviceAutomation>),
) -> Result<DeviceAutomation, Invalid> {
    let mut beats = vec![BeatTime::ZERO];
    for (_, lane) in ancestors.iter().flatten() {
        collect_lane_beats(lane, &mut beats);
    }
    if let Some(own_lane) = own.1 {
        collect_lane_beats(own_lane, &mut beats);
    }
    beats.sort_unstable();
    beats.dedup();
    let mut points: Vec<AutomationPoint> = Vec::new();
    let on = AutomationValue::new(1.0).map_err(|_| Invalid("invalid bypass automation value"))?;
    let off = AutomationValue::new(0.0).map_err(|_| Invalid("invalid bypass automation value"))?;
    let mut prev: Option<bool> = None;
    for beat in beats {
        let bypassed = ancestors
            .iter()
            .flatten()
            .any(|&(static_bypassed, lane)| lane_bypassed_at(static_bypassed, lane, beat))
            || own
                .1
                .map_or(own.0, |lane| lane_bypassed_at(own.0, lane, beat));
        if prev == Some(bypassed) {
            continue;
        }
        if points.len() >= MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
            return Err(Invalid(
                "merged serial bypass automation point limit reached",
            ));
        }
        points.push(AutomationPoint {
            beat,
            value: if bypassed { on } else { off },
            outgoing: AutomationInterpolation::Step,
        });
        prev = Some(bypassed);
    }
    if points.is_empty() {
        points.push(AutomationPoint {
            beat: BeatTime::ZERO,
            value: off,
            outgoing: AutomationInterpolation::Step,
        });
    }
    Ok(DeviceAutomation {
        read_selection: AutomationReadSelection::Authored,
        target: DeviceAutomationTarget::HostBypass,
        vst3_class: None,
        points,
        touch: Vec::new(),
    })
}

impl<'a> Iterator for EffectPower<'a> {
    type Item = Result<(&'a Device, bool), Invalid>;
    fn next(&mut self) -> Option<Self::Item> {
        self.next_with_automation()
            .map(|res| res.map(|(device, bypassed, _)| (device, bypassed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{Command, Editor, Project};

    fn fixture() -> Project {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        for _ in 0..7 {
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: hex_devices::utility::UTILITY_DEFINITION
                            .default_state()
                            .unwrap(),
                    },
                ))
                .unwrap();
        }
        let mut snapshot = editor.project().snapshot();
        let chain = &mut snapshot.main_devices;
        chain[1].parent = Some(chain[0].id);
        chain[2].parent = Some(chain[1].id);
        chain[3].parent = Some(chain[0].id);
        chain[5].parent = Some(chain[4].id);
        chain[1].bypassed = true;
        chain[4].bypassed = true;
        Project::from_snapshot(snapshot).unwrap()
    }
    fn flags(devices: &[Device]) -> Result<Vec<bool>, Invalid> {
        EffectPower::new(devices)?
            .map(|entry| entry.map(|(_, bypassed)| bypassed))
            .collect()
    }
    #[test]
    fn ancestor_power_stops_at_siblings_and_reenable_preserves_child_switches() {
        let project = fixture();
        let before = project.snapshot();
        assert_eq!(
            flags(project.main_devices()).unwrap(),
            [false, true, true, false, true, true, false]
        );
        let mut editor = Editor::new(project, 8).unwrap();
        let root = editor.project().main_devices()[0].id();
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: root,
                bypassed: true,
            }))
            .unwrap();
        assert_eq!(
            flags(editor.project().main_devices()).unwrap(),
            [true, true, true, true, true, true, false]
        );
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: root,
                bypassed: false,
            }))
            .unwrap();
        assert_eq!(editor.project().snapshot(), before);
        assert_eq!(
            flags(editor.project().main_devices()).unwrap(),
            [false, true, true, false, true, true, false]
        );
    }
    #[test]
    fn flat_capacity_control_and_missing_ancestor_refuse_without_partial_continuation() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        for _ in 0..hex_project::MAX_DEVICES_PER_TRACK {
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: hex_devices::utility::UTILITY_DEFINITION
                            .default_state()
                            .unwrap(),
                    },
                ))
                .unwrap();
        }
        assert_eq!(
            flags(editor.project().main_devices()).unwrap(),
            vec![false; hex_project::MAX_DEVICES_PER_TRACK]
        );
        let mut deep = editor.project().snapshot();
        for i in 1..MAX_SERIAL_DEVICE_DEPTH {
            deep.main_devices[i].parent = Some(deep.main_devices[i - 1].id);
        }
        let deep = Project::from_snapshot(deep).unwrap();
        assert_eq!(
            flags(deep.main_devices()).unwrap(),
            vec![false; hex_project::MAX_DEVICES_PER_TRACK]
        );
        let mut oversized = editor.project().main_devices().to_vec();
        oversized.push(oversized[0].clone());
        assert!(EffectPower::new(&oversized).is_err());
        let project = fixture();
        let mut missing = EffectPower::new(&project.main_devices()[1..]).unwrap();
        assert!(missing.next().unwrap().is_err());
        assert!(missing.next().is_none());
        let reordered = vec![
            project.main_devices()[1].clone(),
            project.main_devices()[0].clone(),
        ];
        assert!(flags(&reordered).is_err());
    }

    #[test]
    fn depth_eight_serial_chain_plays_back_and_parent_bypass_preserves_child_switches() {
        use crate::{
            PreparedRevision, SineTable,
            session_playback::{SessionPlayback, SessionPlaybackCommand},
        };
        use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
        use hex_project::{BeatTime, Created};
        use std::{collections::BTreeMap, sync::Arc};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "nested".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::default_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                pitch: 60,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                velocity: 100,
                channel: 0,
            }))
            .unwrap();

        let render = |project: &Project| {
            let revision = Arc::new(
                PreparedRevision::prepare(
                    project,
                    &BTreeMap::new(),
                    Arc::new(SineTable::new()),
                    None,
                )
                .unwrap(),
            );
            let mut playback = SessionPlayback::new(revision).unwrap();
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            let mut frames = [[0.0_f32; 2]; 256];
            playback.render(&mut frames).unwrap();
            frames
        };

        let dry = render(editor.project());
        assert!(dry.iter().flatten().any(|s| s.abs() > 1e-3));

        // Build a depth-8 (`MAX_SERIAL_DEVICE_DEPTH`) nested `hex.utility` chain,
        // each stage attenuating by 0.5x linear gain.
        let half_gain = hex_devices::utility::UTILITY_DEFINITION
            .patch_parameter(
                &hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
                ParameterId::from_static(1),
                ParameterValue::Float(0.5),
            )
            .unwrap();
        let Created::Device(root) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: half_gain.clone(),
            }))
            .unwrap()
        else {
            panic!("root");
        };
        let mut chain_ids = vec![root];
        for _ in 1..MAX_SERIAL_DEVICE_DEPTH {
            let parent = *chain_ids.last().unwrap();
            let Created::Device(child) = editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertNestedDevice {
                        parent,
                        state: half_gain.clone(),
                    },
                ))
                .unwrap()
            else {
                panic!("child");
            };
            chain_ids.push(child);
        }
        assert_eq!(chain_ids.len(), MAX_SERIAL_DEVICE_DEPTH);
        // Exceeding MAX_SERIAL_DEVICE_DEPTH (depth 9) must refuse cleanly.
        assert!(
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertNestedDevice {
                        parent: *chain_ids.last().unwrap(),
                        state: half_gain.clone(),
                    }
                ))
                .is_err()
        );

        // Bypass level-3 child individually: levels 3..8 are effectively bypassed,
        // leaving 3 active 0.5x stages (levels 0, 1, 2 -> 0.125x total).
        let level3 = chain_ids[3];
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: level3,
                bypassed: true,
            }))
            .unwrap();
        let active_with_child_bypassed = render(editor.project());
        for (wet, dry_sample) in active_with_child_bypassed.iter().zip(dry.iter()) {
            assert!(
                (wet[0] - dry_sample[0] * 0.125).abs() < 1e-4,
                "expected 3 active 0.5x stages (0.125x), got wet={} dry={}",
                wet[0],
                dry_sample[0]
            );
        }

        // Bypassing the root passes dry input around the entire depth-8 suffix
        // while preserving every individual child power switch.
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: root,
                bypassed: true,
            }))
            .unwrap();
        let root_bypassed = render(editor.project());
        assert_eq!(root_bypassed, dry);
        assert!(editor.project().device(level3).unwrap().bypassed());
        assert!(!editor.project().device(chain_ids[4]).unwrap().bypassed());

        // Re-enabling root via Undo restores exact PCM and keeps level3 bypassed.
        assert!(editor.undo());
        assert_eq!(render(editor.project()), active_with_child_bypassed);
        assert!(editor.project().device(level3).unwrap().bypassed());
        assert!(!editor.project().device(chain_ids[4]).unwrap().bypassed());
    }

    #[test]
    fn merge_host_bypass_anchors_beat_zero_and_static_bypassed_for_touch_only_lanes() {
        let on = AutomationValue::new(1.0).unwrap();
        let off = AutomationValue::new(0.0).unwrap();
        let beat4 = BeatTime::from_quarters(4).unwrap();
        let beat8 = BeatTime::from_quarters(8).unwrap();

        // Active ancestor (bypassed = false) with touch-only bypass span [4, 8):
        // beat 0 must stay unbypassed (0.0), beat 4 -> 1.0, beat 8 -> 0.0.
        let active_touch = DeviceAutomation {
            read_selection: AutomationReadSelection::Authored,
            target: DeviceAutomationTarget::HostBypass,
            vst3_class: None,
            points: Vec::new(),
            touch: vec![hex_project::DeviceAutomationTouchSpan {
                start: beat4,
                end: beat8,
                steps: vec![hex_project::DeviceAutomationTouchStep {
                    beat: beat4,
                    value: on,
                }],
            }],
        };
        let merged =
            merge_host_bypass_lanes(&[Some((false, &active_touch))], (false, None)).unwrap();
        assert_eq!(merged.value_at(BeatTime::ZERO).unwrap().get(), 0.0);
        assert_eq!(
            merged
                .value_at(BeatTime::from_quarters(2).unwrap())
                .unwrap()
                .get(),
            0.0
        );
        assert_eq!(merged.value_at(beat4).unwrap().get(), 1.0);
        assert_eq!(merged.value_at(beat8).unwrap().get(), 0.0);

        // Statically bypassed ancestor (bypassed = true) with touch-only un-bypass span [4, 8):
        // outside [4, 8) it must remain bypassed (1.0), inside [4, 8) -> 0.0.
        let bypassed_touch = DeviceAutomation {
            read_selection: AutomationReadSelection::Authored,
            target: DeviceAutomationTarget::HostBypass,
            vst3_class: None,
            points: Vec::new(),
            touch: vec![hex_project::DeviceAutomationTouchSpan {
                start: beat4,
                end: beat8,
                steps: vec![hex_project::DeviceAutomationTouchStep {
                    beat: beat4,
                    value: off,
                }],
            }],
        };
        let merged_bypassed =
            merge_host_bypass_lanes(&[Some((true, &bypassed_touch))], (false, None)).unwrap();
        assert_eq!(merged_bypassed.value_at(BeatTime::ZERO).unwrap().get(), 1.0);
        assert_eq!(merged_bypassed.value_at(beat4).unwrap().get(), 0.0);
        assert_eq!(merged_bypassed.value_at(beat8).unwrap().get(), 1.0);
    }

    #[test]
    fn parent_switch_does_not_advance_child_bypass() {
        let lane = |start, end, beat| DeviceAutomation {
            read_selection: AutomationReadSelection::Authored,
            target: DeviceAutomationTarget::HostBypass,
            vst3_class: None,
            points: vec![
                AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(start).unwrap(),
                    outgoing: AutomationInterpolation::Linear,
                },
                AutomationPoint {
                    beat: BeatTime::from_quarters(beat).unwrap(),
                    value: AutomationValue::new(end).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                },
            ],
            touch: Vec::new(),
        };
        let parent = lane(1.0, 0.0, 3);
        let child = lane(0.0, 1.0, 4);
        let merged =
            merge_host_bypass_lanes(&[Some((false, &parent))], (false, Some(&child))).unwrap();
        for (beat, expected) in [(2, 1.0), (3, 0.0), (4, 1.0)] {
            assert_eq!(
                merged
                    .value_at(BeatTime::from_quarters(beat).unwrap())
                    .unwrap()
                    .get(),
                expected,
                "beat {beat}"
            );
        }
    }

    #[test]
    fn processing_bypass_disables_track_and_main_effects_while_preserving_instruments() {
        use crate::{PreparedRevision, SessionPlayback, SessionPlaybackCommand, SineTable};
        use hex_lattice_contract::{ParameterId, ParameterValue};
        use hex_project::{Command, Created, Editor, Project, TrackCommand};
        use std::{collections::BTreeMap, sync::Arc};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::InsertTrackWithDevice {
                name: "lead".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                pitch: 60,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                velocity: 100,
                channel: 0,
            }))
            .unwrap();

        let render_revision = |revision: Arc<PreparedRevision>| {
            let mut playback = SessionPlayback::new(revision).unwrap();
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            let mut frames = [[0.0_f32; 2]; 256];
            playback.render(&mut frames).unwrap();
            frames
        };
        let prepare_full = |project: &Project| {
            Arc::new(
                PreparedRevision::prepare(
                    project,
                    &BTreeMap::new(),
                    Arc::new(SineTable::new()),
                    None,
                )
                .unwrap(),
            )
        };

        let dry = render_revision(prepare_full(editor.project()));
        assert!(dry.iter().flatten().any(|s| s.abs() > 1e-3));

        let half_gain = hex_devices::utility::UTILITY_DEFINITION
            .patch_parameter(
                &hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
                ParameterId::from_static(1),
                ParameterValue::Float(0.5),
            )
            .unwrap();
        let Created::Device(track_fx) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: half_gain.clone(),
            }))
            .unwrap()
        else {
            panic!("track fx");
        };
        let Created::Device(main_fx) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: half_gain,
                },
            ))
            .unwrap()
        else {
            panic!("main fx");
        };

        // Both active: 0.5 * 0.5 = 0.25x dry signal.
        let before_bypass_project = editor.project().clone();
        let before_bypass_rev = prepare_full(&before_bypass_project);
        let both_wet = render_revision(Arc::clone(&before_bypass_rev));
        for (wet, dry_sample) in both_wet.iter().zip(dry.iter()) {
            assert!((wet[0] - dry_sample[0] * 0.25).abs() < 1e-4);
        }

        // Bypass track processing: track effect is disabled (instrument stays active),
        // leaving only Main's 0.5x effect; incremental prepare matches full compile.
        editor
            .execute(Command::from(TrackCommand::ToggleProcessingBypass {
                track,
            }))
            .unwrap();
        assert!(!editor.project().device(track_fx).unwrap().bypassed());
        let track_bypassed_inc = Arc::new(
            PreparedRevision::try_prepare_incremental(
                &before_bypass_project,
                editor.project(),
                &before_bypass_rev,
            )
            .unwrap()
            .expect("native track processing bypass should prepare incrementally"),
        );
        let track_bypassed_full = prepare_full(editor.project());
        let track_dry_inc = render_revision(Arc::clone(&track_bypassed_inc));
        let track_dry_full = render_revision(track_bypassed_full);
        assert_eq!(track_dry_inc, track_dry_full);
        for (sample, dry_sample) in track_dry_inc.iter().zip(dry.iter()) {
            assert!((sample[0] - dry_sample[0] * 0.5).abs() < 1e-4);
        }

        // Also bypass Main processing: output equals exact dry instrument PCM while
        // authored individual device bypass flags remain false.
        let prev_project = editor.project().clone();
        editor
            .execute(Command::from(TrackCommand::ToggleMainProcessingBypass))
            .unwrap();
        assert!(!editor.project().device(main_fx).unwrap().bypassed());
        let both_bypassed_inc = Arc::new(
            PreparedRevision::try_prepare_incremental(
                &prev_project,
                editor.project(),
                &track_bypassed_inc,
            )
            .unwrap()
            .expect("native Main processing bypass should prepare incrementally"),
        );
        let all_dry = render_revision(both_bypassed_inc);
        assert_eq!(all_dry, dry);

        // Re-enabling both via Undo restores exact wet PCM.
        assert!(editor.undo());
        assert!(editor.undo());
        assert_eq!(render_revision(prepare_full(editor.project())), both_wet);
    }
}
