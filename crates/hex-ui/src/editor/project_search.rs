//! A temporary index of one immutable project revision. Navigation never
//! interprets a row number against a newer document or a different query.
mod explain;
use super::{
    EditorMode, EditorView, device_automation,
    device_panel::{self, DevicePanelOwner as Owner},
    viewport::Viewport,
    zoom_fit,
};
use crate::theme::{self, PaletteRole};
use gpui::{
    AppContext, Context, Div, Entity, FocusHandle, Subscription, Window, div, prelude::*, px, rgb,
};
use hex_lattice_contract::DeviceAutomationTarget as Parameter;
use hex_project::{
    AssetId, ClipId, DeviceId, Project, SceneId, SectionId, SessionCellContent, TrackId,
};
use hex_widgets::{TextInput, TextInputChanged, TextInputConfig, TextInputKind};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Gain(TrackId),
    Output(TrackId),
    Channel(Owner),
    Clip(TrackId, ClipId),
    Device(Owner, DeviceId, Option<Parameter>),
    Scene(SceneId),
    Cell(TrackId, SceneId),
    Section(SectionId, u64, u64),
    Sample(AssetId),
}

struct Row {
    label: String,
    folded: String,
    target: Target,
}

#[derive(Default)]
struct Index(Vec<Row>);

impl Index {
    fn push(&mut self, label: String, target: Target) {
        self.0.push(Row {
            folded: label.to_lowercase(),
            label,
            target,
        });
    }
    fn channel(&mut self, p: &Project, owner: Owner, name: &str) {
        self.push(format!("track · {name}"), Target::Channel(owner));
        for (i, (device, class)) in device_automation::devices(p, owner).into_iter().enumerate() {
            let id = device.id();
            let title = format!(
                "{name} · {} {}",
                device_automation::device_display_name(class, device),
                i + 1
            );
            self.push(format!("device · {title}"), Target::Device(owner, id, None));
            let mut parameter = |label: &str, kind| {
                if hex_engine::project_device_automation_target_supported(p, id, kind) {
                    self.push(
                        format!("parameter · {label} · {title}"),
                        Target::Device(owner, id, Some(kind)),
                    );
                }
            };
            parameter("on/off", Parameter::HostBypass);
            parameter("input gain", Parameter::HostInputGain);
            parameter("output gain", Parameter::HostOutputGain);
            if let Ok(view) = hex_engine::native_device_view_for_class(class, device.state()) {
                for param in &view.parameters {
                    if param.semantics.is_some() {
                        parameter(
                            param.descriptor.label.as_str(),
                            Parameter::Parameter(param.descriptor.id),
                        );
                    }
                }
            }
        }
    }
    fn build(p: &Project, alive: std::sync::Weak<()>) -> Self {
        let mut index = Self::default();
        let filename = |id| {
            p.asset(id)
                .and_then(|a| a.path().file_name())
                .map(|s| s.to_string_lossy())
                .unwrap_or_default()
        };
        for (n, t) in p.tracks().iter().enumerate() {
            if alive.strong_count() == 0 {
                return Self::default();
            }
            let name = format!("{} · {}", n + 1, t.name());
            index.channel(p, Owner::Track(t.id()), &name);
            for (i, c) in t.clips().iter().enumerate() {
                index.push(
                    format!(
                        "audio clip {} · {} · {name} · {}",
                        i + 1,
                        c.name(),
                        filename(c.asset())
                    ),
                    Target::Clip(t.id(), c.id()),
                );
            }
            for (i, c) in t.midi_clips().iter().enumerate() {
                index.push(
                    format!("midi clip {} · {} · {name}", i + 1, c.name()),
                    Target::Clip(t.id(), c.id()),
                );
            }
        }
        for t in p.return_tracks() {
            if alive.strong_count() == 0 {
                return Self::default();
            }
            index.channel(p, Owner::Return(t.id()), &format!("return · {}", t.name()));
        }
        index.channel(p, Owner::Main, "main");
        for s in p.arrangement_sections() {
            if let (Ok(start), Ok(end)) = (
                p.tempo_map().beat_to_frame(s.start()),
                p.tempo_map().beat_to_frame(s.end()),
            ) {
                index.push(
                    format!("arrangement scene · {}", s.name()),
                    Target::Section(s.id(), start, end),
                );
            }
        }
        let mut scenes = std::collections::BTreeMap::new();
        for (i, s) in p.scenes().iter().enumerate() {
            let name = format!("session scene {} · {}", i + 1, s.name());
            index.push(name.clone(), Target::Scene(s.id()));
            scenes.insert(s.id(), name);
        }
        for cell in p.session_cells() {
            let (Some(t), Some(s)) = (p.track(cell.track()), scenes.get(&cell.scene())) else {
                continue;
            };
            let name = match cell.content() {
                SessionCellContent::Stop => continue,
                SessionCellContent::Midi(c) => format!("midi clip · {}", c.name()),
                SessionCellContent::Audio(c) => {
                    format!("audio clip · {} · {}", c.name(), filename(c.asset()))
                }
            };
            index.push(
                format!("{name} · {} · {s}", t.name()),
                Target::Cell(t.id(), cell.scene()),
            );
        }
        for a in p.importable_assets() {
            if let Some(name) = a.path().file_name() {
                index.push(
                    format!("sample · {}", name.to_string_lossy()),
                    Target::Sample(a.id()),
                );
            }
        }
        index
    }
    fn matches(&self, query: &str) -> Vec<usize> {
        let query = query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        self.0
            .iter()
            .enumerate()
            .filter(|(_, r)| terms.iter().all(|word| r.folded.contains(word)))
            .map(|(i, _)| i)
            .collect()
    }
}

pub(super) struct Search {
    _lifetime: Arc<()>,
    previous: Option<FocusHandle>,
    input: Entity<TextInput>,
    explanation: Option<explain::Query>,
    _changed: Subscription,
    stamp: (u64, u64),
    project: std::sync::Weak<Project>,
    index: Option<Index>,
    matches: Vec<usize>,
    selected: usize,
}
impl Search {
    fn filter(&mut self, cx: &gpui::App) {
        if let Some(index) = &self.index {
            self.matches = index.matches(self.input.read(cx).text());
        }
        self.selected = 0;
    }
    fn target(&self, i: usize) -> Option<Target> {
        Some(self.index.as_ref()?.0.get(*self.matches.get(i)?)?.target)
    }
}
impl EditorView {
    fn search_current(&self, s: &Search) -> bool {
        self.state.as_ref().is_some_and(|state| {
            s.stamp == (self.project_generation, state.revision)
                && s.explanation.is_none_or(|q| q.current(self))
                && std::ptr::eq(s.project.as_ptr(), Arc::as_ptr(&state.project))
        })
    }
    pub(super) fn open_project_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_jumps(None, window, cx);
    }
    fn open_jumps(
        &mut self,
        explanation: Option<explain::Query>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_blocking_overlay()
            || device_panel::source_sampler_edit_active(self)
            || !device_panel::finalize_controls(self, cx)
        {
            return;
        }
        let Some(state) = &self.state else { return };
        let stamp = (self.project_generation, state.revision);
        let project = Arc::clone(&state.project);
        let previous = window.focused(cx);
        let active = theme::ActiveTheme::get(cx);
        let input = cx.new(|cx| {
            TextInput::new(
                cx,
                TextInputConfig {
                    id: "project-search-input".into(),
                    kind: TextInputKind::Search,
                    style: theme::control_style(active),
                    action_style: theme::action_style(active),
                    font_family: theme::FONT_FAMILY.into(),
                    placeholder: theme::text(if explanation.is_some() {
                        "filter explanations…"
                    } else {
                        "search project…"
                    }),
                    clear_name: theme::text("clear search"),
                    clear_glyph: theme::text("×"),
                    max_bytes: 256,
                },
            )
        });
        let changed = cx.subscribe(&input, |view: &mut Self, _, _: &TextInputChanged, cx| {
            if let Some(s) = &mut view.project_search {
                s.filter(cx);
                cx.notify();
            }
        });
        input.read(cx).focus(window);
        let id = input.entity_id();
        let lifetime = Arc::new(());
        let alive = Arc::downgrade(&lifetime);
        self.project_search = Some(Search {
            _lifetime: lifetime,
            stamp,
            project: Arc::downgrade(&project),
            input,
            previous,
            explanation,
            _changed: changed,
            index: None,
            matches: vec![],
            selected: 0,
        });
        let task = cx.background_executor().spawn(async move {
            match explanation {
                Some(query) => query.build(&project),
                None => Index::build(&project, alive),
            }
        });
        cx.spawn(async move |this, cx| {
            let index = task.await;
            let _ = this.update(cx, |v, cx| {
                if let Some(s) = v
                    .project_search
                    .as_mut()
                    .filter(|s| s.input.entity_id() == id)
                {
                    s.index = Some(index);
                    s.filter(cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn search_reveal_track(&mut self, id: TrackId) {
        let Some(p) = self.state.as_ref().map(|s| &s.project) else {
            return;
        };
        let Some(t) = p.track(id) else { return };
        let projection = &mut self.timeline_nav.arrangement_focus.projection;
        if projection.tag_filter().is_some_and(|tag| !t.has_tag(tag)) {
            projection.set_tag_filter(None);
        }
        let mut parent = t.parent_group();
        for _ in 0..hex_project::MAX_TRACKS {
            let Some(group) = parent else { break };
            if projection.folded(group) {
                projection.toggle_fold(group);
            }
            parent = p.track(group).and_then(|t| t.parent_group());
        }
        self.timeline_nav.arrangement_focus.reveal_created_track(id);
        self.reconcile_arrangement_focus();
    }
    fn search_channel(&mut self, owner: Owner, w: &mut Window, cx: &mut Context<Self>) {
        self.set_mode(EditorMode::Arrangement);
        match owner {
            Owner::Track(id) => {
                self.search_reveal_track(id);
                device_panel::navigate_to_track(self, id, w, cx);
            }
            Owner::Return(id) => {
                self.focus_return_details(id, w, cx);
            }
            Owner::Main => device_panel::select_main(self, w, cx),
            Owner::Source(_) => {}
        }
    }
    fn search_jump(&mut self, target: Target, w: &mut Window, cx: &mut Context<Self>) {
        if !self
            .project_search
            .as_ref()
            .is_some_and(|s| self.search_current(s))
        {
            return;
        }
        self.project_search = None;
        self.focus.focus(w);
        match target {
            Target::Gain(track) => {
                self.search_channel(Owner::Track(track), w, cx);
                self.show_gain_lane(track, w, cx);
            }
            Target::Output(track) => {
                self.search_channel(Owner::Track(track), w, cx);
                self.toggle_track_io_menu(
                    super::track_io::TrackIoMenu {
                        track,
                        kind: super::track_io::TrackIoMenuKind::Output,
                        generation: self.project_generation,
                    },
                    w,
                    cx,
                );
            }
            Target::Channel(owner) => self.search_channel(owner, w, cx),
            Target::Clip(track, id) => {
                self.search_channel(Owner::Track(track), w, cx);
                self.select_clip_header(track, id, gpui::Modifiers::default(), w, cx);
                self.apply_zoom_fit(zoom_fit::Target::Arrange, false);
            }
            Target::Device(owner, id, kind) => {
                self.search_channel(owner, w, cx);
                self.open_device_chain(w, cx);
                self.reconcile_device_panel_owner(cx);
                self.device_panel.select_only(Some(id));
                self.device_panel.reveal_after_prepare_device(id);
                if let Some(kind) = kind
                    && let Some(state) = &self.state
                    && let Some(entry) = device_automation::Entry::read(
                        &state.project,
                        self.project_generation,
                        owner,
                        id,
                        kind,
                    )
                {
                    self.automation_menu_action(
                        device_automation::Action::Show(Box::new(entry), false),
                        w,
                        cx,
                    );
                }
            }
            Target::Scene(id) => {
                self.set_mode(EditorMode::Session);
                self.select_session_scene(id);
            }
            Target::Cell(track, id) => {
                self.set_mode(EditorMode::Session);
                self.search_reveal_track(track);
                self.select_session_cell(track, id);
            }
            Target::Sample(id) => self.jump_project_sample(id, w, cx),
            Target::Section(id, start, end) => {
                self.set_mode(EditorMode::Arrangement);
                self.select_section_metadata(Some(id));
                self.install_arranger_navigation(Viewport {
                    start,
                    length: end.saturating_sub(start).max(1),
                });
            }
        }
        cx.notify();
    }
    pub(super) fn project_search_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let s = self.project_search.as_ref()?;
        let active = theme::ActiveTheme::get(cx);
        let id = s.input.entity_id();
        let stale = !self.search_current(s);
        let mut panel = div()
            .flex()
            .flex_col()
            .w(px(560.))
            .max_w_full()
            .p_3()
            .gap_1()
            .bg(rgb(active.color(PaletteRole::Raised)))
            .when_some(s.explanation, |panel, q| {
                panel.child(div().truncate().child(theme::text(q.title(self))))
            })
            .child(s.input.clone());
        let count = s.matches.len();
        let status = if stale {
            "source changed · close and reopen".into()
        } else if s.index.is_none() {
            "searching…".into()
        } else if count == 0 {
            "no matches".into()
        } else {
            format!(
                "{} / {count} · ↑ ↓ select · enter jump · esc close",
                s.selected + 1
            )
        };
        if !stale && let Some(index) = &s.index {
            let start = s.selected.saturating_sub(3).min(count.saturating_sub(8));
            for (i, key) in s.matches.iter().enumerate().skip(start).take(8) {
                let row = &index.0[*key];
                let target = row.target;
                panel = panel.child(
                    div()
                        .id(("project-search-row", i))
                        .px_2()
                        .py_1()
                        .cursor_pointer()
                        .truncate()
                        .when(i == s.selected, |row| {
                            row.bg(rgb(active.color(PaletteRole::PrimaryDark)))
                        })
                        .child(theme::text(row.label.clone()))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if v.project_search.as_ref().is_some_and(|s| {
                                s.input.entity_id() == id && s.target(i) == Some(target)
                            }) {
                                v.search_jump(target, w, cx);
                            }
                        })),
                );
            }
        }
        Some(
            div()
                .modal_mouse()
                .id("project-search")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(theme::modal_backdrop(active))
                .capture_key_down(cx.listener(move |v, event: &gpui::KeyDownEvent, w, cx| {
                    let Some(s) = v
                        .project_search
                        .as_mut()
                        .filter(|s| s.input.entity_id() == id)
                    else {
                        return;
                    };
                    let count = s.matches.len();
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            if let Some(previous) = &s.previous {
                                previous.focus(w)
                            } else {
                                v.focus.focus(w)
                            }
                            v.project_search = None;
                        }
                        "up" if count > 0 => {
                            s.selected = s.selected.checked_sub(1).unwrap_or(count - 1)
                        }
                        "down" if count > 0 => s.selected = (s.selected + 1) % count,
                        "enter" => {
                            if let Some(target) = s.target(s.selected) {
                                v.search_jump(target, w, cx);
                            }
                        }
                        "up" | "down" | "tab" => {}
                        _ => return,
                    }
                    cx.stop_propagation();
                    w.prevent_default();
                    cx.notify();
                }))
                .child(panel.child(theme::text(status))),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::super::midi_canvas::creation_tests::fixture;
    use super::*;
    #[gpui::test]
    fn search_shortcut_filters_jumps_and_rejects_replaced_document(cx: &mut gpui::TestAppContext) {
        let (mut visual, editor, _env, clip) = fixture(cx);
        let initial = visual.update(|w, cx| w.focused(cx));
        visual.simulate_keystrokes("cmd-shift-f");
        visual.run_until_parked();
        visual.simulate_input("HELD");
        visual.run_until_parked();
        editor.update(&mut visual, |v, _| {
            let s = v.project_search.as_ref().unwrap();
            assert_eq!(s.matches.len(), 2);
            assert!(matches!(s.target(0), Some(Target::Channel(_))));
            assert!(matches!(s.target(1),Some(Target::Clip(_,c)) if c==clip));
        });
        visual.simulate_keystrokes("escape");
        assert_eq!(visual.update(|w, cx| w.focused(cx)), initial);
        visual.simulate_keystrokes("cmd-shift-f");
        visual.run_until_parked();
        visual.simulate_input("held");
        visual.simulate_keystrokes("up enter");
        editor.update(&mut visual, |v, _| {
            assert!(v.project_search.is_none());
            assert_eq!(v.selected_clip, Some(clip));
        });
        visual.simulate_keystrokes("cmd-shift-f");
        visual.run_until_parked();
        editor.update(&mut visual, |v, _| {
            v.project_search.as_mut().unwrap().project = std::sync::Weak::new()
        });
        visual.simulate_keystrokes("enter");
        editor.update(&mut visual, |v, _| assert!(v.project_search.is_some()));
    }

    #[gpui::test]
    fn parameter_result_reveals_its_owner_without_authoring(cx: &mut gpui::TestAppContext) {
        use super::super::device_automation::host_tests::{Slot, window_with_gain};
        let (mut visual, editor, owner, _, device) =
            window_with_gain(cx, "hex.utility", Slot::Track, false, None);
        let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
        visual.simulate_keystrokes("cmd-shift-f");
        visual.run_until_parked();
        visual.simulate_input("gain output parameter");
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            let search = v.project_search.as_ref().unwrap();
            assert_eq!(
                search.target(0),
                Some(Target::Device(
                    owner,
                    device,
                    Some(Parameter::HostOutputGain)
                ))
            );
        });
        visual.simulate_keystrokes("enter");
        editor.read_with(&visual, |v, _| {
            let target = v
                .tracks
                .automation_view
                .devices
                .main_target_for_test()
                .unwrap();
            assert_eq!(
                (target.owner, target.device, target.kind),
                (owner, device, Parameter::HostOutputGain)
            );
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
    }
}
