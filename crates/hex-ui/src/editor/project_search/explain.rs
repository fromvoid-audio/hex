//! Inspect an immutable arrangement frame, with the matching session route
//! only when its output, graph and project have all been confirmed.
use super::{EditorView, Index, Owner, Target};
use gpui::{Context, Window};
use hex_audio::prepared::{SessionRouteOwner, SessionRouteSnapshot};
use hex_project::{
    InputMonitoring, Project, SessionCellContent, Track, TrackId, TrackOutputDestination as Output,
};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy)]
pub(super) struct Query {
    track: TrackId,
    frame: u64,
    armed: bool,
    route: Option<SessionRouteOwner>,
    stamp: Option<(u64, u64, u64)>,
}
impl EditorView {
    fn diagnostic_routes(&self) -> Option<(u64, SessionRouteSnapshot)> {
        let output = self.audio.as_ref()?.control.output_identity()?;
        let source = self.audio_pub.audible_playback.as_ref()?;
        let snapshot = self.session_grid.routes.matching_snapshot(
            output,
            Some((
                source.audio_revision,
                source.state.revision,
                source.project_generation,
            )),
            self.state.as_ref()?.revision,
            self.project_generation,
        )?;
        Some((output, snapshot))
    }
    pub(in crate::editor) fn explain_track(
        &mut self,
        track: TrackId,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.diagnostic_routes();
        let route = snapshot.and_then(|(_, s)| {
            let state = self.state.as_ref()?;
            let routes = &mut self.session_grid.routes;
            let ready =
                routes.routes_available(s, &state.project, state.revision, self.project_generation);
            routes
                .entry_for_track(s, ready, track.value())
                .map(|e| e.owner)
        });
        let playing = self
            .audio_status()
            .is_some_and(|s| s.playing.load(Ordering::Acquire));
        let frame = if playing {
            self.audible_cursor_position()
        } else {
            self.playback_start_frame()
        };
        self.open_jumps(
            Some(Query {
                track,
                frame,
                armed: self.is_track_armed(track),
                route,
                stamp: snapshot.map(stamp),
            }),
            w,
            cx,
        );
    }
}
fn stamp((output, s): (u64, SessionRouteSnapshot)) -> (u64, u64, u64) {
    (output, s.audio_revision, s.route_state_generation)
}
impl Query {
    pub(super) fn current(self, v: &EditorView) -> bool {
        self.armed == v.is_track_armed(self.track) && self.stamp == v.diagnostic_routes().map(stamp)
    }
    pub(super) fn title(self, v: &EditorView) -> String {
        let Some(p) = v.state.as_ref().map(|s| &s.project) else {
            return "track check".into();
        };
        format!(
            "track check · {:.3} s · {}",
            self.frame as f64 / f64::from(p.sample_rate()),
            p.track(self.track).map_or("", |t| t.name())
        )
    }

    pub(super) fn build(self, p: &Project) -> Index {
        let mut rows = Index::default();
        let mixer = hex_engine::MixInspection::new(p);
        let mut next = Some(self.track);
        let mut solo_shown = false;
        for _ in 0..p.tracks().len() {
            let Some(t) = next.and_then(|id| p.track(id)) else {
                break;
            };
            let id = t.id();
            let name = t.name();
            let jump = Target::Channel(Owner::Track(id));
            if let Ok(facts) = mixer.at(id, self.frame) {
                if facts.explicit_mute {
                    rows.push(format!("mute is on · {name}"), jump);
                }
                if facts.excluded_by_solo || facts.receiver_content_suppressed {
                    let reason = if facts.key_only {
                        "solo leaves only the sidechain signal"
                    } else if facts.receiver_content_suppressed {
                        "solo excludes local clips on this receiver"
                    } else {
                        "other tracks are soloed"
                    };
                    rows.push(format!("{reason} · {name}"), jump);
                    if !solo_shown {
                        for solo in p.tracks().iter().filter(|s| s.soloed() || s.solo_locked()) {
                            let what = if solo.solo_locked() {
                                "solo lock"
                            } else {
                                "solo"
                            };
                            rows.push(
                                format!("{what} · {}", solo.name()),
                                Target::Channel(Owner::Track(solo.id())),
                            );
                        }
                        solo_shown = true;
                    }
                }
                if facts.automated_mute == Some(true) {
                    rows.push(format!("mute automation is on · {name}"), jump);
                }
                if let Some(gain) = facts.automated_gain {
                    let what = if gain == 0. {
                        "gain automation is at zero"
                    } else {
                        "automation controls gain"
                    };
                    rows.push(format!("{what} · {name}"), Target::Gain(id));
                } else if t.gain() == 0. {
                    rows.push(format!("fader is at zero · {name}"), jump);
                }
                if id == self.track && facts.monitoring_suppresses_clips {
                    rows.push(format!("monitor in suppresses clips · {name}"), jump);
                }
            } else {
                rows.push(format!("cannot evaluate mixer automation · {name}"), jump);
            }
            if t.group_output_mutes()
                .iter()
                .any(|r| r.contains(self.frame))
            {
                rows.push(format!("group output muted here · {name}"), jump);
            }
            if t.is_frozen() {
                rows.push(format!("frozen · unfreeze to edit devices · {name}"), jump);
            }
            if t.processing_bypassed() && t.has_processing_devices() {
                rows.push(format!("processing bypassed · {name}"), jump);
            }
            if id == self.track {
                self.content(p, t, &mut rows);
            }
            next = match t.output_destination() {
                Output::SendsOnly => {
                    rows.push(
                        format!("sends only · no direct output · {name}"),
                        Target::Output(id),
                    );
                    break;
                }
                Output::Track(dest) => {
                    if let Some(bus) = p.track(dest) {
                        rows.push(
                            format!("routed to {} · {name}", bus.name()),
                            Target::Output(id),
                        );
                    }
                    Some(dest)
                }
                Output::Return(bus) => {
                    if let Some(r) = p.return_tracks().iter().find(|r| r.id() == bus) {
                        rows.push(
                            format!("routed to return {} · {name}", r.name()),
                            Target::Output(id),
                        );
                        if r.muted() || r.gain() == 0. {
                            rows.push(
                                format!("return muted or at zero · {}", r.name()),
                                Target::Channel(Owner::Return(bus)),
                            );
                        }
                    }
                    None
                }
                Output::Main => None,
                Output::Default => t.parent_group(),
            };
            if next.is_none() && p.master_gain() == 0. {
                rows.push("main fader is at zero".into(), Target::Channel(Owner::Main));
            }
        }
        if rows.0.is_empty() {
            rows.push(
                "no obvious block found · check devices and output".into(),
                Target::Channel(Owner::Track(self.track)),
            );
        }
        rows
    }

    fn content(self, p: &Project, t: &Track, rows: &mut Index) {
        let id = t.id();
        let jump = Target::Channel(Owner::Track(id));
        if !t.is_group() {
            match t.input_monitoring() {
                InputMonitoring::Off => {
                    rows.push("monitor off · live input is silent".into(), jump)
                }
                InputMonitoring::Auto if !self.armed => {
                    rows.push("monitor auto · arm to hear live input".into(), jump)
                }
                _ => {}
            }
        }
        match self.route {
            Some(SessionRouteOwner::Silence) => {
                rows.push("session stopped clips · return to arrangement".into(), jump);
                return;
            }
            Some(SessionRouteOwner::Session { clip_id }) => {
                let cell = p.session_cells().iter().find(|cell| {
                    cell.track() == id
                        && match cell.content() {
                            SessionCellContent::Audio(c) => c.id().value() == clip_id,
                            SessionCellContent::Midi(c) => c.id().value() == clip_id,
                            SessionCellContent::Stop => false,
                        }
                });
                rows.push(
                    "session clip overrides arrangement".into(),
                    cell.map_or(jump, |c| Target::Cell(id, c.scene())),
                );
                return;
            }
            _ => {}
        }
        let mut found = false;
        for clip in t
            .clips()
            .iter()
            .filter(|c| self.frame >= c.start() && self.frame - c.start() < c.duration())
        {
            found = true;
            let target = Target::Clip(id, clip.id());
            if !clip.active() {
                rows.push("audio clip muted · activate to hear it".into(), target);
            }
            if clip.gain().linear() == 0. {
                rows.push("audio clip gain is at zero".into(), target);
            }
            if p.asset_offline(clip.asset()) {
                let filename = p
                    .asset(clip.asset())
                    .and_then(|a| a.path().file_name())
                    .unwrap_or_default()
                    .to_string_lossy();
                rows.push(format!("media offline · {filename}"), target);
            }
        }
        for c in t.midi_clips() {
            let frame = |raw| {
                p.tempo_map()
                    .beat_to_frame(hex_project::BeatTime::from_raw(raw))
                    .ok()
            };
            let start = c.start().raw();
            if let (Some(a), Some(b)) = (
                frame(start),
                start.checked_add(c.length().raw()).and_then(frame),
            ) && (a..b).contains(&self.frame)
            {
                found = true;
                let target = Target::Clip(id, c.id());
                if !c.active() {
                    rows.push("midi clip muted · activate to hear it".into(), target);
                } else if !c.notes().iter().any(|n| n.active()) {
                    rows.push("midi clip has no active notes".into(), target);
                }
            }
        }
        if !found && !t.is_group() {
            rows.push(
                "no arrangement clip here · check inputs and routing".into(),
                jump,
            );
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::rendered_test_fixture::audio_project;
    use hex_project::{
        AutomationCommand, BeatTime, GainInterpolation, GainPoint, RoutingCommand, TrackCommand,
    };
    #[test]
    fn inspect_reports_independent_causes_and_their_owners() {
        let (p, a, b, clip) = audio_project();
        let asset = p.clip(clip).unwrap().asset();
        let mut editor = hex_project::Editor::new(p, 8).unwrap();
        let q = Query {
            track: a,
            frame: 64,
            armed: true,
            route: None,
            stamp: None,
        };
        let clean = q.build(editor.project());
        assert_eq!(clean.0.len(), 1);
        assert!(clean.0[0].label.contains("no obvious"));
        for command in [
            hex_project::Command::from(TrackCommand::ToggleSolo {
                track: b,
                exclusive: false,
            }),
            RoutingCommand::SetTrackOutput {
                track: a,
                destination: Output::SendsOnly,
            }
            .into(),
            RoutingCommand::SetTrackInputMonitoring {
                track: a,
                mode: InputMonitoring::In,
            }
            .into(),
            AutomationCommand::ReplaceTrackGainEnvelope {
                track: a,
                points: vec![GainPoint {
                    beat: BeatTime::ZERO,
                    gain: 0.,
                    incoming_gain: None,
                    outgoing: GainInterpolation::Step,
                }],
            }
            .into(),
        ] {
            editor.execute(command).unwrap();
        }
        let p = editor
            .project()
            .clone()
            .with_offline_assets([asset])
            .unwrap();
        let rows = q.build(&p);
        for (text, target) in [
            ("solo ·", Target::Channel(Owner::Track(b))),
            ("sends only", Target::Output(a)),
            ("monitor in", Target::Channel(Owner::Track(a))),
            ("gain automation is at zero", Target::Gain(a)),
            ("media offline", Target::Clip(a, clip)),
        ] {
            assert!(
                rows.0
                    .iter()
                    .any(|r| r.target == target && r.label.starts_with(text)),
                "{text}"
            );
        }
        let stopped = Query {
            route: Some(SessionRouteOwner::Silence),
            ..q
        }
        .build(&p);
        assert!(
            stopped
                .0
                .iter()
                .any(|r| r.label.contains("session stopped"))
        );
        assert!(!stopped.0.iter().any(|r| r.label.contains("media offline")));
    }
}
