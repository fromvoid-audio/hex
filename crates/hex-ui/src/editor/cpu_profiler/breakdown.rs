//! Keep the unsmoothed measurement that drove a ranked track reading.
//! Device rankings have independent clocks and must never be subtracted here.
use std::fmt::Write as _;

pub(super) struct Breakdown {
    sequence: u16,
    total: u32,
    instrument: (u64, u32),
    effects: Vec<(u64, Option<u32>)>,
}

impl Breakdown {
    pub(super) fn capture(
        track: &hex_project::Track,
        observation: &hex_engine::PreparedPlaybackObservation,
        epoch: u16,
        sequence: u16,
    ) -> Option<Self> {
        let instrument = track.instrument()?;
        let owner = observation
            .track_output_meter(track.id())?
            .render_work()
            .sample()?;
        if (owner.epoch, owner.sequence) != (epoch, sequence) {
            return None;
        }
        let id = instrument.id().value();
        let load = observation
            .meter(id, instrument.state().type_id())?
            .instrument_work()
            .contribution(owner)?;
        let effects = track
            .devices()
            .iter()
            .map(|device| {
                let id = device.id().value();
                let load = observation
                    .meter(id, device.state().type_id())
                    .and_then(|meter| meter.render_work().contribution(owner));
                (id, load)
            })
            .collect();
        let detail = Self {
            sequence,
            total: owner.hundredths_percent,
            instrument: (id, load),
            effects,
        };
        // A replaced observation or overlapping scopes must not generate a
        // misleading negative or silently clamped residual.
        (u64::from(load) + detail.inline_effects() <= u64::from(detail.total)).then_some(detail)
    }

    fn inline_effects(&self) -> u64 {
        self.effects
            .iter()
            .filter_map(|(_, load)| load.map(u64::from))
            .sum::<u64>()
    }

    fn other(&self) -> f64 {
        (f64::from(self.total) - f64::from(self.instrument.1) - self.inline_effects() as f64)
            / 100.0
    }

    pub(super) fn summary(&self) -> String {
        let synth = f64::from(self.instrument.1);
        format!(
            "sample {:.2}% · instrument {:.2}% · inline fx {:.2}% · other {:.2}%",
            f64::from(self.total) / 100.0,
            synth / 100.0,
            self.inline_effects() as f64 / 100.0,
            self.other()
        )
    }

    pub(super) fn write_report(&self, track: u64, text: &mut String) {
        let _ = writeln!(
            text,
            "track={track} sample={} total_pct={:.2} instrument={} instrument_pct={:.2} other_pct={:.2}",
            self.sequence,
            f64::from(self.total) / 100.0,
            self.instrument.0,
            f64::from(self.instrument.1) / 100.0,
            self.other()
        );
        for &(id, load) in &self.effects {
            let _ = write!(text, "  effect={id} inline_pct=");
            if let Some(load) = load {
                let _ = writeln!(text, "{:.2}", f64::from(load) / 100.0);
            } else {
                text.push_str("unavailable\n");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_keeps_unranked_effects_and_never_charges_unsampled_work() {
        let detail = Breakdown {
            sequence: 42,
            total: 1221,
            instrument: (267, 651),
            effects: vec![
                (273, Some(82)),
                (274, None),
                (299, Some(14)),
                (343, Some(4)),
            ],
        };
        assert_eq!(
            detail.summary(),
            "sample 12.21% · instrument 6.51% · inline fx 1.00% · other 4.70%"
        );
        let mut text = String::new();
        detail.write_report(266, &mut text);
        assert!(text.contains(
            "track=266 sample=42 total_pct=12.21 instrument=267 instrument_pct=6.51 other_pct=4.70"
        ));
        assert!(text.contains("effect=274 inline_pct=unavailable"));
        assert!(text.contains("effect=343 inline_pct=0.04"));
    }
}
