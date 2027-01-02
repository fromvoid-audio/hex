use hex_project::{
    BeatTime,
    generator::{Control, Generator},
};

/// Write the next audible step. Repeated pointer events before that step
/// replace each other. A loop's last gap leads into its first clock tick.
pub(super) fn adjust(
    g: &mut Generator,
    control: Control,
    value: u8,
    at: Option<BeatTime>,
    end: BeatTime,
    cycle: Option<(BeatTime, BeatTime)>,
) -> Result<(), hex_project::Invalid> {
    let tick = BeatTime::ONE.raw() * 4 / u64::from(g.division);
    let at = at.map(|beat| {
        let next = beat.raw().div_ceil(tick).saturating_mul(tick);
        if let Some((lo, hi)) = cycle
            && beat < hi
            && next >= hi.raw()
        {
            let first = lo.raw().div_ceil(tick).saturating_mul(tick);
            if first < hi.raw() {
                return BeatTime::from_raw(first);
            }
        }
        let last = end.raw().saturating_sub(1) / tick * tick;
        BeatTime::from_raw(next.min(last))
    });
    g.set(control, value, at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::generator::Kind;

    #[test]
    fn drag_samples_share_the_next_clock_tick_and_wrap_at_the_end() {
        let mut g = Generator::new(Kind::Rail);
        for (raw, value) in [(1, 50), (100, 54), (BeatTime::ONE.raw() - 1, 62)] {
            adjust(
                &mut g,
                Control::Root,
                value,
                Some(BeatTime::from_raw(raw)),
                BeatTime::ONE,
                Some((BeatTime::ZERO, BeatTime::ONE)),
            )
            .unwrap();
        }
        assert_eq!(
            g.moves,
            [
                (BeatTime::ZERO, Control::Root, 62),
                (BeatTime::from_ratio(1, 4).unwrap(), Control::Root, 54)
            ]
        );
        assert_eq!(g.root, 48);
    }
}
