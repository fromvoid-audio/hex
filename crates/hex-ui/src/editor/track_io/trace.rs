//! Transient route inspection. Walk only toward sources on the input side
//! and toward sinks on the output side. Shared buses never pull in siblings.
use super::*;
use hex_project::{RoutingCommand, RoutingOwner as Owner};
use std::collections::{BTreeMap, BTreeSet};

type Graph = BTreeMap<Owner, Vec<Owner>>;
fn visit(graph: &Graph, root: Owner) -> BTreeSet<Owner> {
    let mut pending = vec![root];
    let mut seen = BTreeSet::new();
    while let Some(node) = pending.pop() {
        if seen.insert(node)
            && let Some(next) = graph.get(&node)
        {
            pending.extend(next);
        }
    }
    seen
}

fn trace(project: &Project, from: Owner, to: Owner) -> BTreeSet<Owner> {
    let mut forward = Graph::new();
    let mut back = Graph::new();
    let mut add = |source, target| {
        forward.entry(source).or_default().push(target);
        back.entry(target).or_default().push(source);
    };
    for track in project.tracks() {
        let src = Owner::Track(track.id());
        if let Some(output) = project.effective_track_output(track.id()).flatten() {
            add(src, output);
        }
        for send in track.sends() {
            add(src, Owner::Return(send.return_track()));
        }
        for &(id, _) in track.send_lanes() {
            add(src, Owner::Return(id));
        }
    }
    for bus in project.return_tracks() {
        add(Owner::Return(bus.id()), Owner::Main);
    }
    for f in project.return_feeds() {
        add(Owner::Return(f.source()), Owner::Return(f.destination()));
    }
    for f in project.audio_feeds() {
        add(f.source(), Owner::Track(f.destination()));
    }
    for f in project.midi_routes() {
        add(Owner::Track(f.source()), Owner::Track(f.destination()));
    }
    for f in project.device_output_routes() {
        if let Ok(source) = project.device_output_source_owner(f.device) {
            add(source, f.destination.into_routing_owner());
        }
    }
    for f in project.sidechains() {
        if let Ok(target) = project.sidechain_destination(f.device) {
            add(Owner::Track(f.source), target);
        }
    }
    let mut result = visit(&back, from);
    result.extend(visit(&forward, to));
    result
}

pub(super) struct Trace {
    endpoints: (Owner, Owner),
    epoch: (u64, u64, EditorMode),
    path: BTreeSet<Owner>,
}

impl EditorView {
    pub(in crate::editor) fn hover_route(
        &mut self,
        from: Owner,
        to: Owner,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let slot = &mut self.tracks.io.trace;
        let endpoints = (from, to);
        let epoch = (self.project_generation, state.revision, self.mode);
        if hovered {
            if slot
                .as_ref()
                .is_some_and(|t| t.endpoints == endpoints && t.epoch == epoch)
            {
                return;
            }
            *slot = Some(Trace {
                endpoints,
                epoch,
                path: trace(&state.project, from, to),
            });
        } else if slot.as_ref().is_some_and(|t| t.endpoints == endpoints) {
            *slot = None;
        } else {
            return;
        }
        cx.notify();
    }

    pub(super) fn hover_route_candidate(
        &mut self,
        command: &Command,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.state.as_ref().map(|s| &s.project) else {
            return;
        };
        let (from, to) = match command.as_routing() {
            Some(RoutingCommand::SetTrackOutput { track, destination }) => {
                let to = match destination {
                    TrackOutputDestination::Default => project
                        .track(*track)
                        .and_then(Track::parent_group)
                        .map_or(Owner::Main, Owner::Track),
                    TrackOutputDestination::Main => Owner::Main,
                    TrackOutputDestination::Track(id) => Owner::Track(*id),
                    TrackOutputDestination::Return(id) => Owner::Return(*id),
                    TrackOutputDestination::SendsOnly => return,
                };
                (Owner::Track(*track), to)
            }
            Some(RoutingCommand::AssignTrackAudioInput {
                source: Some(src),
                destination,
            }) => (*src, Owner::Track(*destination)),
            Some(RoutingCommand::SetMidiSource {
                source: Some(src),
                destination,
            }) => (Owner::Track(*src), Owner::Track(*destination)),
            _ => return,
        };
        self.hover_route(from, to, hovered, cx);
    }

    pub(in crate::editor) fn signal_path_contains(&self, owner: Owner) -> bool {
        self.tracks.io.trace.as_ref().is_some_and(|trace| {
            self.state.as_ref().is_some_and(|state| {
                trace.epoch == (self.project_generation, state.revision, self.mode)
            }) && trace.path.contains(&owner)
        })
    }
    pub(in crate::editor) fn signal_path_marker(
        &self,
        owner: Owner,
        cx: &gpui::App,
    ) -> Option<Div> {
        if !self.signal_path_contains(owner) {
            return None;
        }
        Some(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(3.))
                .bg(rgb(theme::color_in(cx, theme::PaletteRole::Primary)))
                .debug_selector(move || match owner {
                    Owner::Track(id) => format!("route-track-{}", id.value()),
                    Owner::Return(id) => format!("route-return-{}", id.value()),
                    Owner::Main => "route-main".into(),
                }),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use hex_project::{Created, Editor, TrackCommand, TrackSelectionIds};
    #[test]
    fn a_shared_return_does_not_light_siblings_or_the_dry_path_of_a_send() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let mut track = |name: &str| match editor
            .execute(Command::from(TrackCommand::AddTrack { name: name.into() }))
            .unwrap()
        {
            Created::Track(id) => id,
            _ => panic!("track"),
        };
        let a = track("a");
        let b = track("b");
        let Created::Track(group) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[a]).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        let Created::ReturnTrack(bus) = editor
            .execute(Command::from(TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        for id in [a, b] {
            editor
                .execute(Command::from(TrackCommand::SetReturnSend {
                    track: id,
                    return_track: bus,
                    gain: 0.5,
                }))
                .unwrap();
        }
        let a = Owner::Track(a);
        let group = Owner::Track(group);
        let bus = Owner::Return(bus);
        assert_eq!(
            trace(editor.project(), a, a),
            BTreeSet::from([a, group, bus, Owner::Main])
        );
        assert_eq!(
            trace(editor.project(), a, bus),
            BTreeSet::from([a, bus, Owner::Main])
        );
        assert_eq!(
            trace(editor.project(), group, group),
            BTreeSet::from([a, group, Owner::Main])
        );
    }
}
