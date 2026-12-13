//! Only an explicit tempo label and matching whole-beat duration qualify.
//! Never infer tempo from an arbitrary track number or a scrub gesture.
use super::*;
use std::num::NonZeroU32;

impl EditorView {
    pub(super) fn audition_tempo(&self, request: &PlaybackPreviewRequest) -> Option<u32> {
        if !self.browser.sync_audition
            || request.start_fraction != 0.0
            || !self
                .audio
                .as_ref()?
                .control
                .status()?
                .playing
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        let path = match &request.source {
            BrowserPlaybackSource::File(path) => path.as_path(),
            BrowserPlaybackSource::ProjectSample(BrowserItemKey::ProjectSample(_, _, id), _) => {
                self.state.as_ref()?.project.asset(*id)?.path()
            }
            _ => return None,
        };
        tempo_label(path.file_stem()?.to_str()?)
    }
}

fn tempo_label(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    if ["oneshot", "one-shot", "one_shot", "one shot"]
        .iter()
        .any(|label| lower.contains(label))
    {
        return None;
    }
    let mut found = None;
    for (index, _) in lower.match_indices("bpm") {
        let before = lower.get(..index)?.trim_end_matches([' ', '_', '-']);
        let after = lower.get(index + 3..)?;
        let prefix = before.trim_end_matches(|c: char| c.is_ascii_digit());
        if prefix.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '.')
            || after.starts_with(|c: char| c.is_ascii_alphanumeric())
        {
            continue;
        }
        let bpm = before.get(prefix.len()..)?.parse::<u32>().ok()?;
        if found.is_some() || !(30..=300).contains(&bpm) {
            return None;
        }
        found = Some(bpm);
    }
    found
}

pub(super) fn loop_length(bpm: u32, frames: usize, rate: u32) -> Option<NonZeroU32> {
    if rate == 0 {
        return None;
    }
    let length = frames as f64 * f64::from(bpm) / (60.0 * f64::from(rate));
    let beats = length.round();
    if !(2.0..=256.0).contains(&beats) || (length - beats).abs() > 0.01 {
        return None;
    }
    NonZeroU32::new(beats as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_unambiguous_tempo_labels_qualify() {
        for name in ["drums_124BPM_A", "124 bpm", "loop (124-bpm)"] {
            assert_eq!(tempo_label(name), Some(124));
        }
        for name in [
            "kick 01",
            "one_shot_120bpm",
            "loop 124",
            "124.5bpm",
            "124bpm 122bpm",
            "999bpm",
            "124bpms",
            "x124bpm",
        ] {
            assert_eq!(tempo_label(name), None);
        }
    }

    #[test]
    fn length_tolerates_rounding_but_excludes_short_hits_and_tails() {
        assert_eq!(
            loop_length(120, 96_001, 48_000).map(NonZeroU32::get),
            Some(4)
        );
        for frames in [0, 2_000, 24_000, 95_000, 96_500, 6_168_000] {
            assert_eq!(loop_length(120, frames, 48_000), None);
        }
        assert_eq!(loop_length(120, 96_000, 0), None);
    }
}
