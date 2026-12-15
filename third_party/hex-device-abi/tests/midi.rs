#![cfg(unix)]
use hex_device_abi::{MidiCall, MidiQuery, PackageModule};
use hex_lattice_contract::package_abi::*;
use std::process::Command;

struct Values;
impl MidiQuery for Values {
    fn beat(&self, offset: u32) -> Option<u64> {
        (offset == 16).then_some(123)
    }
    fn parameter(&self, id: u32, offset: u32) -> Option<f32> {
        (id == 4 && offset == 1).then_some(1.)
    }
}

#[test]
fn midi_negotiation_scoped_queries_and_same_generation_history() {
    let dir = std::env::temp_dir().join(format!("hex-midi-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let build = |name: &str, omit: bool| {
        let path = dir.join(name);
        let mut cc = Command::new("cc");
        cc.args([
            "-std=c11",
            "-shared",
            "-fPIC",
            "-I../hex-device-abi-qual/include",
            "tests/midi.c",
        ]);
        if omit {
            cc.arg("-DOMIT_ENTRY");
        }
        assert!(cc.arg("-o").arg(&path).status().unwrap().success());
        let module = PackageModule::load(&path);
        std::fs::remove_file(path).unwrap();
        module
    };
    assert!(matches!(
        build("missing", true),
        Err(AbiStatus::UnsupportedAbi)
    ));
    let module = build("present", false).unwrap();
    let mut device = module.create_instance(48000).unwrap();
    let other = build("other", false).unwrap();
    std::fs::remove_dir(dir).unwrap();
    let check = |m: &PackageModule, rate| {
        let source = m.create_instance(rate).unwrap();
        device.midi_read(
            &AbiMidiRequest::new(MIDI_CAN_COPY),
            MidiCall {
                source: Some(&source),
                ..Default::default()
            },
        )
    };
    assert_eq!(check(&module, 48000).unwrap().compatible, 1);
    assert_eq!(check(&module, 44100), Err(AbiStatus::InvalidArg));
    assert_eq!(check(&other, 48000), Err(AbiStatus::InvalidArg));
    let mut input = [AbiMidiEvent::default(); MIDI_MAX_EVENTS];
    input[0] = AbiMidiEvent {
        kind: MIDI_OFF,
        occurrence_id: u64::MAX,
        ..Default::default()
    };
    let mut output = [AbiMidiEvent::default(); MIDI_MAX_EVENTS];
    let mut request = AbiMidiRequest::new(MIDI_PROCESS);
    request.frames = 16;
    request.input_count = 1;
    let mut process = |capacity| {
        request.output_capacity = capacity;
        device.midi_write(
            &request,
            MidiCall {
                input: Some(&input),
                output: Some(&mut output),
                query: Some(&Values),
                source: None,
            },
        )
    };
    assert_eq!(process(260), Err(AbiStatus::InvalidArg));
    assert_eq!(process(0), Err(AbiStatus::InvalidOutput));
    assert_eq!(process(1).unwrap().count, 1);
    assert_eq!(input[0], output[0]);
    assert_eq!(
        device.midi_read(&request, MidiCall::default()),
        Err(AbiStatus::InvalidArg)
    );
}
