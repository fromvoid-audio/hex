//! An isolated alternative to the spectrum plot. The player supplies immutable
//! unity-gain PCM. Only a visible, unfrozen live view subscribes to the master.
use super::*;
use hex_audio::spectrum_worker::TerrainTap;
use hex_engine::Audio;
use hex_preferences::TerrainPreferences;
use std::{
    path::PathBuf,
    sync::{Weak, atomic::Ordering::Acquire},
    time::Instant,
};

mod analysis;
mod gain;
mod gain_drag;
mod geometry;
mod highlights;
mod history;
mod panel;
mod raster;
mod window;

use geometry::{Focus, Mapping, Surface};
use history::{Excerpt, Scroll, Stream};
use panel::Pane;
use raster::Camera;

pub(super) struct Terrain {
    editor: WeakEntity<EditorView>,
    prefs: TerrainPreferences,
    path: Option<PathBuf>,
    saving: bool,
    message: Option<String>,
    panes: [Pane; 2],
    reference: Option<Weak<Audio>>,
    playing_reference: bool,
    held: Option<Excerpt>,
    excerpt: Option<Excerpt>,
    follow: bool,
    frozen: bool,
    matched: Option<[f32; 2]>,
    trim: f32,
    identity: Option<(u64, Option<u64>, u32)>,
    transport: Option<(u64, u64)>,
    tap: Option<TerrainTap>,
    stream: Option<Stream>,
    delay_ms: u32,
    epoch: u64,
    busy: bool,
    drawing: bool,
    floating: Option<Floating>,
    focus: Focus,
    pan: [f32; 2],
    pan_mode: bool,
    wheel_save: Option<gpui::Task<()>>,
    drag: Option<Drag>,
    gain_drag: Option<gain::GainDrag>,
    hover: Option<(usize, Point<Pixels>)>,
    legend: Vec<TrackLabel>,
    legend_key: Option<(
        u64,
        crate::editor::selection::TrackSelection,
        hex_preferences::ThemePreferences,
    )>,
}

#[derive(PartialEq)]
struct TrackLabel {
    id: hex_project::TrackId,
    name: SharedString,
    color: u32,
}

#[derive(Clone, Copy)]
struct Floating {
    editor: gpui::AnyWindowHandle,
    window: gpui::AnyWindowHandle,
}

#[derive(Clone, Copy)]
struct Drag {
    origin: Point<Pixels>,
    camera: Camera,
    pan: bool,
}

impl EditorView {
    pub(in crate::editor) fn prepare_terrain(
        &mut self,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let editor = cx.entity().downgrade();
        let entity = cx.new(|cx| Terrain::new(editor, path.clone(), cx));
        self.device_panel.project_spectrum.terrain = Some(entity.clone());
        let Some(path) = path else { return };
        #[cfg(test)]
        let environment = Arc::clone(&self.test_environment);
        cx.spawn(async move |editor, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _environment = environment;
                    TerrainPreferences::load(&path)
                })
                .await;
            let _ = editor.update(cx, |view, cx| {
                let enabled = entity.update(cx, |terrain, cx| {
                    if terrain.prefs != TerrainPreferences::default()
                        || terrain.saving
                        || terrain.floating.is_some()
                    {
                        return false;
                    }
                    match result {
                        Ok(prefs) => {
                            terrain.prefs = prefs;
                            prefs.enabled
                        }
                        Err(error) => {
                            terrain.path = None;
                            terrain.message =
                                Some(format!("cannot load terrain settings · {error}"));
                            cx.notify();
                            false
                        }
                    }
                });
                if enabled {
                    view.device_panel.project_spectrum.set_terrain(true);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn show_terrain(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if enabled && self.activate_terrain_window(cx) {
            return;
        }
        self.cancel_project_spectrum_resize(cx);
        let state = &mut self.device_panel.project_spectrum;
        state.set_terrain(enabled);
        state.expanded |= enabled;
        if let Some(entity) = &state.terrain {
            entity.update(cx, |terrain, cx| {
                terrain.prefs.enabled = enabled;
                terrain.save(cx);
                terrain.drag = None;
                terrain.cancel_gain(cx);
                terrain.hover = None;
                cx.notify();
            });
        }
        // An enabled panel mounts on the next render. Suspending it in
        // between would interrupt the stream when docking a live view.
        if !enabled {
            self.tick_project_spectrum(cx);
        }
        cx.notify();
    }

    fn select_terrain_excerpt(&mut self, cx: &mut Context<Self>) {
        if let Some(place) = self
            .device_panel
            .project_spectrum
            .terrain
            .as_ref()
            .and_then(|v| v.read(cx).floating)
        {
            self.open_reference_player(cx);
            let _ = place
                .editor
                .update(cx, |_, window, _| window.activate_window());
            return;
        }
        self.show_terrain(false, cx);
        if let Some(view) = &self.device_panel.project_spectrum.terrain {
            view.update(cx, |terrain, _| {
                terrain.held = None;
                terrain.frozen = false;
                terrain.follow = false;
            });
        }
        self.open_reference_player(cx);
    }

    /// A detached view still needs the master stream when the main plot
    /// is hidden. Report demand to the existing capture owner.
    pub(super) fn tick_terrain(&self, visible: bool, cx: &mut Context<Self>) -> bool {
        let spectrum = &self.device_panel.project_spectrum;
        if let Some(view) = &spectrum.terrain {
            let detached = view.read(cx).floating.is_some() && !self.persistence.opening_project;
            if detached || (visible && spectrum.terrain_shown && spectrum.terrain_mounted) {
                return view.update(cx, |terrain, cx| {
                    terrain.tick(self, cx);
                    detached && !terrain.frozen && terrain.transport.is_some()
                });
            } else if view.read(cx).transport.is_some()
                || view.read(cx).busy
                || view.read(cx).gain_drag.is_some()
            {
                view.update(cx, |terrain, cx| {
                    terrain.cancel_gain(cx);
                    terrain.suspend();
                });
            }
        }
        false
    }
}

impl ProjectSpectrumState {
    fn set_terrain(&mut self, enabled: bool) {
        if enabled != self.terrain_shown {
            std::mem::swap(&mut self.height, &mut self.other_height);
            self.terrain_shown = enabled;
            self.terrain_mounted = false;
        }
    }
}

impl Terrain {
    fn new(editor: WeakEntity<EditorView>, path: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| {
            for pane in &mut this.panes {
                pane.discard(cx);
            }
        })
        .detach();
        Self {
            editor,
            path,
            prefs: Default::default(),
            saving: false,
            message: None,
            panes: std::array::from_fn(|_| Pane::new()),
            reference: None,
            playing_reference: false,
            held: None,
            excerpt: None,
            follow: false,
            frozen: false,
            matched: None,
            trim: 0.,
            identity: None,
            transport: None,
            tap: None,
            stream: None,
            delay_ms: 0,
            epoch: 0,
            busy: false,
            drawing: false,
            floating: None,
            focus: Focus::All,
            pan: [0.; 2],
            pan_mode: false,
            wheel_save: None,
            drag: None,
            gain_drag: None,
            hover: None,
            legend: Vec::new(),
            legend_key: None,
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone().filter(|_| !self.saving) else {
            return;
        };
        self.saving = true;
        let prefs = self.prefs;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { prefs.save(&path) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.saving = false;
                if let Err(error) = result {
                    view.message = Some(format!("cannot save terrain settings · {error}"));
                    cx.notify();
                } else if view.prefs != prefs {
                    view.save(cx);
                }
            });
        })
        .detach();
    }

    fn suspend(&mut self) {
        self.tap = None;
        self.transport = None;
        self.epoch = self.epoch.wrapping_add(1);
    }

    fn camera(&self) -> Camera {
        Camera {
            yaw: self.prefs.yaw,
            pitch: self.prefs.pitch,
            zoom: self.prefs.zoom,
            pan: self.pan,
        }
    }

    fn zoom_at(&mut self, anchor: [f32; 2], target: f32) {
        let camera = self.camera().zoom_at(
            anchor,
            target.clamp(TerrainPreferences::MIN_ZOOM, TerrainPreferences::MAX_ZOOM),
        );
        self.prefs.zoom = camera.zoom;
        self.pan = camera.pan;
    }

    fn map(&mut self) {
        let gain = self.matched.unwrap_or_default();
        for (i, pane) in self.panes.iter_mut().enumerate() {
            let mapping = Mapping {
                upper: pane.surface.mapping.upper,
                focus: self.focus,
                mono: self.prefs.mono,
                detail: self.prefs.detail,
                gain: gain[i] + if i == 0 { self.trim } else { 0. },
            };
            if pane.surface.mapping != mapping {
                pane.surface.remap(mapping);
                pane.changed();
            }
        }
    }

    fn sync_selection(&mut self, editor: &EditorView, cx: &mut Context<Self>) {
        let theme = theme::ActiveTheme::get(cx);
        let selection = &editor.tracks.selection;
        let revision = editor.state.as_ref().map_or(0, |s| s.revision);
        if self
            .legend_key
            .as_ref()
            .is_some_and(|(rev, tracks, palette)| {
                *rev == revision && tracks == selection && *palette == theme.preferences()
            })
        {
            return;
        }
        self.legend_key = Some((revision, selection.clone(), theme.preferences()));
        let mut legend: Vec<_> = editor
            .state
            .iter()
            .flat_map(|state| state.project.tracks())
            .filter(|t| selection.contains(t.id()))
            .map(|t| TrackLabel {
                id: t.id(),
                name: theme::text(hex_session::service::text::verbatim(t.name())),
                color: theme::element_colors(theme, t.color()).accent,
            })
            .collect();
        legend.sort_unstable_by_key(|t| t.id.value());
        if legend == self.legend {
            return;
        }
        let pane = &mut self.panes[1];
        if !legend
            .iter()
            .map(|t| t.id)
            .eq(self.legend.iter().map(|t| t.id))
        {
            for slice in &mut pane.surface.columns {
                slice.activity = Default::default();
            }
            pane.surface.spotlight = None;
        }
        self.legend = legend;
        self.update_highlights(cx);
        cx.notify();
    }

    fn update_highlights(&mut self, cx: &mut Context<Self>) {
        let pane = &mut self.panes[1];
        // Keep measured activity so even a frozen mix can be shown either way.
        if self.prefs.highlights && !self.legend.is_empty() {
            pane.surface.colors = self
                .legend
                .iter()
                .map(|t| (t.id.value(), t.color))
                .collect();
        } else if pane.surface.colors.is_empty() {
            return;
        } else {
            pane.surface.colors.clear();
            pane.surface.spotlight = None;
        }
        pane.invalidate_picture(cx);
    }

    fn tick(&mut self, editor: &EditorView, cx: &mut Context<Self>) {
        if self
            .gain_drag
            .as_ref()
            .is_some_and(|drag| !drag.current(editor))
        {
            self.cancel_gain(cx);
        }
        let source = &editor.device_panel.reference_player;
        let audio = editor.audio.as_ref();
        let rate = audio.map_or_else(
            || {
                editor
                    .state
                    .as_ref()
                    .map_or(48_000, |s| s.project.sample_rate())
            },
            |output| output.sample_rate,
        );
        let identity = (
            editor.project_generation,
            audio.and_then(|a| a.control.output_identity()),
            rate,
        );
        let changed = self.identity.replace(identity) != Some(identity);
        let reference = source
            .terrain_audio()
            .filter(|pcm| pcm.sample_rate() == rate);
        let replaced = match (&self.reference, reference) {
            (Some(old), Some(new)) => !std::ptr::eq(old.as_ptr(), Arc::as_ptr(new)),
            (None, None) => false,
            _ => true,
        };
        if changed || replaced {
            self.reference = reference.map(Arc::downgrade);
            self.held = None;
            self.excerpt = None;
            self.trim = 0.;
            self.matched = None;
            self.frozen = false;
            if changed {
                self.suspend();
                self.legend_key = None;
                let stream = Stream::new(rate);
                self.delay_ms =
                    (stream.analyzer.margin as f64 * 1_000. / f64::from(rate)).round() as u32;
                for pane in &mut self.panes {
                    pane.surface.mapping.upper = stream.analyzer.upper;
                }
                self.stream = Some(stream);
                self.panes[1].clear(cx);
            }
            self.panes[0].clear(cx);
            self.map();
            cx.notify();
        }
        if self.playing_reference != source.is_playing() {
            self.playing_reference = source.is_playing();
            cx.notify();
        }
        if self.frozen {
            return;
        }
        self.sync_selection(editor, cx);
        let status = editor.audio_status();
        let transport = status
            .filter(|s| s.playing.load(Acquire) && !s.stream_buffering.load(Acquire))
            .map(|s| {
                (
                    s.transport_epoch.load(Acquire),
                    s.stream_starved_callbacks.load(Acquire),
                )
            });
        if transport != self.transport {
            self.suspend();
            self.transport = transport;
            cx.notify();
        }
        if transport.is_some() && self.tap.is_none() {
            self.tap = audio.and_then(|a| a.control.project_terrain_tap(editor.project_generation));
        }
        if self.busy {
            return;
        }
        let Some(stream) = self.stream.as_mut() else {
            return;
        };
        let (reset, layers) = self
            .tap
            .as_ref()
            .map(|tap| tap.drain_layers(&mut stream.incoming))
            .unwrap_or_default();
        let received_mix = !stream.incoming.is_empty();
        let observed_at = Instant::now();
        let hop = stream.analyzer.hop;
        let position = source.current_position() as usize;
        let requested = reference.map(|pcm| {
            let total = pcm.frames().len();
            if self.follow {
                Excerpt::new(position, total, self.prefs.history, hop, true)
            } else {
                *self.held.get_or_insert_with(|| {
                    Excerpt::new(
                        source.terrain_anchor() as usize,
                        total,
                        self.prefs.history,
                        hop,
                        false,
                    )
                })
            }
        });
        let ref_job = requested
            .filter(|new| Some(*new) != self.excerpt)
            .zip(reference)
            .map(|(range, pcm)| (range, Arc::clone(pcm), range.overlap(self.excerpt, hop)));
        if ref_job.is_none() && !received_mix && layers.is_none() {
            return;
        }
        let Some(mut stream) = self.stream.take() else {
            return;
        };
        self.busy = true;
        let epoch = self.epoch;
        let ids: Vec<_> = self.legend.iter().map(|t| t.id.value()).collect();
        let media = self.reference.clone();
        // One in-flight batch. The output subscription absorbs short stalls
        // and reports discontinuities if this work ever falls behind.
        cx.spawn(async move |this, cx| {
            let (stream, mix, reference, ids) = cx
                .background_executor()
                .spawn(async move {
                    stream.highlights.prepare(&ids, reset);
                    if let Some(layers) = layers {
                        for (id, center, frame) in layers.tracks() {
                            stream.highlights.measure(
                                id,
                                center,
                                frame,
                                stream.analyzer.upper,
                                hop,
                            );
                        }
                    }
                    let mix = stream
                        .advance(reset)
                        .into_iter()
                        .map(|column| (column, stream.highlights.advance()))
                        .collect::<Vec<_>>();
                    let reference = ref_job.map(|(range, pcm, skip)| {
                        let columns = (skip..range.count)
                            .map(|i| stream.analyzer.measure(pcm.frames(), range.start + i * hop))
                            .collect::<Vec<_>>();
                        (range, skip, columns)
                    });
                    (stream, mix, reference, ids)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                let phase = stream.phase();
                if view.stream.is_none() {
                    view.stream = Some(stream);
                }
                if view.epoch != epoch || view.frozen {
                    return;
                }
                if reset {
                    view.panes[1].clear(cx);
                    cx.notify();
                }
                if let Some((range, keep, columns)) = reference
                    && let (Some(old), Some(current)) = (media, &view.reference)
                    && old.ptr_eq(current)
                    && (view.follow || view.held == Some(range))
                {
                    let pane = &mut view.panes[0];
                    if range.count < 2 {
                        pane.discard(cx);
                    }
                    if keep == 0 {
                        pane.scroll = Scroll::default();
                    }
                    if view.follow && view.playing_reference {
                        let added = if keep == 0 { 0 } else { columns.len() };
                        let fraction = (position % hop) as f32 / hop as f32;
                        pane.scroll.advance(added, fraction, observed_at);
                    }
                    let remove = pane.surface.columns.len().saturating_sub(keep);
                    pane.surface.columns.drain(..remove);
                    for column in columns {
                        pane.surface.push(column);
                    }
                    pane.changed();
                    view.excerpt = Some(range);
                    cx.notify();
                }
                if received_mix {
                    let pane = &mut view.panes[1];
                    // The initial lookahead has no measured time origin yet.
                    if mix.is_empty() && pane.surface.columns.is_empty() {
                        return;
                    }
                    pane.scroll.advance(mix.len(), phase, observed_at);
                    if !mix.is_empty() {
                        let current = view.legend.iter().map(|t| t.id.value()).eq(ids);
                        for (column, activity) in mix {
                            if current {
                                pane.surface.push_mix(column, activity);
                            } else {
                                pane.surface.push(column);
                            }
                        }
                        pane.changed();
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod interaction_tests;
