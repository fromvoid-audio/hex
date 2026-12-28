//! A movable, display-only history of the published master spectrum.
use super::*;
use gpui::RenderImage;
use history::History;

mod history;
mod panel;

pub(super) struct Spectrogram {
    editor: WeakEntity<EditorView>,
    pub(super) floating: Option<Floating>,
    source: Option<(u64, Option<u64>, u32)>,
    history: History,
    image: Option<Arc<RenderImage>>,
    message: Option<String>,
}

impl Spectrogram {
    fn new(editor: WeakEntity<EditorView>, cx: &mut Context<Self>) -> Self {
        cx.on_release(|view, cx| view.discard_image(cx)).detach();
        Self {
            editor,
            floating: None,
            source: None,
            history: History::new(),
            image: None,
            message: None,
        }
    }

    fn discard_image(&mut self, cx: &mut gpui::App) {
        if let Some(old) = self.image.take() {
            cx.defer(move |cx| cx.drop_image(old, None));
        }
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.source = None;
        self.history = History::new();
        self.discard_image(cx);
        cx.notify();
    }

    pub(super) fn observe(
        &mut self,
        generation: u64,
        output: Option<u64>,
        result: Option<&PublishedProjectSpectrum>,
        cx: &mut Context<Self>,
    ) {
        let frame = result.and_then(|r| r.frames().first());
        if self.source.is_some_and(|(project, device, rate)| {
            project != generation
                || device != output
                || frame.is_some_and(|f| f.sample_rate_hz != rate)
        }) {
            self.clear(cx);
        }
        let (Some(result), Some(frame)) = (result, frame) else {
            return;
        };
        if !self.history.push(result.main_insight.column_cursor, frame) {
            return;
        }
        self.source = Some((generation, output, frame.sample_rate_hz));
        self.discard_image(cx);
        self.image = Some(Arc::new(RenderImage::new([image::Frame::new(
            self.history.pixels.clone(),
        )])));
        cx.notify();
    }
}

impl EditorView {
    pub(super) fn active_spectrogram(
        &self,
        visible: bool,
        cx: &gpui::App,
    ) -> Option<Entity<Spectrogram>> {
        let state = &self.device_panel.project_spectrum;
        let view = state.spectrogram.as_ref()?;
        (!self.persistence.opening_project
            && (view.read(cx).floating.is_some()
                || (visible && state.mounted == Panel::Spectrogram)))
            .then(|| view.clone())
    }

    pub(super) fn show_spectrogram(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = &self.device_panel.project_spectrum.spectrogram
            && view
                .read(cx)
                .floating
                .is_some_and(|place| place.activate(cx))
        {
            return;
        }
        if self.device_panel.project_spectrum.panel == Panel::Terrain {
            self.show_terrain(false, cx);
        }
        self.cancel_project_spectrum_resize(cx);
        let state = &mut self.device_panel.project_spectrum;
        if state.spectrogram.is_none() {
            let editor = cx.weak_entity();
            state.spectrogram = Some(cx.new(|cx| Spectrogram::new(editor, cx)));
        }
        state.expanded = true;
        state.set_panel(Panel::Spectrogram);
        cx.notify();
    }

    pub(super) fn leave_spectrogram(&mut self, cx: &mut Context<Self>) {
        self.cancel_project_spectrum_resize(cx);
        let state = &mut self.device_panel.project_spectrum;
        state.set_panel(Panel::Spectrum);
        if state
            .spectrogram
            .as_ref()
            .is_some_and(|v| v.read(cx).floating.is_none())
        {
            state.spectrogram = None;
        }
        cx.notify();
    }

    fn pop_out_spectrogram(&mut self, owner: &Window, cx: &mut Context<Self>) {
        let Some(view) = self.device_panel.project_spectrum.spectrogram.clone() else {
            return;
        };
        if view
            .read(cx)
            .floating
            .is_some_and(|place| place.activate(cx))
        {
            return;
        }
        let opened = window::open(
            owner,
            "hex · spectrogram",
            view.clone(),
            |v, place| {
                v.floating = Some(place);
                v.message = None;
            },
            |v, handle, cx| {
                if v.floating.is_some_and(|place| place.window == handle) {
                    v.floating = None;
                    v.clear(cx);
                }
            },
            cx,
        );
        match opened {
            Ok(()) => self.leave_spectrogram(cx),
            Err(error) => view.update(cx, |v, cx| {
                v.message = Some(format!("cannot open spectrogram window · {error}"));
                cx.notify();
            }),
        }
    }

    fn dock_spectrogram(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &self.device_panel.project_spectrum.spectrogram else {
            return;
        };
        if view
            .read(cx)
            .floating
            .is_none_or(|place| place.window != window.window_handle())
        {
            return;
        }
        view.update(cx, |v, cx| {
            v.floating = None;
            cx.notify();
        });
        self.device_panel.project_spectrum.visible = true;
        self.device_panel.sample_recorder.visible = false;
        self.show_spectrogram(cx);
        window.remove_window();
    }
}
