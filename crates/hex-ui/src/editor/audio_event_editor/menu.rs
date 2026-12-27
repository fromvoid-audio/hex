//! Right-click edits share the keyboard handlers and their selection rules.
use super::*;

#[derive(Clone, Copy)]
pub(in crate::editor) struct EventAction {
    owner: (ClipId, u64),
    revision: u64,
    intent: (u64, u64),
    command: Edit,
}

#[derive(Clone, Copy)]
enum Edit {
    Cut,
    Copy,
    Paste,
    Insert,
    Fill,
    Duplicate,
    Loop,
    Split,
    Toggle,
    Reverse,
    Fades,
    Group,
    Delete,
}

impl EventAction {
    pub(in crate::editor) fn current(self, view: &EditorView) -> bool {
        let selection = &view.audio_detail.event;
        selection.owner == Some(self.owner)
            && selection.revision == self.revision
            && view.audio_event_selection_intent() == Some(self.intent)
            && view.event_context_current()
            && !selection.source_view
            && selection.gesture.is_none()
            && selection.pending.is_none()
            && !view.edit_pending()
    }

    pub(in crate::editor) fn run(
        self,
        view: &mut EditorView,
        window: &gpui::Window,
        cx: &gpui::Context<EditorView>,
    ) {
        if !self.current(view) {
            return;
        }
        match self.command {
            Edit::Cut => view.event_copy(true),
            Edit::Copy => view.event_copy(false),
            Edit::Paste => view.event_paste(false),
            Edit::Insert => view.event_paste(true),
            Edit::Fill => view.event_fill(),
            Edit::Duplicate => view.event_duplicate(),
            Edit::Loop => view.loop_selected_events(),
            Edit::Split => view.event_split(),
            Edit::Toggle => {
                view.event_toggle_active();
            }
            Edit::Reverse => {
                view.reverse_selected_events();
            }
            Edit::Fades => {
                if view.audio_loop_time_selection().is_some() {
                    view.create_selection_fades(window, cx);
                } else {
                    view.fade_selected_event();
                }
            }
            Edit::Group => view.event_group_selected(),
            Edit::Delete => view.event_delete(),
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn event_menu_actions(&self) -> Vec<(&'static str, EventAction)> {
        let selection = &self.audio_detail.event;
        let (Some(owner), Some(intent)) = (selection.owner, self.audio_event_selection_intent())
        else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        let mut add = |label, command| {
            actions.push((
                label,
                EventAction {
                    owner,
                    revision: selection.revision,
                    intent,
                    command,
                },
            ))
        };
        add("cut", Edit::Cut);
        add("copy", Edit::Copy);
        if selection
            .clipboard
            .as_ref()
            .is_some_and(|clip| clip.owner == owner)
        {
            add("paste", Edit::Paste);
            add("insert", Edit::Insert);
            add("paste over selection", Edit::Fill);
        }
        add("duplicate", Edit::Duplicate);
        add("duplicate as loop", Edit::Loop);
        add("split", Edit::Split);
        add("toggle active", Edit::Toggle);
        add("reverse", Edit::Reverse);
        add(
            if selection.range.is_some() {
                "fit fades to time"
            } else {
                "add fades"
            },
            Edit::Fades,
        );
        add("group", Edit::Group);
        add("delete", Edit::Delete);
        actions
    }
}
