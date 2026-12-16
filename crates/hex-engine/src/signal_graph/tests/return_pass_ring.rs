//! Committed dry and bypassed send history across hosted Return cuts.
use super::*;

const DELAY: usize = 512;

fn add_delayed_return(fixture: &mut Fixture, sender: usize) -> hex_project::ReturnId {
    let track = fixture.tracks[sender];
    let Created::ReturnTrack(bus) = fixture
        .editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "wet".into(),
        }))
        .unwrap()
    else {
        panic!("Return");
    };
    fixture
        .editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track,
            return_track: bus,
            gain: 0.5,
        }))
        .unwrap();
    fixture
        .editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: state(DELAY as u32).unwrap(),
            },
        ))
        .unwrap();
    bus
}

#[test]
fn bypassed_return_uses_only_the_sending_track_across_a_ring_wrap() {
    let mut fixture = fixture(&[&[], &[]], 1024);
    let bus = add_delayed_return(&mut fixture, 1);
    let revision = prepare(&fixture).unwrap();
    let graph = revision.arrangement().signal_graph.as_ref().unwrap();
    let (source, gain) = graph.direct_return_send(bus).unwrap();
    let mut runtime = SignalRuntime::new(Arc::clone(graph)).unwrap();
    let signal = |frame: usize| [frame as f32 / 1024.0, -0.25];
    runtime.delays.begin_transaction().unwrap();
    let mut dry = [[0.125, -0.5]; DELAY + 17];
    let mut sent = std::array::from_fn::<_, { DELAY + 17 }, _>(signal);
    runtime
        .edge_block(graph.resident_main_alignment(0).unwrap().0, &mut dry)
        .unwrap();
    runtime
        .edge_block(graph.resident_main_alignment(1).unwrap().0, &mut sent)
        .unwrap();
    runtime.delays.commit_transaction().unwrap();
    let mut pass = None;
    assert!(runtime.write_committed_return_bypass(source, gain, 0.5, DELAY as u32, &mut pass));
    let mut pcm = [[0.0; 2]; DELAY];
    pass.unwrap().process(&mut pcm);
    for (offset, frame) in pcm.into_iter().enumerate() {
        let [left, right] = signal(offset + 17);
        assert_eq!(frame, [0.125 + left * 1.25, -0.5 + right * 1.25]);
    }
}

#[test]
fn sole_routed_return_alignment_supplies_bounded_committed_dry_pcm() {
    let mut fixture = fixture(&[&[]], 1024);
    let track = fixture.tracks[0];
    add_delayed_return(&mut fixture, 0);
    let revision = prepare(&fixture).unwrap();
    let graph = revision.arrangement().signal_graph.as_ref().unwrap();
    let (dry, arrival) = graph.resident_main_alignment(0).unwrap();
    assert_eq!(arrival, 0);
    assert_eq!(graph.main_latency(), DELAY as u32);
    assert_eq!(
        graph.pre_main_endpoints(dry),
        Some((NodeId::Fader(track.value()), NodeId::Main))
    );
    assert_eq!(
        graph.return_latency(0).unwrap().default_route_delay_frames,
        0
    );
    let planned = graph.pre_main_edges[dry];
    assert_eq!(
        graph
            .plan
            .edges()
            .iter()
            .enumerate()
            .filter_map(|(index, edge)| (edge.delay_frames != 0).then_some(index))
            .collect::<Vec<_>>(),
        [planned]
    );

    let mut provider = SignalRuntime::new(Arc::clone(graph)).unwrap();
    let signal = |frame: usize| {
        let phase = (frame % 127) as f32 / 256.0;
        [phase, -phase]
    };
    provider.delays.begin_transaction().unwrap();
    let mut prefix = std::array::from_fn::<_, { DELAY - 1 }, _>(signal);
    provider.edge_block(dry, &mut prefix).unwrap();
    provider.delays.commit_transaction().unwrap();
    assert!(
        provider
            .committed_resident_main_alignment(0, DELAY as u32)
            .is_none()
    );

    provider.delays.begin_transaction().unwrap();
    let mut wrap = std::array::from_fn::<_, 263, _>(|offset| signal(DELAY - 1 + offset));
    provider.edge_block(dry, &mut wrap).unwrap();
    assert!(
        provider
            .committed_resident_main_alignment(0, DELAY as u32)
            .is_none()
    );
    provider.delays.commit_transaction().unwrap();

    let mut pass = provider
        .committed_resident_main_alignment(0, DELAY as u32)
        .unwrap();
    assert_eq!(pass.latency_frames(), DELAY as u32);
    assert!(
        provider
            .committed_resident_main_alignment(1, DELAY as u32)
            .is_none()
    );
    assert!(
        provider
            .committed_resident_main_alignment(0, DELAY as u32 - 1)
            .is_none()
    );
    // Reject a speculative write without publishing it into the value snapshot.
    provider.delays.begin_transaction().unwrap();
    let mut poison = [[-1.0, 1.0]; 17];
    provider.edge_block(dry, &mut poison).unwrap();
    assert!(
        provider
            .committed_resident_main_alignment(0, DELAY as u32)
            .is_none()
    );
    provider.delays.rollback_transaction().unwrap();

    let cut = DELAY - 1 + 263;
    let mut old_edge = std::array::from_fn::<_, 769, _>(|offset| signal(cut + offset));
    let mut passive = old_edge;
    pass.process(&mut passive);
    provider.delays.begin_transaction().unwrap();
    provider.edge_block(dry, &mut old_edge).unwrap();
    provider.delays.commit_transaction().unwrap();
    for (offset, frame) in passive.iter().enumerate() {
        assert_eq!(*frame, signal(cut - DELAY + offset));
    }
    assert_eq!(passive, old_edge);
}
