//! Arrangement audio Clip View with canonical source and timeline controls.

use super::EditorView;
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, rgb};
use hex_project::{AssetId, AudioViewMode, ClipId, Command, TrackId};

mod commands;
pub(crate) mod controls;
mod source_view;

#[cfg(test)]
mod tests;

use commands::{clip_window_is_current, command_for, format_frame_time, frame_step};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    Position,
    Length,
    SourceStart,
    SourceEnd,
    PlayStart,
    Looping,
    Gain,
    Pitch,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ClipWindow {
    event: Option<super::musical_audio_controls::EventTarget>,
    track: TrackId,
    clip: ClipId,
    asset: AssetId,
    position: u64,
    length: u64,
    source_start: u64,
    source_length: u64,
    source_end: u64,
    source_phase: u64,
    source_looping: bool,
    placement_mode: Option<AudioViewMode>,
    gain: hex_project::ClipGain,
    pitch_cents: i16,
    asset_frames: u64,
    sample_rate: u32,
    revision: u64,
    generation: u64,
}

impl ClipWindow {
    fn looping(self) -> bool {
        self.placement_mode
            .map_or(self.source_looping, |mode| mode == AudioViewMode::Repeat)
    }
    fn loop_tooltip(self) -> &'static str {
        match (self.placement_mode, self.looping()) {
            (Some(_), true) => "disable clip repetition · retain source cycle and play start",
            (Some(_), false) => "enable clip repetition",
            (None, true) => "disable source looping · reset play start to source start",
            (None, false) => "enable source looping",
        }
    }
}

pub(super) fn view(
    view: &mut EditorView,
    clip_detail_state: super::surface_views::ClipDetailSurfaceState,
    render_window: &gpui::Window,
    cx: &mut Context<EditorView>,
) -> Option<Div> {
    let console = view.mode == super::EditorMode::Session;
    let raw = view
        .detail_session_audio()
        .is_some_and(|cell| cell.placement().is_none());
    let state = view.state.as_ref()?.clone();
    let (track, clip_id, position, length, source_start, source_length) =
        view.detail_audio_clip_data()?;
    let clip = state.project.editable_audio_clip(clip_id)?;
    let display_gain = view.waveform_clip_gain(clip).unwrap_or(clip.gain());
    let identity = state.project.track(track)?.color();
    let active = view.displayed_clip_active(clip_id, clip.active());
    let active_theme = theme::ActiveTheme::get(cx);
    let waveform_ink = theme::clip_waveform_ink(
        active_theme,
        identity,
        theme::ClipWaveformBackground::Source,
        active,
    );
    let retained_source_count = clip
        .audio_edit()
        .and_then(|edit| edit.domain.events.as_ref())
        .map_or(0, |events| events.sources.len());
    let grouped_audio = retained_source_count > 0;
    let asset = state.project.asset(clip.asset())?;
    let source_end = source_start.checked_add(source_length)?;
    use super::audio_event_editor::InspectorScope;
    let scope = view.audio_inspector_scope(clip_id);
    let aggregate = matches!(
        scope,
        InspectorScope::Time { .. } | InspectorScope::Events(_)
    );
    let event = view.processing_event(clip_id);
    let window = ClipWindow {
        event,
        track,
        clip: clip_id,
        asset: clip.asset(),
        position,
        length,
        source_start,
        source_length,
        source_end,
        source_phase: clip.source_phase(),
        source_looping: clip.looping(),
        placement_mode: clip
            .audio_edit()
            .and_then(|edit| edit.placement)
            .map(|p| p.mode),
        gain: clip.gain(),
        pitch_cents: event.map_or_else(
            || clip.audio_edit().map_or(0, |e| e.domain.pitch_cents),
            |target| target.cents,
        ),
        asset_frames: asset.playback_frames(),
        sample_rate: state.project.sample_rate(),
        revision: state.revision,
        generation: view.project_generation,
    };
    let title = theme::text(clip.name());
    let source = if grouped_audio {
        format!("grouped audio · {retained_source_count} sources")
    } else {
        asset
            .path()
            .file_name()
            .unwrap_or(asset.path().as_os_str())
            .to_string_lossy()
            .into_owned()
    };
    let width = view
        .audio_detail
        .detail_resize
        .inspector_width(view.workspace_body_width(render_window));
    let wide = width >= super::clip_detail_resize::TWO_COLUMNS;
    let timing_width = if wide {
        172. + ((width - super::clip_detail_resize::TWO_COLUMNS) / 2.).round()
    } else {
        width
    };
    let border = rgb(active_theme.color(theme::PaletteRole::Border));
    let fill = theme::clip_activity_fill(
        active_theme,
        identity,
        view.displayed_clip_flavor(clip_id, clip.flavor()),
        false,
        active,
    );
    let kind = if console {
        super::clip_chrome::Content::ConsoleAudio
    } else {
        super::clip_chrome::Content::Audio
    };
    let title_bar = view
        .clip_editor_title(kind, fill, active, cx)
        .child(
            div()
                .id("audio-clip-name")
                .debug_selector(|| "audio-clip-name".into())
                .min_w_0()
                .flex_1()
                .truncate()
                .child(title.clone())
                .tooltip(move |_, cx| {
                    cx.new(|_| super::waveform::ClipTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        name: format!("{title} · {source}"),
                    })
                    .into()
                }),
        )
        .children(view.clip_groove_button(clip_id, cx))
        .when(wide && !grouped_audio, |bar| {
            bar.child(div().flex_shrink_0().child(theme::text(format!(
                "{} khz",
                f64::from(asset.source_sample_rate()) / 1000.
            ))))
        });

    let heading = |label, toggle: Div| {
        div()
            .flex()
            .items_center()
            .h_full()
            .px(px(6.))
            .gap(px(10.))
            .child(super::clip_chrome::label(active_theme, label))
            .child(toggle)
    };
    let (label, selector) = match scope {
        InspectorScope::Clip => ("sample", "audio-inspector-clip"),
        InspectorScope::Event => ("event", "audio-inspector-event"),
        InspectorScope::Time { .. } => ("time selection", "audio-inspector-time"),
        InspectorScope::Events(_) => ("events", "audio-inspector-events"),
    };
    let warp = if aggregate {
        div()
    } else if grouped_audio && event.is_none() {
        super::clip_chrome::label(active_theme, "select an event")
    } else {
        controls::toggle(view, window, true, cx)
    };
    let (source_controls, loop_toggle) = if raw {
        let (fields, toggle) = super::session_audio_panel::source_controls(view, cx)?;
        (Some(fields), toggle)
    } else {
        (None, controls::toggle(view, window, false, cx))
    };
    let switches = div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .h(px(26.))
        .border_b_1()
        .border_color(border);
    let switches = if wide {
        switches
            .child(
                heading(label, warp)
                    .debug_selector(move || selector.into())
                    .flex_1()
                    .border_r_1()
                    .border_color(border),
            )
            .child(heading("clip", loop_toggle).w(px(timing_width)))
    } else {
        switches
            .px(px(6.))
            .gap(px(4.))
            .debug_selector(move || selector.into())
            .when(!grouped_audio || event.is_some() || aggregate, |row| {
                row.child(super::clip_chrome::label(active_theme, label))
            })
            .child(warp)
            .child(div().flex_1())
            .child(loop_toggle)
    };

    let column = || div().flex().flex_col().flex_shrink_0().gap(px(4.));
    let scroll = |id: &'static str| {
        div()
            .id(id)
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(3.))
            .px(px(6.))
            .py(px(3.))
    };
    let rule = || div().h(px(1.)).flex_shrink_0().bg(border);
    let mut sample = column();
    if let InspectorScope::Time { start, end } = scope {
        let beats = clip.audio_edit().is_some_and(|edit| {
            matches!(edit.domain.clock, hex_project::AudioDomainClock::Beats(_))
        });
        let position = |value: u64| {
            if beats {
                format!(
                    "{:.3}b",
                    value as f64 / hex_project::BeatTime::ONE.raw() as f64
                )
            } else {
                format!("{:.3}s", value as f64 / f64::from(window.sample_rate))
            }
        };
        for (name, value) in [("start", start), ("end", end), ("length", end - start)] {
            sample = sample.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .h(px(18.))
                    .text_xs()
                    .child(super::clip_chrome::label(active_theme, name))
                    .child(theme::text(position(value))),
            );
        }
    } else if let InspectorScope::Events(count) = scope {
        sample = sample.child(
            div()
                .text_xs()
                .child(theme::text(format!("{count} selected"))),
        );
    } else if let Some(target) = event {
        let pitch = controls::number(view, window, Field::Pitch, "pitch", None, cx);
        sample = sample.child(
            div().flex().items_center().gap(px(8.)).child(pitch).child(
                div()
                    .text_xs()
                    .child(theme::text(format!("event {}", target.id))),
            ),
        );
        if !grouped_audio
            && clip.audio_edit().is_some_and(|edit| {
                matches!(edit.domain.clock, hex_project::AudioDomainClock::Beats(_))
            })
        {
            sample = sample.child(div().text_xs().child(theme::text(
                "editing fixes event timing at the current tempo",
            )));
        }
        if let Some(warp) = super::musical_audio_controls::warp_header(view, clip_id, cx) {
            sample = sample.child(warp);
        }
    } else if !grouped_audio {
        sample = sample.children(super::musical_audio_controls::detection::panel(
            view, clip_id, cx,
        ));
        let pitch = controls::number(view, window, Field::Pitch, "pitch", None, cx);
        let gain = controls::number(view, window, Field::Gain, "gain", None, cx);
        let levels = column()
            .flex_1()
            .min_w_0()
            .child(super::musical_audio_controls::sample_bpm::field(
                view, clip_id, cx,
            ))
            .child(gain);
        if let Some(warp) = super::musical_audio_controls::warp_header(view, clip_id, cx) {
            sample = sample.child(warp).child(rule());
        }
        sample = sample.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .flex_shrink_0()
                .child(pitch)
                .child(levels),
        );
    }
    if scope != InspectorScope::Clip {
        sample = sample.child(view.event_gain_controls(cx));
    }
    // Leave room for the longest caption, padding and the label gap.
    let value_width = (timing_width - if wide { 84. } else { 92. }).min(256.);
    let mut timing_field = |field, label| {
        controls::number(
            view,
            window,
            field,
            label,
            (field != Field::Gain).then_some(value_width),
            cx,
        )
    };
    let mut timing = column().gap(px(if wide { 4. } else { 0. }));
    if !console {
        timing = timing
            .child(timing_field(
                Field::Position,
                if wide { "start" } else { "position" },
            ))
            .child(timing_field(Field::Length, "length"));
    }
    if grouped_audio || event.is_some() || aggregate {
        timing = timing.child(timing_field(Field::Gain, "clip gain"));
    }
    if let Some(fields) = source_controls {
        timing = timing.child(fields);
    } else if !grouped_audio && !console {
        timing = timing
            .child(rule().my(px(1.)))
            .when(wide, |column| {
                column.child(super::clip_chrome::label(active_theme, "source"))
            })
            .child(timing_field(
                Field::SourceStart,
                if wide { "in" } else { "source in" },
            ))
            .child(timing_field(Field::PlayStart, "play from"))
            .child(timing_field(
                Field::SourceEnd,
                if wide { "out" } else { "source out" },
            ));
    }

    let mut body = scroll("arrangement-audio-controls-scroll").flex_1();
    if !grouped_audio || scope != InspectorScope::Clip {
        body = body.child(sample).child(rule());
    }
    let timing_column = if wide {
        body = body.border_r_1().border_color(border);
        Some(
            scroll("audio-timing-scroll")
                .flex_none()
                .w(px(timing_width))
                .child(timing),
        )
    } else {
        body = body.child(timing);
        None
    };
    if !aggregate && (event.is_none() || grouped_audio) {
        body =
            body.when(!wide, |body| body.child(rule()))
                .child(super::musical_audio_controls::view(
                    view,
                    clip_id,
                    clip_detail_state,
                    cx,
                ));
    }
    let controls = view
        .clip_editor_inspector(kind, width, cx)
        .child(title_bar)
        .child(switches)
        .child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(body)
                .children(timing_column),
        );
    let panel = source_view::waveform_panel(
        view,
        render_window,
        source_view::WaveformPanelSpec {
            state: &state,
            clip_id,
            clip,
            window,
            display_gain,
            waveform_ink,
            track,
            grouped_audio,
        },
        cx,
    )?;
    Some(view.clip_editor_frame(
        kind,
        view.audio_detail.detail_body_height,
        controls,
        panel,
        cx,
    ))
}
