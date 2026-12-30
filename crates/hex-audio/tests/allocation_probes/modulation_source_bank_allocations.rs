//! Isolated source-bank transactions, not native callback integration.
use hex_lattice::{ModulationSourceBank, ModulationSourceId, PreparedModulationSource};
use std::hint::black_box;

#[test]
fn source_bank_render_commit_rollback_and_inherit_do_not_allocate() {
    let id = ModulationSourceId::new(1).unwrap();
    let source = PreparedModulationSource::free(id, 48_000.0, 7.0, 0.0).unwrap();
    let random_id = ModulationSourceId::new(2).unwrap();
    let random = PreparedModulationSource::random_hold(random_id, 48_000, 1, 3_000.0).unwrap();
    let shaped = PreparedModulationSource::tempo_random_hold(
        ModulationSourceId::new(3).unwrap(),
        48000,
        3,
        0.5,
        120.,
        180.,
    )
    .unwrap()
    .with_random_shape(0.75, false, hex_lattice::RandomTrigger::Song)
    .unwrap();
    let mut first = ModulationSourceBank::new(&[source, random, shaped], 128).unwrap();
    let mut second = ModulationSourceBank::new(&[source, random, shaped], 128).unwrap();
    let meter = hex_lattice::ModulationOutputMeter::default();
    let info = allocation_counter::measure(|| {
        for _ in 0..32 {
            first.begin();
            first.render_chunk(128).unwrap();
            black_box(first.samples(id).unwrap());
            black_box(first.samples(random_id).unwrap());
            first.rollback();
            first.begin();
            first.render_chunk(128).unwrap();
            let reading = first
                .reading_for_output(random_id, hex_lattice_contract::ModulationOutputId::MAIN)
                .unwrap();
            meter.publish(reading);
            assert_eq!(
                meter.read().unwrap().sample,
                first.samples(random_id).unwrap()[127]
            );
            first.retarget(source).unwrap();
            first.commit().unwrap();
            second.inherit_committed(&first).unwrap();
        }
    });
    assert_eq!(info.count_total, 0);
    assert_eq!(info.bytes_total, 0);
    assert_eq!(info.count_current, 0);
    assert_eq!(info.bytes_current, 0);
}
