//! Draw once per selected event. The project receives concrete gains so that
//! preview, playback and redo always use the same result.
use super::*;
use hex_project::{Clip, ClipGain, Invalid};

pub(super) const MAX_AMOUNT: i32 = 24_000;

fn draw(current: ClipGain, amount: i32) -> Result<ClipGain, Invalid> {
    if !(1..=MAX_AMOUNT).contains(&amount) {
        return Err(Invalid("invalid random gain range"));
    }
    let center = current.millidb();
    let low = (center - amount).max(ClipGain::MIN_MILLIDB);
    let high = (center + amount).min(ClipGain::MAX_MILLIDB);
    // Sample the available interval without piling up at the gain limits.
    // Skip the current value so even a single selected hit gets an edit.
    let value = fastrand::i32(low..high);
    ClipGain::new(if value >= center { value + 1 } else { value })
}

impl EditorView {
    pub(super) fn randomize_event_gain(&mut self) {
        let selection = &self.audio_detail.event;
        let amount = self.audio_detail.random_gain_millidb;
        if amount == 0
            || selection.source_view
            || !self.event_context_current()
            || self.edit_pending()
            || selection.pending.is_some()
            || selection.gesture.is_some()
            || self.activation_gesture_blocked()
        {
            return;
        }
        let Some(clip) = self
            .state
            .as_ref()
            .and_then(|state| state.project.editable_audio_clip(self.detail_clip_id()?))
        else {
            return;
        };
        match gain_edit(clip, selection, amount) {
            Ok(operation) => self.event_commit(operation),
            Err(error) => self.error = Some(error.0.into()),
        }
    }
}

fn gain_edit(clip: &Clip, selection: &State, amount: i32) -> Result<AudioEventEdit, Invalid> {
    let events = clip.editable_audio_events_view()?;
    let range = selection.range.filter(|(a, b)| a < b);
    if range.is_some() || selection.multiple() {
        let mut gains = Vec::new();
        for event in events.events.iter().filter(|e| match range {
            Some((start, end)) => e.start < end && e.end > start,
            None => selection.contains_event(e.id),
        }) {
            gains.push((event.id, draw(event.gain, amount)?));
        }
        if range.is_none() && gains.len() != selection.selected_ids().count() {
            return Err(Invalid("audio event selection changed"));
        }
        if gains.is_empty() {
            return Err(Invalid("no audio events in the selection"));
        }
        return Ok(AudioEventEdit::SetGains { gains });
    }
    let event = events
        .events
        .iter()
        .find(|e| Some(e.id) == selection.selected)
        .ok_or(Invalid("select an audio event or time range"))?;
    if let Some((path, id)) = &selection.retained_selection {
        let inner = retained_events(clip, path)
            .filter(|_| path.first() == Some(&event.source))
            .ok_or(Invalid("retained audio selection changed"))?;
        let child = inner
            .events
            .iter()
            .find(|e| e.id == *id)
            .ok_or(Invalid("retained audio selection changed"))?;
        return Ok(AudioEventEdit::SetRetainedGain {
            sources: path.clone(),
            event: *id,
            gain: draw(child.gain, amount)?,
        });
    }
    Ok(AudioEventEdit::SetGain {
        event: event.id,
        gain: draw(event.gain, amount)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_gain_respects_both_limits_and_the_current_gain() {
        for center in [ClipGain::MIN_MILLIDB, -8750, ClipGain::MAX_MILLIDB] {
            let gain = ClipGain::new(center).unwrap();
            let result = draw(gain, 500).unwrap();
            assert!((1..=500).contains(&result.millidb().abs_diff(center)));
        }
    }
}
