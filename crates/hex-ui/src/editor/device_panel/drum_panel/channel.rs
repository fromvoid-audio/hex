//! A channel's device controls belong to the channel. The grid belongs to the
//! selected rack and survives switches between that rack and its channels.
use super::*;
use hex_project::TrackCommand;
use hex_session::service::PluginEffectDestination;

pub(in crate::editor) fn project_pads(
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
        let Some(pad) = std::rc::Rc::make_mut(pads)
            .iter_mut()
            .find(|pad| pad.receive_note == receive_note)
        else {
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
    let (Some((device, _)), Some(state), Some(selected), Some(DevicePanelOwner::Track(owner))) = (
        view.device_panel.drum_pad,
        view.state.as_ref(),
        view.selected_track,
        next,
    ) else {
        return false;
    };
    // The Console can select a channel directly while the grid still belongs
    // to the rack. Resolve both sides before deciding to discard its state.
    let Some(track) = state.project.track(selected) else {
        return false;
    };
    let rack = track.drum_rack().unwrap_or(selected);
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

    fn load_slot(
        self,
        view: &EditorView,
    ) -> Result<(TrackId, &rack::DrumRackPadSummary), &'static str> {
        let state = view
            .state
            .as_deref()
            .filter(|s| self.valid(view.project_generation, s))
            .ok_or("drum rack changed · try again")?;
        let rack = view
            .selected_track
            .and_then(|id| state.project.track(id))
            .filter(|t| t.instrument().is_some_and(|d| d.id() == self.device))
            .ok_or("select the drum rack to load its pads")?;
        let pad = view
            .device_panel
            .drum_grids
            .get(&self.device)
            .and_then(|grid| grid.cache.as_ref())
            .and_then(|(_, pads)| pads.get(usize::from(self.receive_note)))
            .filter(|pad| pad.pad_id == self.pad)
            .ok_or("pad changed · try again")?;
        Ok((rack.id(), pad))
    }

    pub(in crate::editor::device_panel) fn pick_plugin(
        self,
        view: &mut EditorView,
        selection: &hex_plugin_catalog::PluginSelection,
        cx: &mut Context<EditorView>,
    ) {
        if self.current_rack(view) != Some(self.device)
            || !chain::expanded(view, self.device, false)
        {
            view.device_panel.message = Some("device insertion cancelled · pad changed".into());
            return;
        }
        self.load_plugin(view, selection, cx);
    }

    fn load_plugin(
        self,
        view: &mut EditorView,
        selection: &hex_plugin_catalog::PluginSelection,
        cx: &mut Context<EditorView>,
    ) {
        let destination = self.load_slot(view).and_then(|(rack, pad)| {
            if selection.role != hex_plugin_catalog::PluginRole::Instrument
                || pad.occupied_type.is_some()
            {
                return Err("choose an empty pad for the plug-in instrument");
            }
            let project = &view.state.as_ref().ok_or("project changed")?.project;
            Ok(PluginEffectDestination::NewDrumPad {
                rack,
                receive_note: self.receive_note,
                play_note: pad.play_note,
                track_identity: project.next_identity(),
            })
        });
        let destination = match destination {
            Ok(target) => target,
            Err(message) => {
                view.device_panel.message = Some(message.into());
                return;
            }
        };
        view.insert_plugin_effect(selection, destination, None, cx);
        if view.error.is_none() && view.device_panel.pending_plugin_effect.is_some() {
            view.device_panel.message = None;
            self.open(view);
        }
    }

    pub(super) fn drop_on_tile(
        self,
        view: &mut EditorView,
        payload: &drag::NativeDeviceDrag,
        window: &mut Window,
        cx: &mut Context<EditorView>,
    ) {
        let Some((track, instrument)) = self.channel(view) else {
            if let drag::NativeDeviceDragSource::PluginEffect(drag::PluginDrag::Vst3(selection)) =
                &payload.source
            {
                let active = Self::active_drag(view, payload);
                view.clear_native_device_drag(payload);
                if active && finalize_controls(view, cx) {
                    self.load_plugin(view, selection, cx);
                } else if !active {
                    view.device_panel.message =
                        Some("device drop canceled · project changed".into());
                }
                cx.notify();
                return;
            }
            let edit = Self::dropped_edit(view, payload, usize::MAX);
            self.assign(view, edit, cx);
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

pub(super) fn edit_command(track: TrackId, edit: Edit) -> Result<Command, &'static str> {
    let command = match edit {
        Edit::Clear => TrackCommand::RemoveTrack(track),
        Edit::Rename(name) => TrackCommand::RenameTrack { track, name },
        Edit::Playback(play_note, _) => TrackCommand::SetDrumPadPlayNote { track, play_note },
        Edit::Group(_, rack::PadGroupEdit::Mute(muted)) => TrackCommand::Mute { track, muted },
        Edit::Group(_, rack::PadGroupEdit::Solo(_)) => TrackCommand::ToggleSolo {
            track,
            exclusive: false,
        },
        Edit::Group(_, rack::PadGroupEdit::Color(index)) => {
            let color = match index {
                0 => hex_project::ElementColor::Gray,
                _ => *hex_project::ElementColor::TRACK_CHOICES
                    .get(usize::from(index - 1))
                    .ok_or("invalid pad color")?,
            };
            TrackCommand::SetTrackColor { track, color }
        }
        _ => return Err("pad changed · use the selected chain"),
    };
    Ok(command.into())
}

impl Target {
    /// The picker and tile drops create a channel only for a vacant key.
    /// Existing kit instruments retain their embedded effects and settings.
    pub(super) fn assign(
        self,
        view: &mut EditorView,
        edit: Result<Edit, &'static str>,
        cx: &mut Context<EditorView>,
    ) {
        let edit = edit.and_then(|edit| {
            if !matches!(edit, Edit::Load(_) | Edit::Copy(_)) {
                return Ok(edit);
            }
            let (rack, pad) = self.load_slot(view)?;
            if pad.occupied_type.is_some() {
                return Ok(edit);
            }
            let instrument = match edit {
                Edit::Load(id) => hex_devices::native_leaf_instrument_registry()
                    .and_then(|reg| reg.default_state(id))
                    .map_err(|_| "cannot load this pad instrument")?,
                Edit::Copy(source) => view
                    .state
                    .as_ref()
                    .and_then(|state| state.project.device(source))
                    .ok_or("instrument no longer exists")?
                    .state()
                    .clone(),
                _ => return Ok(edit),
            };
            if !rack::is_supported_pad_instrument(instrument.type_id()) {
                return Err("unsupported pad instrument");
            }
            Ok(Edit::NewChannel {
                rack,
                play_note: pad.play_note,
                instrument,
            })
        });
        self.apply(view, edit, cx);
    }
}
