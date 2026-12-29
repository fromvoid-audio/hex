//! A channel's device controls belong to the channel. The grid belongs to the
//! selected rack and survives switches between that rack and its channels.
use super::*;

pub(super) fn project_pads(
    pads: &mut std::rc::Rc<Vec<rack::DrumRackPadSummary>>,
    project: &hex_project::Project,
    rack: TrackId,
) -> u128 {
    let mut keys = 0;
    for track in project
        .tracks()
        .iter()
        .filter(|t| t.drum_rack() == Some(rack))
    {
        let hex_project::TrackKind::DrumPad {
            receive_note,
            play_note,
        } = track.kind()
        else {
            continue;
        };
        let Some(pad) = std::rc::Rc::make_mut(pads).get_mut(usize::from(receive_note)) else {
            continue;
        };
        keys |= 1u128 << receive_note;
        pad.play_note = play_note;
        pad.muted = track.muted();
        pad.soloed = track.soloed();
        pad.name = track.name().to_owned();
        pad.occupied_type = track.instrument().map(|d| d.state().type_id());
        pad.color = hex_project::ElementColor::TRACK_CHOICES
            .iter()
            .position(|c| *c == track.color())
            .and_then(|i| u8::try_from(i + 1).ok())
            .unwrap_or_default();
    }
    keys
}

pub(in crate::editor::device_panel) fn expanded(
    view: &EditorView,
    project: &hex_project::Project,
    rack: TrackId,
) -> Option<TrackId> {
    let (device, pad) = view.device_panel.drum_pad?;
    let grid = view.device_panel.drum_grids.get(&device)?;
    if grid.chain_expanded != Some(true) {
        return None;
    }
    let instrument = project.track(rack)?.instrument()?;
    if instrument.id() != device {
        return None;
    }
    let (state, pads) = grid.cache.as_ref()?;
    if state != instrument.state() {
        return None;
    }
    let pitch = pads.iter().find(|p| p.pad_id == pad)?.receive_note;
    project
        .drum_pad_track(rack, pitch)
        .map(hex_project::Track::id)
}

pub(in crate::editor::device_panel) fn keep_grid(
    view: &EditorView,
    next: Option<DevicePanelOwner>,
) -> bool {
    let (Some((device, _)), Some(state), Some(rack), Some(DevicePanelOwner::Track(owner))) = (
        view.device_panel.drum_pad,
        view.state.as_ref(),
        view.selected_track,
        next,
    ) else {
        return false;
    };
    state
        .project
        .track(rack)
        .and_then(hex_project::Track::instrument)
        .is_some_and(|d| d.id() == device)
        && (owner == rack
            || state
                .project
                .track(owner)
                .and_then(hex_project::Track::drum_rack)
                == Some(rack))
}

impl Target {
    pub(super) fn channel(self, view: &EditorView) -> Option<(TrackId, DeviceId)> {
        let state = view.state.as_ref()?;
        let rack = view.selected_track?;
        if !self.valid(view.project_generation, state)
            || state.project.track(rack)?.instrument()?.id() != self.device
        {
            return None;
        }
        let channel = state.project.drum_pad_track(rack, self.receive_note)?;
        Some((channel.id(), channel.instrument()?.id()))
    }

    pub(super) fn open(self, view: &mut EditorView) {
        view.device_panel.drum_pad = Some((self.device, self.pad));
        chain::set_expanded(view, self.device, true);
    }

    pub(super) fn drop_on_tile(
        self,
        view: &mut EditorView,
        payload: &drag::NativeDeviceDrag,
        window: &mut Window,
        cx: &mut Context<EditorView>,
    ) {
        let Some((track, instrument)) = self.channel(view) else {
            self.drop_device(view, payload, usize::MAX, cx);
            return;
        };
        let replace = matches!(
            payload.source,
            drag::NativeDeviceDragSource::Browser {
                class: NativeDeviceClass::Instrument,
                ..
            }
        ) || payload.source.is_catalog_vst3_instrument();
        let target = drag::NativeDeviceDropTarget {
            track,
            section: hex_project::DeviceChainSection::Main,
            before: None,
            replace: replace.then_some(instrument),
        };
        if view.drop_native_device(payload, target, window, cx) {
            self.open(view);
        }
    }
}
