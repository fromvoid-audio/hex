//! Captures are independent from the clip and from the quick groove clipboard.
use super::*;
use hex_project::{Clip, Groove, GrooveEdit, MAX_GROOVE_HITS, Project, TrackCommand};

impl Template {
    pub(super) fn from_events(source: &Clip, tempo: &TempoMap) -> Result<Self, Invalid> {
        let root = source.audio_event_root();
        let start = source.start();
        let origin = tempo.frame_to_beat(start)?.raw();
        let end = start
            .checked_add(source.duration())
            .ok_or(Invalid("groove exceeds the timeline"))?;
        let mut template = Template::new(tempo.frame_to_beat(end)?.raw().saturating_sub(origin));
        let offset = root.root_frame_at(root.view_start, tempo)?;
        let events = source.editable_audio_events_view()?;
        let audible = || {
            events
                .events
                .iter()
                .filter(|e| e.active && e.start >= root.view_start && e.start < root.view_end)
        };
        let peak = audible()
            .map(|event| event.gain.linear())
            .fold(0.0_f32, f32::max);
        for event in audible() {
            let local = root
                .root_frame_at(event.start, tempo)?
                .saturating_sub(offset);
            let frame = start
                .checked_add(local)
                .ok_or(Invalid("groove exceeds the timeline"))?;
            let beat = tempo.frame_to_beat(frame)?.raw().saturating_sub(origin);
            if beat >= template.cycle {
                continue;
            }
            let velocity = (127. * event.gain.linear() / peak).round().clamp(1., 127.) as u8;
            template.add(beat, velocity, 1);
        }
        Ok(template)
    }

    pub(super) fn into_groove(self, p: &Project, id: ClipId) -> Result<Groove, Invalid> {
        if self.gates.is_empty() {
            return Err(Invalid("no active notes, events or transients found"));
        }
        if self.gates.len() > MAX_GROOVE_HITS {
            return Err(Invalid("select a shorter source with up to 4096 hits"));
        }
        let stem = p
            .clip_name(id)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "clip")
            .unwrap_or("groove");
        let stem = stem[..stem.floor_char_boundary(120)].trim_end();
        let name = (1..=p.grooves().len() + 1)
            .map(|i| {
                if i == 1 {
                    stem.to_string()
                } else {
                    format!("{stem} {i}")
                }
            })
            .find(|name| !p.grooves().iter().any(|g| g.name.as_ref() == name))
            .ok_or(Invalid("choose a unique groove name"))?;
        Ok(Groove {
            name: name.into(),
            cycle: BeatTime::from_raw(self.cycle),
            hits: self
                .gates
                .into_iter()
                .map(|(raw, (_, velocity))| (BeatTime::from_raw(raw), velocity))
                .collect(),
            settings: Default::default(),
        })
    }
}

impl EditorView {
    pub(super) fn store_groove(&mut self, clip: ClipId, result: Result<Template, Invalid>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if self.edit_pending() || self.any_recording_blocks_edits() {
            self.status = "groove cancelled · another edit is active".into();
            return;
        }
        match result.and_then(|t| t.into_groove(&state.project, clip)) {
            Ok(groove) => {
                let status = format!(
                    "added {} to groove pool · {} hits",
                    groove.name,
                    groove.hits.len()
                );
                if self.enqueue(Request::Edit(
                    TrackCommand::EditGroove(GrooveEdit::Add(groove)).into(),
                )) {
                    self.status = status;
                }
            }
            Err(e) => self.error = Some(e.0.into()),
        }
    }
}
