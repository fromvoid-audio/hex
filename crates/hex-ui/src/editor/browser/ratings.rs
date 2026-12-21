//! Browser-only votes. Filter the shared file projection after tree expansion,
//! before row offsets, selection, random picks and activation are calculated.
use super::*;
use hex_preferences::browser_ratings::{Change, Kind, LOVED, Rating, Ratings, TRASHED};
use std::{collections::BTreeMap, path::Path};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn kind(entry: EntryKind) -> Option<Kind> {
    match entry {
        EntryKind::WaveAudio => Some(Kind::Sample),
        EntryKind::DevicePreset => Some(Kind::Preset),
        _ => None,
    }
}

type Entries = Arc<Vec<LibraryEntry>>;

#[derive(Default)]
pub(super) struct State {
    data: Arc<Ratings>,
    ready: bool,
    pending_auditions: BTreeMap<PathBuf, u64>,
    acknowledged: Option<(u64, u64)>,
    writing: bool,
    dirty: bool,
    trash: bool,
    filtered: RefCell<Option<(Entries, Entries)>>,
    source: RefCell<Option<RatedSource>>,
    undo: Option<(Kind, PathBuf, Option<Rating>)>,
}

struct RatedSource {
    score: i8,
    text: String,
    samples: bool,
    presets: bool,
    rows: Entries,
}

impl State {
    fn score(&self, kind: Kind, path: &Path) -> i8 {
        self.data.get(kind, path).map_or(0, |r| r.effective(now()))
    }

    pub(super) fn audition(&self, path: &Path) -> Option<u64> {
        self.pending_auditions
            .get(path)
            .copied()
            .or_else(|| self.data.last_audition(path))
    }

    pub(super) fn acknowledge(&mut self, output: (u64, u64), path: &Path) {
        if self.acknowledged != Some(output) {
            self.acknowledged = Some(output);
            self.pending_auditions.insert(path.to_owned(), now());
        }
    }

    pub(super) fn visible(&self, entries: Entries) -> Entries {
        if !self.trash {
            return entries;
        }
        let mut cache = self.filtered.borrow_mut();
        if let Some((base, rows)) = cache.as_ref()
            && Arc::ptr_eq(base, &entries)
        {
            return rows.clone();
        }
        let rows: Entries = Arc::new(
            entries
                .iter()
                .filter(|e| kind(e.kind).is_none_or(|k| self.score(k, &e.path) != TRASHED))
                .cloned()
                .collect(),
        );
        *cache = Some((entries, rows.clone()));
        rows
    }

    pub(super) fn source(&self, loved: bool, filter: &content::Filter<'_>) -> Entries {
        let query = filter.text.as_ref();
        let samples = filter.groups("sample", None).is_some();
        let presets = filter.groups("preset", None).is_some();
        let target = if loved { LOVED } else { TRASHED };
        let mut cache = self.source.borrow_mut();
        if let Some(previous) = cache.as_ref()
            && previous.score == target
            && previous.text == query
            && previous.samples == samples
            && previous.presets == presets
        {
            return previous.rows.clone();
        }
        let time = now();
        let mut rows = Vec::new();
        for (kind, path, rating) in self.data.entries() {
            if rating.effective(time) != target {
                continue;
            }
            let kind = match kind {
                Kind::Sample if samples => EntryKind::WaveAudio,
                Kind::Preset if presets => EntryKind::DevicePreset,
                _ => continue,
            };
            let Some(name) = path.file_name() else {
                continue;
            };
            let name = name.to_string_lossy().into_owned();
            if !name.to_lowercase().contains(query) {
                continue;
            }
            rows.push(LibraryEntry {
                name,
                path: path.to_owned(),
                kind,
            });
        }
        rows.sort_by_cached_key(|e| e.name.to_lowercase());
        let rows = Arc::new(rows);
        *cache = Some(RatedSource {
            score: target,
            text: query.to_owned(),
            samples,
            presets,
            rows: rows.clone(),
        });
        rows
    }

    pub(super) fn can_undo(&self) -> bool {
        self.undo.is_some()
    }
}

impl EditorView {
    pub(in crate::editor) fn flush_browser_auditions(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.browser.ratings;
        if !state.ready || state.pending_auditions.is_empty() {
            return;
        }
        let mut changed = false;
        for (path, time) in std::mem::take(&mut state.pending_auditions) {
            changed |= Arc::make_mut(&mut state.data).record_audition(path, time);
        }
        if changed {
            self.save_browser_ratings(cx);
        }
    }

    pub(super) fn ratings_loaded(
        &mut self,
        result: Result<Ratings, hex_preferences::PreferencesError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(data) => {
                let selection = self.browser_selected_item(cx);
                let state = &mut self.browser.ratings;
                state.trash = data.entries().any(|(_, _, r)| r.effective(0) == TRASHED);
                state.data = Arc::new(data);
                state.ready = true;
                state.source.take();
                state.filtered.take();
                if state.trash
                    && let Some(key) = selection
                {
                    if let Some(index) = self.browser_history_index(&key, cx) {
                        self.select_browser_row(index, gpui::Modifiers::default());
                    } else {
                        self.rating_select_neighbor(cx);
                    }
                }
                self.flush_browser_auditions(cx);
            }
            Err(error) => {
                self.error = Some(places_error("could not load browser ratings", &error).into())
            }
        }
    }

    pub(in crate::editor) fn browser_rating_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.browser.open
            || self.browser_key_context(window, cx) != "hex_browser"
            || self.browser.random_context_sample.is_some()
        {
            return false;
        }
        let key = &event.keystroke;
        if key.modifiers.platform
            || key.modifiers.control
            || key.modifiers.alt
            || key.modifiers.function
        {
            return false;
        }
        let change = match key.key_char.as_deref().unwrap_or(&key.key) {
            "+" => Change::Up,
            "=" if !key.modifiers.shift || key.key_char.is_none() => Change::Up,
            "-" if !key.modifiers.shift || key.key_char.is_some() => Change::Down,
            _ => return false,
        };
        let Some(BrowserItemKey::Entry(path, entry)) = self.browser_selected_item(cx) else {
            return false;
        };
        if kind(entry).is_none() {
            return false;
        }
        if !event.is_held {
            self.change_browser_rating(path, entry, change, cx);
        }
        true
    }

    pub(super) fn append_rating_menu(&mut self, path: PathBuf, entry: EntryKind) {
        use crate::editor::context_menu::EditorContextAction;
        let Some(k) = kind(entry) else { return };
        let score = self.browser.ratings.score(k, &path);
        let Some(menu) = self.interaction.context_menu.as_mut() else {
            return;
        };
        let mut add = |label, change| {
            menu.items.push(crate::context_menu::MenuItem {
                label,
                swatch: None,
                checked: false,
                action: EditorContextAction::BrowserRating(path.clone(), entry, change),
            })
        };
        match score {
            LOVED => add("unlove", Change::Reset),
            TRASHED => add("restore", Change::Reset),
            _ => {
                add("upvote  +", Change::Up);
                add("downvote  -", Change::Down);
                if score != 0 {
                    add("reset rating", Change::Reset);
                }
            }
        }
    }

    pub(in crate::editor) fn change_browser_rating(
        &mut self,
        path: PathBuf,
        entry: EntryKind,
        change: Change,
        cx: &mut Context<Self>,
    ) {
        let Some(k) = kind(entry) else { return };
        if self.browser_selected_item(cx) != Some(BrowserItemKey::Entry(path.clone(), entry)) {
            return;
        }
        let state = &mut self.browser.ratings;
        if !state.ready {
            self.error = Some("browser ratings unavailable".into());
            cx.notify();
            return;
        }
        let previous = state.data.get(k, &path);
        if !Arc::make_mut(&mut state.data).apply(k, &path, change, now()) {
            return;
        }
        let score = state.score(k, &path);
        if matches!(score, LOVED | TRASHED) || change == Change::Reset {
            state.undo = Some((k, path, previous));
            state.source.take();
            if score == TRASHED || previous.is_some_and(|r| r.effective(0) == TRASHED) {
                state.trash = true;
                state.filtered.take();
            }
            let removed = score == TRASHED
                || matches!(
                    self.browser.section,
                    BrowserSection::Loved | BrowserSection::Trash
                );
            if removed {
                self.rating_select_neighbor(cx);
            }
        } else if state
            .undo
            .as_ref()
            .is_some_and(|(key, p, _)| *key == k && p == &path)
        {
            state.undo = None;
        }
        self.save_browser_ratings(cx);
        cx.notify();
    }

    fn rating_select_neighbor(&mut self, cx: &App) {
        let count = self.browser_result_count(cx);
        let index = self.browser.selected_index.min(count.saturating_sub(1));
        self.select_browser_row(index, gpui::Modifiers::default());
        if count == 0 {
            self.browser.results_focused = false;
            self.browser.selected_indices.clear();
            self.browser.selection_anchor = None;
        }
    }

    pub(super) fn undo_browser_rating(&mut self, cx: &mut Context<Self>) {
        let selection = self.browser_selected_item(cx);
        let state = &mut self.browser.ratings;
        let Some((k, path, previous)) = state.undo.take() else {
            return;
        };
        Arc::make_mut(&mut state.data).restore(k, &path, previous);
        state.source.take();
        state.filtered.take();
        if let Some(key) = selection {
            if let Some(index) = self.browser_history_index(&key, cx) {
                self.select_browser_row(index, gpui::Modifiers::default());
            } else {
                self.rating_select_neighbor(cx);
            }
        }
        self.save_browser_ratings(cx);
        cx.notify();
    }

    // One writer plus one coalesced latest snapshot. Never perform file I/O
    // on the input thread or let an earlier vote publish after a later one.
    fn save_browser_ratings(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .browser
            .preferences_path
            .as_ref()
            .map(|p| p.with_file_name("browser-ratings.json"))
        else {
            return;
        };
        let state = &mut self.browser.ratings;
        if state.writing {
            state.dirty = true;
            return;
        }
        state.writing = true;
        state.dirty = false;
        let data = state.data.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { data.save(&path) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.ratings.writing = false;
                if view.browser.ratings.dirty {
                    view.save_browser_ratings(cx);
                } else if let Err(error) = result {
                    view.error = Some(places_error("browser ratings not saved", &error).into());
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

pub(super) fn recency(last: Option<u64>, time: u64) -> (f32, String) {
    let Some(last) = last else {
        return (0.67, "never auditioned".into());
    };
    let elapsed = time.saturating_sub(last);
    let days = elapsed / 86400;
    let opacity = match days {
        0..=6 => 1.0,
        7..=29 => 0.89,
        30..=89 => 0.78,
        _ => 0.67,
    };
    let age = match elapsed {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", elapsed / 60),
        3600..=86399 => format!("{} h ago", elapsed / 3600),
        _ => format!("{days} d ago"),
    };
    (opacity, format!("last auditioned {age}"))
}

pub(super) struct Presentation {
    pub score: i8,
    pub label: String,
    pub description: String,
    pub opacity: f32,
}

impl State {
    pub(super) fn presentation(&self, entry: &LibraryEntry) -> Option<Presentation> {
        let score = self.score(kind(entry.kind)?, &entry.path);
        let label = match score {
            0 => "neutral".into(),
            LOVED => "loved".into(),
            TRASHED => "trash".into(),
            n => format!("{n:+}"),
        };
        let mut description = format!("rating {label}");
        let mut opacity = 1.0;
        if entry.kind == EntryKind::WaveAudio {
            let (level, age) = recency(self.audition(&entry.path), now());
            description.push_str(" · ");
            description.push_str(&age);
            opacity = level;
        }
        Some(Presentation {
            score,
            label,
            description,
            opacity,
        })
    }
}

/// Keep low-contrast custom themes readable even at the quietest level.
pub(super) fn readable_opacity(text: u32, surface: u32, requested: f32) -> f32 {
    if requested >= 1.0 {
        return 1.0;
    }
    let mut ink = rgb(text);
    ink.a = requested;
    let blended = u32::from(rgb(surface).blend(ink)) >> 8;
    if theme::contrast_ratio(surface, blended) >= 4.5 {
        requested
    } else {
        ink.a = (requested + 1.0) * 0.5;
        let blended = u32::from(rgb(surface).blend(ink)) >> 8;
        if theme::contrast_ratio(surface, blended) >= 4.5 {
            ink.a
        } else {
            1.0
        }
    }
}
