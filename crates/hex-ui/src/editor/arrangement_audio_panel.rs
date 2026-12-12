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

use commands::{
    clip_window_is_current, command_for, format_frame_time, frame_step, lowercase_path_tail,
};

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
    if view.mode != super::EditorMode::Arrangement {
        return None;
    }
    let state = view.state.as_ref()?.clone();
    let (track, clip_id, position, length, source_start, source_length) =
        view.detail_audio_clip_data()?;
    let clip = state.project.clip(clip_id)?;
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
    let event_ink = theme::clip_waveform_ink(
        active_theme,
        identity,
        theme::ClipWaveformBackground::Events,
        active,
    );
    let retained_source_count = clip
        .audio_edit()
        .and_then(|edit| edit.domain.events.as_ref())
        .map_or(0, |events| events.sources.len());
    let grouped_audio = retained_source_count > 0;
    let asset = state.project.asset(clip.asset())?;
    let source_end = source_start.checked_add(source_length)?;
    let window = ClipWindow {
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
        pitch_cents: clip.audio_edit().map_or(0, |e| e.domain.pitch_cents),
        asset_frames: asset.playback_frames(),
        sample_rate: state.project.sample_rate(),
        revision: state.revision,
        generation: view.project_generation,
    };
    let title = if grouped_audio {
        format!("grouped audio · {retained_source_count} sources")
    } else {
        lowercase_path_tail(asset.path())
    };
    let details = div()
        .h(px(view.audio_detail.detail_body_height))
        .w_full()
        .flex_shrink_0()
        .flex()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .border_t_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
        .debug_selector(|| "arrangement-audio-clip-view".into());

    let mut header = div()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .px(px(6.0))
        .py(px(3.0))
        .border_b_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
        .child(
            div()
                .h(px(15.0))
                .flex_shrink_0()
                .truncate()
                .text_xs()
                .text_color(rgb(theme::color_in(active_theme, theme::PaletteRole::Text)))
                .child(theme::text(title)),
        );
    let mut header_toggles = div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .flex_shrink_0()
        .child(controls::toggle(view, window, true, cx));
    if !grouped_audio {
        header_toggles = header_toggles
            .child(controls::toggle(view, window, false, cx))
            .child(super::musical_audio_controls::anchor_toggle(
                view, clip_id, cx,
            ));
    }
    header = header.child(header_toggles);

    let mut body = div()
        .id("arrangement-audio-controls-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .px(px(6.0))
        .py(px(3.0));

    if !grouped_audio {
        let pitch = controls::number(view, window, Field::Pitch, "pitch", cx);
        let levels = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(super::musical_audio_controls::sample_bpm::field(
                view, clip_id, cx,
            ))
            .child(controls::number(view, window, Field::Gain, "gain", cx));
        body = body
            .children(super::musical_audio_controls::warp_header(
                view, clip_id, cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .child(pitch)
                    .child(levels),
            );
    }

    let section = || {
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .flex_shrink_0()
            .pt(px(4.))
            .border_t_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
    };
    let mut placement = section()
        .child(controls::number(
            view,
            window,
            Field::Position,
            "position",
            cx,
        ))
        .child(controls::number(view, window, Field::Length, "length", cx));
    if grouped_audio {
        placement = placement.child(controls::number(view, window, Field::Gain, "gain", cx));
    }
    body = body.child(placement);
    if !grouped_audio {
        body = body.child(
            section()
                .child(controls::number(
                    view,
                    window,
                    Field::SourceStart,
                    "source in",
                    cx,
                ))
                .child(controls::number(
                    view,
                    window,
                    Field::PlayStart,
                    "play from",
                    cx,
                ))
                .child(controls::number(
                    view,
                    window,
                    Field::SourceEnd,
                    "source out",
                    cx,
                )),
        );
        body = body.child(
            div()
                .pt(px(5.0))
                .border_t_1()
                .border_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Border,
                )))
                .flex_shrink_0()
                .child(super::musical_audio_controls::view(
                    view,
                    clip_id,
                    clip_detail_state,
                    cx,
                )),
        );
    }

    let controls = div()
        .id("arrangement-audio-controls")
        .w(px(218.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .h_full()
        .border_r_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Raised,
        )))
        .debug_selector(|| "arrangement-audio-controls".into())
        .child(header)
        .child(body);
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
            event_ink,
            grouped_audio,
        },
        cx,
    )?;
    Some(details.child(controls).child(panel))
}
