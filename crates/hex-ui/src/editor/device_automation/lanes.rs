//! Device automation lane collection, point/range selection, pointer draft,
//! pending edit receipt state, and context-menu action enum.
use super::model::inside_group;
use super::*;
use std::collections::HashSet;

type LaneKey = (Owner, DeviceId, DeviceAutomationTarget);

fn lane_key(entry: &Entry) -> LaneKey {
    let target = entry.target;
    (target.owner, target.device, target.kind)
}

#[derive(Clone)]
pub(in crate::editor) enum Action {
    Show(Box<Entry>, bool),
    RecallParameter {
        target: Target,
        slot: hex_project::DeviceVariant,
        revision: u64,
    },
    Pick {
        generation: u64,
        owner: Owner,
    },
    Device {
        generation: u64,
        owner: Owner,
        device: DeviceId,
        class: NativeDeviceClass,
        provider: DeviceTypeId,
        label: SharedString,
    },
    Reveal {
        generation: u64,
        owner: Owner,
        used_only: bool,
    },
    Hide(Target),
    HidePreview(Target),
    Clear(Target),
    Reenable(Target),
    Override(Target),
    ToggleNativeArm(Target),
    ToggleVst3Arm {
        target: Target,
        revision: u64,
    },
    ToggleVst3EditorArm {
        target: Target,
        revision: u64,
    },
    ToggleVst3EditorGroupMember {
        target: Target,
        revision: u64,
    },
    ToggleVst3EditorGroupArm {
        target: Target,
        revision: u64,
    },
    Shape(Target, AutomationInterpolation),
    Simplify {
        range: RangeSelection,
        revision: u64,
    },
}

/// A point's time and its order among the at most two nodes at that time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PointKey {
    pub(super) beat: BeatTime,
    pub(super) second: bool,
}

impl PointKey {
    pub(super) fn at(points: &[AutomationPoint], index: usize) -> Self {
        let beat = points[index].beat;
        let second = index > 0 && points[index - 1].beat == beat;
        Self { beat, second }
    }
}

/// Selected points within one lane, sorted, unique and non-empty.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::editor) struct Selection {
    pub(super) target: Target,
    pub(super) keys: Vec<PointKey>,
}

impl Selection {
    pub(super) fn one(target: Target, key: PointKey) -> Self {
        Self {
            target,
            keys: vec![key],
        }
    }

    pub(super) fn new(target: Target, mut keys: Vec<PointKey>) -> Option<Self> {
        keys.sort_unstable();
        keys.dedup();
        (!keys.is_empty()).then_some(Self { target, keys })
    }

    pub(super) fn contains(&self, target: Target, key: PointKey) -> bool {
        self.target == target && self.keys.binary_search(&key).is_ok()
    }
}

/// Target node hovered during hold-`S` vertical value-snap mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SnapTarget {
    pub(super) point: AutomationPoint,
    pub(super) position: [f32; 2],
}

/// Active hold-`S` vertical value-snap state during an automation point drag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SnapState {
    pub(super) locked_beat: BeatTime,
    pub(super) cursor: [f32; 2],
    pub(super) target: Option<SnapTarget>,
}

/// Held point press. `group` holds the original selected points moving with
/// the pressed `initial` point; `points` is the current candidate lane.
#[derive(Clone)]
pub(in crate::editor) struct Draft {
    pub(super) target: Target,
    pub(super) revision: u64,
    pub(super) points: Vec<AutomationPoint>,
    pub(super) group: Vec<(usize, AutomationPoint)>,
    pub(super) rest: Vec<(usize, AutomationPoint)>,
    pub(super) grabbed: usize,
    pub(super) initial_key: PointKey,
    /// A stationary click on a grouped point collapses the selection to it.
    pub(super) collapse: bool,
    pub(super) initial: AutomationPoint,
    pub(super) point: AutomationPoint,
    pub(super) viewport: crate::editor::viewport::Viewport,
    pub(super) rect: [f32; 4],
    pub(super) origin: [f32; 2],
    pub(super) snap: Option<SnapState>,
    pub(super) snap_release_pos: Option<[f32; 2]>,
}

/// A time range is lane-local and retains its bounds even if it contains no points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct RangeSelection {
    pub(super) target: Target,
    pub(super) start: BeatTime,
    pub(super) end: BeatTime,
}

impl RangeSelection {
    pub(super) fn selection(self, points: &[AutomationPoint]) -> Option<Selection> {
        Selection::new(
            self.target,
            self.indices(points)
                .map(|index| PointKey::at(points, index))
                .collect(),
        )
    }
}

/// Held Option-drag on a bendable automation segment adjusting its C-curve tension.
#[derive(Clone)]
pub(in crate::editor) struct CurveDraft {
    pub(super) target: Target,
    pub(super) revision: u64,
    pub(super) segment_index: usize,
    pub(super) initial_points: Vec<AutomationPoint>,
    pub(super) points: Vec<AutomationPoint>,
    pub(super) initial_tension_millis: i16,
    /// Sign so dragging upward on screen always bows the curve upward (`-1.0`
    /// for rising segments, `+1.0` for falling segments).
    pub(super) direction: f32,
    pub(super) origin_y: f32,
    pub(super) segment_dy: f32,
    pub(super) lane_height: f32,
}

#[derive(Clone)]
pub(in crate::editor) struct MarqueeDraft {
    pub(super) target: Target,
    pub(super) revision: u64,
    pub(super) anchor: BeatTime,
    pub(super) base: Option<Selection>,
    pub(super) base_range: Option<RangeSelection>,
    pub(super) base_span: Option<group::Span>,
    pub(super) base_cursor: Option<crate::editor::edit_cursor::EditCursor>,
    pub(super) viewport: crate::editor::viewport::Viewport,
    pub(super) rect: [f32; 4],
}

pub(super) struct Pending {
    pub(super) target: Target,
    pub(super) revision: u64,
    pub(super) points: Vec<AutomationPoint>,
    pub(super) receipt: Receipt,
    pub(super) select_range: Option<RangeSelection>,
    pub(super) cut_clipboard: Option<range_edit::Clipboard>,
}

pub(super) enum EditorSubmission {
    Pending(Receipt),
    Retained,
}

#[derive(Default)]
pub(in crate::editor) struct Lanes {
    pub(in crate::editor) audition_held: bool,
    pub(super) editor_takes: Vec<super::vst3_input::EditorTake>,
    pub(super) editor_submission: Option<EditorSubmission>,
    pub(in crate::editor) group: group::Group,
    pub(super) main: Vec<Entry>,
    // A native editor touch may need an asynchronous page before it can
    // select its lane. A newer explicit selection supersedes that request.
    pub(super) vst3_focus: Option<(
        Owner,
        DeviceId,
        u32,
        hex_lattice_contract::ForeignProcessorBinding,
    )>,
    pub(super) extra: Vec<Entry>,
    // Includes hidden rows. Only the transition to authored reveals a new lane.
    authored: HashSet<LaneKey>,
    pub(super) known: Vec<Entry>,
    pub(super) selected: Option<Selection>,
    pub(super) range: Option<RangeSelection>,
    pub(super) clipboard: Option<range_edit::Clipboard>,
    pub(super) draft: Option<Draft>,
    pub(super) curve_draft: Option<CurveDraft>,
    pub(super) transform_draft: Option<transform_box::TransformDraft>,
    pub(super) marquee: Option<MarqueeDraft>,
    pub(super) pending: Option<Pending>,
    pub(super) read_pending: Option<read_selection::PendingRead>,
    pub(super) read_summary: read_selection::ReadSummary,
    pub(super) stamp: Option<(u64, u64)>,
    pub(super) windows: Vec<(Owner, std::ops::Range<usize>)>,
}

impl Lanes {
    /// Formatted live readout for an active device automation node drag,
    /// matching the lane header's parameter label and value formatting.
    pub(in crate::editor) fn active_drag_status(&self) -> Option<String> {
        let draft = self.draft.as_ref()?;
        let entry = self.entry(draft.target)?;
        let value = entry.format(draft.point.value.get());
        let suffix = match draft.snap {
            Some(snap) if snap.target.is_some() => " · snapped",
            Some(_) => " · snap",
            None => "",
        };
        Some(format!("{} · {value}{suffix}", entry.label))
    }

    /// Reveal the lanes for one owner, or across the Arrangement. A lane can
    /// come from the project, a previous assignment, or the current preview.
    pub(in crate::editor) fn reveal(
        &mut self,
        project: &Project,
        generation: u64,
        owner: Option<Owner>,
        used_only: bool,
    ) {
        let resolved_owner = match owner {
            Some(owner) => match lane_owner(project, owner) {
                Some(resolved) => Some(resolved),
                None => return,
            },
            None => None,
        };
        if used_only {
            self.extra.retain(|entry| {
                resolved_owner.is_some_and(|owner| entry.target.owner != owner)
                    || entry.target.lane(project).is_some()
                    || entry.target.is_changed_by_tracks(project)
            });
        }
        let mut visible: HashSet<_> = self.extra.iter().map(lane_key).collect();
        self.append_authored(project, generation, resolved_owner, |key| {
            visible.insert(key)
        });
        if !used_only {
            self.extra.extend(
                self.known
                    .iter()
                    .chain(&self.main)
                    .filter(|entry| {
                        resolved_owner.is_none_or(|owner| entry.target.owner == owner)
                            && visible.insert(lane_key(entry))
                    })
                    .cloned(),
            );
        }
    }

    /// Reconcile on project revisions, including recording, paste and Undo.
    /// Deliberately hidden rows stay hidden until explicitly revealed or reauthored.
    pub(super) fn sync_authored(&mut self, project: &Project, generation: u64) {
        let previous = std::mem::take(&mut self.authored);
        let mut current = HashSet::new();
        if project.has_device_automation() || project.has_group_device_automation() {
            let visible: HashSet<_> = self.extra.iter().map(lane_key).collect();
            self.append_authored(project, generation, None, |key| {
                current.insert(key) && !previous.contains(&key) && !visible.contains(&key)
            });
        }
        self.extra.retain(|entry| {
            let key = lane_key(entry);
            !previous.contains(&key)
                || current.contains(&key)
                || self.known.iter().any(|known| known.target == entry.target)
        });
        self.authored = current;
    }

    fn append_authored(
        &mut self,
        project: &Project,
        generation: u64,
        resolved_owner: Option<Owner>,
        mut include: impl FnMut(LaneKey) -> bool,
    ) {
        let owners = match resolved_owner {
            Some(owner) => vec![owner],
            None => std::iter::once(Owner::Main)
                .chain(
                    project
                        .tracks()
                        .iter()
                        .map(|track| Owner::Track(track.id())),
                )
                .chain(
                    project
                        .return_tracks()
                        .iter()
                        .map(|track| Owner::Return(track.id())),
                )
                .collect(),
        };
        for owner in owners {
            let skip_shared_source = resolved_owner.is_none()
                && matches!(owner, Owner::Track(track_id)
                if project.track(track_id).is_some_and(|track| {
                    track.source_id().is_some() && !track.receives_source_audio()
                }));
            for (device, _) in devices(project, owner) {
                let inside = inside_group(project, owner, device.id());
                if inside.is_none()
                    && skip_shared_source
                    && project
                        .device_location(device.id())
                        .is_some_and(|location| {
                            matches!(location.owner, hex_project::DeviceOwner::Source(_))
                        })
                {
                    continue;
                }
                let lanes = match inside.and_then(|track| project.track(track)) {
                    Some(track) => track
                        .group_device_automation()
                        .iter()
                        .find(|entry| entry.device == device.id())
                        .map_or(&[][..], |entry| entry.lanes.as_slice()),
                    // Includes controls that only tracks inside the group change.
                    None => device.playback_automation(),
                };
                for lane in lanes {
                    let key = (owner, device.id(), lane.target);
                    if !include(key) {
                        continue;
                    }
                    let entry = self
                        .main
                        .iter()
                        .chain(&self.known)
                        .find(|entry| lane_key(entry) == key)
                        .cloned()
                        .or_else(|| match lane.target {
                            DeviceAutomationTarget::Vst3 { .. } => {
                                Entry::saved_vst3(project, generation, owner, device.id(), lane)
                            }
                            _ => Entry::read(project, generation, owner, device.id(), lane.target),
                        });
                    if let Some(entry) = entry {
                        self.extra.push(entry);
                    }
                }
            }
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn main_target_for_test(&self) -> Option<Target> {
        self.main.last().map(|entry| entry.target)
    }

    pub(in crate::editor) fn display_end(&self, project: &Project) -> Option<u64> {
        self.main
            .iter()
            .chain(&self.extra)
            .filter_map(|entry| entry.end)
            .chain(
                self.draft
                    .as_ref()
                    .and_then(|draft| draft.points.last())
                    .map(|point| point.beat),
            )
            .chain(
                self.curve_draft
                    .as_ref()
                    .and_then(|draft| draft.points.last())
                    .map(|point| point.beat),
            )
            .chain(
                self.transform_draft
                    .as_ref()
                    .and_then(|draft| draft.points.last())
                    .map(|point| point.beat),
            )
            .chain(
                self.pending
                    .as_ref()
                    .and_then(|pending| pending.points.last())
                    .map(|point| point.beat),
            )
            .max()
            .and_then(|beat| project.tempo_map().beat_to_frame(beat).ok())
    }

    pub(in crate::editor) fn pointer_active(&self) -> bool {
        self.draft.is_some()
            || self.curve_draft.is_some()
            || self.transform_draft.is_some()
            || self.group.drag.is_some()
            || self.marquee.is_some()
    }

    pub(in crate::editor) fn point_draft_active(&self) -> bool {
        self.group.drag.is_some()
            || self.draft.is_some()
            || self.curve_draft.is_some()
            || self.transform_draft.is_some()
    }

    pub(in crate::editor) fn extra_height(&self, owner: Owner) -> f32 {
        self.extra
            .iter()
            .filter(|entry| entry.target.owner == owner)
            .count() as f32
            * LANE_HEIGHT
    }

    /// Changing the preview never moves, hides or creates a dedicated row.
    pub(super) fn replace_main(&mut self, entry: Entry) {
        let previous = self.take_main(entry.target.owner);
        if previous.is_none_or(|old| old.target != entry.target) {
            self.selected = None;
            self.range = None;
            self.group.span = None;
        }
        self.main.push(entry);
    }

    fn take_main(&mut self, owner: Owner) -> Option<Entry> {
        if self.vst3_focus.is_some_and(|focus| focus.0 == owner) {
            self.vst3_focus = None;
        }
        let index = self.main.iter().position(|old| old.target.owner == owner)?;
        Some(self.main.remove(index))
    }

    pub(in crate::editor) fn clear_main(&mut self, owner: Owner) {
        self.group.span = None;
        self.take_main(owner);
        self.selected = None;
        self.range = None;
    }

    pub(in crate::editor) fn has_main(&self, owner: Owner) -> bool {
        self.main.iter().any(|entry| entry.target.owner == owner)
    }

    pub(super) fn entry(&self, target: Target) -> Option<&Entry> {
        self.main
            .iter()
            .chain(&self.extra)
            .find(|entry| entry.target == target)
    }

    pub(super) fn points(&self, state: &ViewState, target: Target) -> Vec<AutomationPoint> {
        self.points_ref(&state.project, target).to_vec()
    }

    /// Displayed points (draft, then pending, then canonical) without copying.
    pub(super) fn points_ref<'a>(
        &'a self,
        project: &'a Project,
        target: Target,
    ) -> &'a [AutomationPoint] {
        self.preview_points(|candidate| candidate == target)
            .unwrap_or_else(|| {
                target
                    .lane(project)
                    .map_or(&[], |lane| lane.points.as_slice())
            })
    }

    /// What the group's control plays with the lanes of the tracks inside added,
    /// following the gesture in progress on any of them.
    pub(super) fn final_lane<'a>(
        &self,
        project: &'a Project,
        target: Target,
    ) -> Option<std::borrow::Cow<'a, DeviceAutomation>> {
        if target.inside.is_some() {
            return None;
        }
        let track = std::cell::Cell::new(None);
        let points = self.preview_points(|candidate| {
            let edits = candidate == target
                || (candidate.inside.is_some()
                    && candidate.generation == target.generation
                    && candidate.device == target.device
                    && candidate.kind == target.kind);
            if edits {
                track.set(candidate.inside);
            }
            edits
        });
        let edited = points.map(|points| hex_project::EditedLane {
            track: track.get(),
            points,
        });
        project.final_automation(target.device, target.kind, edited)
    }

    /// An empty preview means deletion. No preview leaves the canonical lane in charge.
    pub(in crate::editor) fn parameter_preview(
        &self,
        generation: u64,
        device: &Device,
        kind: DeviceAutomationTarget,
        vst3_class: Option<[u8; 16]>,
    ) -> Option<&[AutomationPoint]> {
        self.preview_points(|target| {
            target.inside.is_none()
                && target.generation == generation
                && target.device == device.id()
                && target.kind == kind
                && target.vst3_class == vst3_class
                && target
                    .provider
                    .is_none_or(|provider| provider == device.state().type_id())
        })
    }

    fn preview_points(&self, matches: impl Fn(Target) -> bool) -> Option<&[AutomationPoint]> {
        if let Some(points) = self.group.device_points(&matches) {
            return Some(points);
        }
        if let Some(draft) = self.draft.as_ref().filter(|draft| matches(draft.target)) {
            return Some(&draft.points);
        }
        if let Some(draft) = self
            .curve_draft
            .as_ref()
            .filter(|draft| matches(draft.target))
        {
            return Some(&draft.points);
        }
        if let Some(draft) = self
            .transform_draft
            .as_ref()
            .filter(|draft| matches(draft.target))
        {
            return Some(&draft.points);
        }
        if let Some(pending) = self
            .pending
            .as_ref()
            .filter(|pending| matches(pending.target))
        {
            return Some(&pending.points);
        }
        None
    }
}
