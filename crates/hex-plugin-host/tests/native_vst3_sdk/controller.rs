//! Actual no-editor SDK controller data; no native Hex application is started.
use super::*;

#[path = "controller/extension.rs"]
mod extension;

fn wait_controller_held(case: &Case) {
    let until = Instant::now() + Duration::from_secs(2);
    while case.observation().is_none_or(|values| values[0] != 26) {
        assert!(
            Instant::now() < until,
            "actual SDK formatter did not enter hold"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn held_controller_query_keeps_pcm_running_and_cancels_without_sdk_teardown() {
    for cancel in [false, true] {
        let case = Case::new();
        let cancellation = PreparationCancellation::new_on_control().unwrap();
        let token = cancellation.token_on_control();
        let mut instance =
            Prepared::prepare(&build(), source(), options(), cancellation, case.setup(93)).unwrap();
        let child = instance.child_id_on_control();
        let initial = instance.ready().initial_state.clone();
        instance
            .begin_parameter_page_on_worker(ParameterPageQuery::default())
            .unwrap();
        wait_controller_held(&case);
        for n in 0..4 {
            assert!(matches!(
                instance.poll_parameter_page_on_worker().unwrap(),
                ParameterPageProgress::Pending
            ));
            assert!(
                instance
                    .begin_parameter_page_on_worker(ParameterPageQuery::default())
                    .is_err()
            );
            assert!(instance.stop_and_reap_on_control().is_err());
            let input = request(instance.configuration(), n);
            let output = instance.exchange_on_worker(input).unwrap();
            for (actual, original) in output.pcm[..8].iter().zip(&input.pcm[..8]) {
                let scale = 0.5 + n as f32 * 0.125;
                assert_eq!(*actual, [original[0] * scale, original[1] * scale]);
            }
        }
        assert_eq!(instance.child_id_on_control(), child);
        assert_eq!(instance.completed_blocks_on_control(), 4);
        assert_eq!(instance.ready().initial_state, initial);
        assert_eq!(
            case.observation().unwrap()[9],
            0,
            "no SDK stop under getter"
        );
        if cancel {
            token.cancel_on_control();
            assert!(matches!(
                instance.poll_parameter_page_on_worker(),
                Err(Error::Cancelled)
            ));
            let retired = instance.cancel_and_reap_on_control().unwrap();
            assert!(!retired.status.success() && retired.terminal.is_none());
            assert!(
                !case.release().exists(),
                "guardian retires held source without releasing getter"
            );
            let observed = case.observation().unwrap();
            assert_eq!((observed[1], observed[4], observed[9]), (0, 0, 0));
            assert!(instance.child_id_on_control().is_none());
        } else {
            fs::write(case.release(), b"release actual SDK formatter").unwrap();
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                match instance.poll_parameter_page_on_worker().unwrap() {
                    ParameterPageProgress::Page(page) => {
                        assert_eq!(page.as_slice()[0].id, 7);
                        break;
                    }
                    ParameterPageProgress::Pending => {}
                    ParameterPageProgress::Changed { .. } => panic!("unversioned first query"),
                    ParameterPageProgress::Conversion(_)
                    | ParameterPageProgress::Editor(_)
                    | ParameterPageProgress::EditorSeal(_)
                    | ParameterPageProgress::EditorFrontier(_)
                    | ParameterPageProgress::EditorAdmission(_) => {
                        panic!("expected metadata page")
                    }
                }
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(1));
            }
            let retired = instance.stop_and_reap_on_control().unwrap();
            assert!(retired.status.success());
            assert_eq!(retired.terminal.unwrap().blocks, 4);
            assert_eq!(case.observation().unwrap()[1], 0);
        }
    }
}
use crate::protocol::{
    ParameterConversion, ParameterConversionResult, ParameterConversionStatus, ParameterPage,
    ParameterPageProgress, ParameterPageQuery, ParameterPlainValue, ParameterText,
};

fn converted(
    mut poll: impl FnMut() -> crate::Result<ParameterPageProgress>,
) -> Box<ParameterConversionResult> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match poll().unwrap() {
            ParameterPageProgress::Pending => {}
            ParameterPageProgress::Conversion(value) => return value,
            other => panic!("actual SDK conversion terminal: {other:?}"),
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
}
fn convert(
    instance: &mut Prepared,
    conversion: ParameterConversion,
) -> Box<ParameterConversionResult> {
    instance
        .begin_parameter_page_on_worker(ParameterPageQuery {
            conversion: Some(conversion),
            ..ParameterPageQuery::default()
        })
        .unwrap();
    converted(|| instance.poll_parameter_page_on_worker())
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn sdk_text_and_plain_conversions_preserve_live_values_pcm_and_stopped_source() {
    for variant in [91, 92, 80] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(variant),
        )
        .unwrap();
        let child = instance.child_id_on_control();
        let initial = instance.ready().initial_state.clone();
        let before = page(&mut instance, ParameterPageQuery::default());
        let id = if variant == 91 { 7 } else { 0 };
        let parsed = convert(
            &mut instance,
            ParameterConversion::Parse {
                id,
                text: ParameterText::from_text("double").unwrap(),
            },
        );
        if variant == 80 {
            assert_eq!(parsed.status, ParameterConversionStatus::Unsupported);
            assert_eq!(parsed.normalized, None);
            let value = convert(
                &mut instance,
                ParameterConversion::Format {
                    id,
                    normalized: 0.5,
                },
            );
            assert_eq!(value.normalized, Some(0.5));
            assert_eq!(value.plain, ParameterPlainValue::Finite(0.5));
            assert_eq!(value.display, None);
        } else {
            assert_eq!(parsed.status, ParameterConversionStatus::Converted);
            assert_eq!(parsed.normalized, Some(0.5));
            assert_eq!(parsed.plain, ParameterPlainValue::Finite(2.0));
            assert_eq!(
                parsed.display.unwrap(),
                ParameterText::from_text("double").unwrap()
            );
            let value = convert(
                &mut instance,
                ParameterConversion::Format {
                    id,
                    normalized: 0.8125,
                },
            );
            assert_eq!(value.normalized, Some(0.8125));
            assert_eq!(value.plain, ParameterPlainValue::Finite(3.25));
            assert_eq!(
                value.display.unwrap(),
                ParameterText::from_text("3.250 x").unwrap()
            );
            let value = convert(
                &mut instance,
                ParameterConversion::FromPlain {
                    id,
                    plain: ParameterPlainValue::Finite(3.0),
                },
            );
            assert_eq!(value.normalized, Some(0.75));
            assert_eq!(value.plain, ParameterPlainValue::Finite(3.0));
            let value = convert(
                &mut instance,
                ParameterConversion::Parse {
                    id,
                    text: ParameterText::from_text("invalid text").unwrap(),
                },
            );
            assert_eq!(value.status, ParameterConversionStatus::Refused);
            assert_eq!(value.normalized, None);
            let value = convert(
                &mut instance,
                ParameterConversion::FromPlain {
                    id,
                    plain: ParameterPlainValue::NegativeInfinity,
                },
            );
            assert_eq!(value.status, ParameterConversionStatus::Refused);
            assert_eq!(value.normalized, None);
        }
        let missing = convert(
            &mut instance,
            ParameterConversion::Parse {
                id: 999,
                text: ParameterText::from_text("double").unwrap(),
            },
        );
        assert_eq!(missing.status, ParameterConversionStatus::Missing);
        assert_eq!(missing.normalized, None);
        let after = page(&mut instance, ParameterPageQuery::default());
        assert_eq!(
            *before, *after,
            "SDK conversion is not a setter or metadata edit"
        );
        assert_eq!(instance.ready().initial_state, initial);
        assert_eq!(instance.completed_blocks_on_control(), 0);
        let input = request(instance.configuration(), 0);
        let output = instance.exchange_on_worker(input).unwrap();
        for (output, input) in output.pcm[..8].iter().zip(&input.pcm[..8]) {
            assert_eq!(*output, [input[0] * 0.5, input[1] * 0.5]);
        }
        let mut stopped = instance.quiesce_retained_on_control().unwrap();
        stopped
            .begin_parameter_page_on_control(ParameterPageQuery {
                conversion: Some(ParameterConversion::Format {
                    id,
                    normalized: 0.5,
                }),
                ..ParameterPageQuery::default()
            })
            .unwrap();
        let value = converted(|| stopped.poll_parameter_page_on_control());
        assert_eq!(value.normalized, Some(0.5));
        assert_eq!(stopped.child_id_on_control(), child);
        assert_eq!(stopped.completed_blocks(), 1);
        assert_eq!(
            (
                case.observation().unwrap()[10],
                case.observation().unwrap()[11]
            ),
            (1, 0)
        );
        assert!(stopped.retire_on_control().unwrap().status.success());
        assert_eq!(case.observation().unwrap()[1], 0);
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn malformed_sdk_parse_success_retires_original_source_without_fabricated_value() {
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(94),
    )
    .unwrap();
    let initial = instance.ready().initial_state.clone();
    instance
        .begin_parameter_page_on_worker(ParameterPageQuery {
            conversion: Some(ParameterConversion::Parse {
                id: 7,
                text: ParameterText::from_text("malformed sdk result").unwrap(),
            }),
            ..ParameterPageQuery::default()
        })
        .unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match instance.poll_parameter_page_on_worker() {
            Ok(ParameterPageProgress::Pending) => {}
            Err(Error::Worker(11)) => break,
            other => panic!("invalid SDK success must refuse source: {other:?}"),
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    assert_eq!(instance.ready().initial_state, initial);
    assert_eq!(instance.completed_blocks_on_control(), 0);
    let retired = instance.cancel_and_reap_on_control().unwrap();
    assert!(!retired.status.success() && retired.terminal.is_none());
    assert!(instance.child_id_on_control().is_none());
}

fn page(instance: &mut Prepared, query: ParameterPageQuery) -> Box<ParameterPage> {
    instance.begin_parameter_page_on_worker(query).unwrap();
    assert!(instance.begin_parameter_page_on_worker(query).is_err());
    assert!(instance.stop_and_reap_on_control().is_err());
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match instance.poll_parameter_page_on_worker().unwrap() {
            ParameterPageProgress::Page(page) => return page,
            ParameterPageProgress::Pending => {}
            ParameterPageProgress::Changed { .. } => panic!("unchanged fixture metadata"),
            ParameterPageProgress::Conversion(_)
            | ParameterPageProgress::Editor(_)
            | ParameterPageProgress::EditorSeal(_)
            | ParameterPageProgress::EditorFrontier(_)
            | ParameterPageProgress::EditorAdmission(_) => {
                panic!("expected metadata page")
            }
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn large_controller_inventory_pages_pcm_and_saved_state_remain_bounded() {
    const INVENTORY: u16 = 4_274;
    const PRIVATE_MIDI_HELPER: u32 = 0x400;
    const CAN_AUTOMATE: u32 = 1;
    const IS_HIDDEN: u32 = 1 << 4;
    const IS_READ_ONLY: u32 = 1 << 1;
    const IS_BYPASS: u32 = 1 << 16;
    let start = |case: &Case, inventory: &'static str, state| {
        let setup = case.setup_restore(37);
        Pending::prepare_with_restore(
            &build(),
            source(),
            options().preparation,
            state,
            PreparationCancellation::new_on_control().unwrap(),
            move |command| {
                setup(command);
                command.env("HEX_ORIGINAL_PARAMETER_INVENTORY", inventory);
            },
        )
        .and_then(|pending| pending.complete_on_control(Some(options().presentation)))
    };
    let case = Case::new();
    let mut instance = start(&case, "4274", None).unwrap();
    let first = page(&mut instance, ParameterPageQuery::default());
    let helper = first.as_slice()[0];
    assert_eq!((first.total, helper.id), (INVENTORY, 1001));
    assert_eq!((helper.default_normalized, helper.normalized), (0.0, 0.25));
    assert_eq!(helper.flags, PRIVATE_MIDI_HELPER | IS_HIDDEN | IS_READ_ONLY);
    assert!(!helper.is_editable() && !helper.supports_authored_automation());
    for (offset, unit_id) in [(1usize, 91i32), (2, 92), (3, 93)] {
        let bypass = first.as_slice()[offset];
        assert_eq!(bypass.flags, CAN_AUTOMATE | IS_BYPASS);
        assert_eq!(bypass.unit_id, unit_id);
        assert!(bypass.supports_authored_automation());
    }
    let last_page = |instance: &mut Prepared, revision| {
        page(
            instance,
            ParameterPageQuery {
                first: INVENTORY - 4,
                revision,
                conversion: None,
            },
        )
    };
    let last = last_page(&mut instance, first.revision);
    assert_eq!(
        last.as_slice()
            .iter()
            .map(|parameter| parameter.id)
            .collect::<Vec<_>>(),
        [5271, 5272, 5273, 7]
    );
    let mut input = request(instance.configuration(), 0);
    input
        .parameters
        .push(crate::transport::ParameterPoint {
            frame: 0,
            id: 7,
            normalized: 0.5,
        })
        .unwrap();
    let output = instance.exchange_on_worker(input).unwrap();
    assert_eq!(&output.pcm[..8], &input.pcm[..8]);
    let updated = page(&mut instance, ParameterPageQuery::default());
    let updated_gain = last_page(&mut instance, updated.revision);
    assert_eq!(
        (updated.total, updated_gain.as_slice()[3].normalized),
        (INVENTORY, 0.5)
    );
    let stopped = instance.quiesce_retained_on_control().unwrap();
    let (stopped, captured) = stopped.capture_state_retained_on_control().unwrap();
    assert!(stopped.retire_on_control().unwrap().status.success());
    let independent = Case::new();
    let mut restored = start(&independent, "4274", Some(captured)).unwrap();
    let values = page(&mut restored, ParameterPageQuery::default());
    let restored_gain = last_page(&mut restored, values.revision);
    assert_eq!(
        (values.total, restored_gain.as_slice()[3].normalized),
        (INVENTORY, 0.5)
    );
    assert!(
        restored
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
    for (malformed, diagnostic) in [
        ("8193", "inventory exceeds the host capacity"),
        ("duplicate", "invalid controller parameter inventory"),
        ("duplicate-bypass", "invalid controller parameter inventory"),
    ] {
        let case = Case::new();
        let error = start(&case, malformed, None)
            .err()
            .expect("inventory must refuse");
        assert!(error.to_string().contains(diagnostic), "{error}");
    }
    // Finite out-of-range defaults (e.g. -1.0) are clamped to [0.0, 1.0]
    // for commercial-SDK compatibility rather than failing the inventory.
    let clamped_case = Case::new();
    let mut clamped = start(&clamped_case, "invalid-default", None).unwrap();
    let clamped_page = page(&mut clamped, ParameterPageQuery::default());
    assert_eq!(clamped_page.as_slice()[0].default_normalized, 0.0);
    assert!(
        clamped
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_controller_pages_use_sdk_conversions_without_processing_or_replacing_source() {
    for variant in [91, 92] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup_restore(variant),
        )
        .unwrap();
        let child = instance.child_id_on_control();
        let initial = instance.ready().initial_state.clone();
        let first = page(&mut instance, ParameterPageQuery::default());
        assert_eq!(
            (first.first, first.total, first.as_slice().len()),
            (0, 1, 1)
        );
        let value = first.as_slice()[0];
        let id = if variant == 92 { 0 } else { 7 };
        assert_eq!(value.id, id);
        assert!(value.is_editable());
        assert_eq!((value.normalized, value.default_normalized), (0.25, 0.25));
        assert_eq!(value.plain, ParameterPlainValue::Finite(1.0));
        assert_eq!(value.default_plain, ParameterPlainValue::Finite(1.0));
        assert_eq!(
            value.title.as_utf16(),
            "gain".encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(
            value.units.as_utf16(),
            "ratio".encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(
            value.display.unwrap().as_utf16(),
            "unity".encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(
            value.default_display.unwrap().as_utf16(),
            "unity".encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(instance.completed_blocks_on_control(), 0);
        let observed = case.observation().unwrap();
        assert_eq!((observed[10], observed[11]), (0, 0));

        let mut input = request(instance.configuration(), 0);
        input
            .parameters
            .push(crate::transport::ParameterPoint {
                frame: 0,
                id,
                normalized: 0.5,
            })
            .unwrap();
        let output = instance.exchange_on_worker(input).unwrap();
        assert_eq!(&output.pcm[..8], &input.pcm[..8]); // SDK gain2 * independent block0 scale0.5.
        let current = page(&mut instance, ParameterPageQuery::default());
        assert!(current.revision > first.revision);
        let query = ParameterPageQuery {
            first: 0,
            revision: current.revision,
            conversion: None,
        };
        assert_eq!(current.as_slice()[0].normalized, 0.5);
        assert_eq!(
            current.as_slice()[0].plain,
            ParameterPlainValue::Finite(2.0)
        );
        assert_eq!(
            current.as_slice()[0].display.unwrap().as_utf16(),
            "double".encode_utf16().collect::<Vec<_>>()
        );

        instance
            .begin_parameter_page_on_worker(ParameterPageQuery {
                revision: first.revision,
                ..query
            })
            .unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match instance.poll_parameter_page_on_worker().unwrap() {
                ParameterPageProgress::Pending => {}
                ParameterPageProgress::Changed { revision, total } => {
                    assert_eq!((revision, total), (current.revision, 1));
                    break;
                }
                ParameterPageProgress::Page(_)
                | ParameterPageProgress::Conversion(_)
                | ParameterPageProgress::Editor(_)
                | ParameterPageProgress::EditorSeal(_)
                | ParameterPageProgress::EditorFrontier(_)
                | ParameterPageProgress::EditorAdmission(_) => {
                    panic!("stale metadata must invalidate enumeration")
                }
            }
            assert!(Instant::now() < until);
            thread::yield_now();
        }
        let mut stopped = instance.quiesce_retained_on_control().unwrap();
        stopped.begin_parameter_page_on_control(query).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        let stopped_page = loop {
            match stopped.poll_parameter_page_on_control().unwrap() {
                ParameterPageProgress::Page(page) => break page,
                ParameterPageProgress::Pending => {}
                ParameterPageProgress::Changed { .. } => panic!("same stopped metadata"),
                ParameterPageProgress::Conversion(_)
                | ParameterPageProgress::Editor(_)
                | ParameterPageProgress::EditorSeal(_)
                | ParameterPageProgress::EditorFrontier(_)
                | ParameterPageProgress::EditorAdmission(_) => {
                    panic!("expected stopped metadata page")
                }
            }
            assert!(Instant::now() < until);
            thread::yield_now();
        };
        assert_eq!(stopped_page.as_slice(), current.as_slice());
        assert_eq!(stopped.child_id_on_control(), child);
        assert_eq!(stopped.completed_blocks(), 1);
        assert_eq!(
            (
                case.observation().unwrap()[10],
                case.observation().unwrap()[11]
            ),
            (1, 0)
        );
        assert_eq!(
            &decode(&initial).unwrap().component.unwrap()[8..12],
            &1.0_f32.to_le_bytes()
        );
        assert!(stopped.retire_on_control().unwrap().status.success());
        assert_eq!(case.observation().unwrap()[1], 0);
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn authored_parameter_metadata_uses_loaded_class_and_sdk_flags() {
    let build = build();
    for (variant, id, steps) in [
        (80, 0, Some(0)),
        (81, 7, Some(3)),
        (83, 7, None),
        (84, 7, None),
    ] {
        let case = Case::new();
        let setup = case.setup(variant);
        let mut instance = Prepared::prepare(
            &build,
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            move |command| {
                setup(command);
                command.env("HEX_ORIGINAL_PARAMETER_INVENTORY", "9");
            },
        )
        .unwrap();
        let binding = instance.configuration().binding;
        let class = instance.configuration().identity.class;
        let wrong_class = ClassId::new([0xff; 16]).unwrap();
        assert!(
            instance
                .read_authored_parameter_metadata_on_control(wrong_class, &[id])
                .is_err()
        );
        assert!(
            instance
                .read_authored_parameter_metadata_on_control(class, &[id, 99])
                .is_err()
        );
        assert!(
            instance
                .read_authored_parameter_metadata_on_control(class, &[1001])
                .is_err()
        );
        let result = instance.read_authored_parameter_metadata_on_control(class, &[id]);
        if let Some(steps) = steps {
            let facts = result.unwrap();
            assert_eq!(facts.class(), class);
            assert_eq!(facts.binding(), binding);
            assert!(facts.revision() > 0);
            assert_eq!(facts.step_count(id), Some(steps));
        } else {
            assert!(result.is_err());
        }
        assert_eq!(instance.completed_blocks_on_control(), 0);
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn authored_pcm_rechecks_processing_capability_after_controller_refresh() {
    use crate::transport::{ParameterPoint, ProcessTiming};

    let build = build();
    for variant in [141, 142] {
        let case = Case::new();
        let prepare = |case: &Case| {
            Prepared::prepare(
                &build,
                source(),
                options(),
                PreparationCancellation::new_on_control().unwrap(),
                case.setup(variant),
            )
            .unwrap()
        };
        let mut instance = prepare(&case);
        let signature = page(&mut instance, ParameterPageQuery::default()).descriptor_signature;
        let class = instance.configuration().identity.class;
        let metadata = instance
            .read_authored_parameter_metadata_on_control(class, &[7])
            .unwrap();
        assert_eq!(metadata.step_count(7), Some(0));
        let input = |instance: &Prepared, sequence| {
            let mut block = request(instance.configuration(), sequence);
            block.timing = Some(ProcessTiming {
                playing: true,
                arrangement_frame: block.first_frame as i64,
                arrangement_beat_raw: None,
                tempo_micro_bpm: None,
                meter: Some((4, 4)),
                cycle_beats_raw: None,
            });
            for (frame, normalized) in [(0, 0.25), (7, 0.75)] {
                block
                    .parameters
                    .push(ParameterPoint {
                        frame,
                        id: 7,
                        normalized,
                    })
                    .unwrap();
            }
            block
        };

        let other_case = Case::new();
        let mut other = prepare(&other_case);
        assert_eq!(
            other.configuration().binding,
            instance.configuration().binding
        );
        assert!(matches!(
            other.exchange_authored_on_worker(input(&other, 0), &metadata),
            Err(Error::Protocol("authored parameter source differs"))
        ));
        assert_eq!(other.completed_blocks_on_control(), 0);
        assert!(other.stop_and_reap_on_control().unwrap().status.success());

        for sequence in 0..2 {
            let block = input(&instance, sequence);
            let reply = instance
                .exchange_authored_on_worker(block, &metadata)
                .unwrap();
            for (frame, (input, output)) in block.pcm[..8].iter().zip(&reply.pcm[..8]).enumerate() {
                let normalized = 0.25 + 0.5 * frame as f64 / 7.0;
                let gain = (normalized * 4.0 * (0.5 + sequence as f64 * 0.125)) as f32;
                for channel in 0..2 {
                    assert!((output[channel] - input[channel] * gain).abs() < 1e-6);
                }
            }
            let current = page(&mut instance, ParameterPageQuery::default());
            assert!(current.revision > metadata.revision());
            assert_eq!(
                current.descriptor_signature, signature,
                "feedback is not a descriptor change"
            );
        }

        fs::write(case.release(), b"change authored parameter capability").unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let current = page(&mut instance, ParameterPageQuery::default());
            let gain = &current.as_slice()[0];
            if gain.step_count != 0 || !gain.supports_authored_automation() {
                assert_ne!(
                    current.descriptor_signature, signature,
                    "descriptor change invalidates display caches"
                );
                break;
            }
            assert!(Instant::now() < until, "SDK metadata did not refresh");
            thread::yield_now();
        }
        if variant == 142 {
            assert!(matches!(
                instance.exchange_authored_on_worker(input(&instance, 2), &metadata),
                Err(Error::Worker(8))
            ));
            assert_eq!(instance.completed_blocks_on_control(), 2);
            assert!(
                !instance
                    .cancel_and_reap_on_control()
                    .unwrap()
                    .status
                    .success()
            );
            assert_eq!(
                case.observation().unwrap()[10],
                2,
                "stale input entered SDK DSP"
            );
        } else {
            // Variant 141 keeps kCanAutomate while changing step_count 0 -> 3.
            // A queued/in-flight point carrying the old step count must skip
            // nonterminally without taking the original processor offline, and
            // freshly reconciled metadata for step_count 3 must apply cleanly.
            let stale_block = input(&instance, 2);
            let stale_reply = instance
                .exchange_authored_on_worker(stale_block, &metadata)
                .unwrap();
            let scale = 0.5 + 2.0 * 0.125;
            let retained_gain = (0.75 * 4.0 * scale) as f32;
            for (in_frame, out_frame) in stale_block.pcm[..8].iter().zip(&stale_reply.pcm[..8]) {
                for channel in 0..2 {
                    assert!((out_frame[channel] - in_frame[channel] * retained_gain).abs() < 1e-6);
                }
            }
            assert_eq!(instance.completed_blocks_on_control(), 3);
            let reconciled = instance
                .read_authored_parameter_metadata_on_control(class, &[7])
                .unwrap();
            assert_eq!(reconciled.step_count(7), Some(3));
            let fresh_block = input(&instance, 3);
            let fresh_reply = instance
                .exchange_authored_on_worker(fresh_block, &reconciled)
                .unwrap();
            for (frame, (in_frame, out_frame)) in fresh_block.pcm[..8]
                .iter()
                .zip(&fresh_reply.pcm[..8])
                .enumerate()
            {
                let normalized = 0.25 + 0.5 * frame as f64 / 7.0;
                let gain = (normalized * 4.0 * (0.5 + 3.0 * 0.125)) as f32;
                for channel in 0..2 {
                    assert!((out_frame[channel] - in_frame[channel] * gain).abs() < 1e-6);
                }
            }
            assert_eq!(instance.completed_blocks_on_control(), 4);
            assert!(instance.stop_and_reap_on_control().unwrap().status.success());
            assert_eq!(case.observation().unwrap()[10], 4);
        }
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn authored_stale_step_count_keeps_processor_and_compatible_lanes_alive() {
    use crate::native::AuthoredParameterExtensionProgress as Progress;
    use crate::transport::{ParameterPoint, ProcessTiming};

    const STALE_STEP_COUNT_TWO_LANES_VARIANT: u32 = 163;
    const GAIN_ID: u32 = 7;
    const INDEPENDENT_ID: u32 = 23;

    let build = build();
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build,
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(STALE_STEP_COUNT_TWO_LANES_VARIANT),
    )
    .unwrap();
    let class = instance.configuration().identity.class;
    instance
        .reserve_authored_parameter_capacity_on_control(2)
        .unwrap();
    let metadata = instance
        .read_authored_parameter_metadata_on_control(class, &[GAIN_ID, INDEPENDENT_ID])
        .unwrap();
    assert_eq!(metadata.step_count(GAIN_ID), Some(0));
    assert_eq!(metadata.step_count(INDEPENDENT_ID), Some(0));
    assert_eq!(metadata.initial_normalized(GAIN_ID), Some(0.25));
    instance
        .arm_authored_parameter_metadata_on_control(metadata)
        .unwrap();

    let make_block = |instance: &Prepared, sequence, points: &[(u16, u32, f64)]| {
        let mut block = request(instance.configuration(), sequence);
        block.timing = Some(ProcessTiming {
            playing: true,
            arrangement_frame: block.first_frame as i64,
            arrangement_beat_raw: None,
            tempo_micro_bpm: None,
            meter: Some((4, 4)),
            cycle_beats_raw: None,
        });
        for &(frame, id, normalized) in points {
            block
                .parameters
                .push(ParameterPoint {
                    frame,
                    id,
                    normalized,
                })
                .unwrap();
        }
        block
    };

    // Block 0: both lanes active at step_count = 0.
    let block0 = make_block(
        &instance,
        0,
        &[(0, GAIN_ID, 0.75), (0, INDEPENDENT_ID, 0.5)],
    );
    let reply0 = instance.exchange_armed_authored_on_worker(block0).unwrap();
    let expected0 = (0.5_f64 * (0.75 * 4.0) * (0.5 * 4.0)) as f32;
    for (in_frame, out_frame) in block0.pcm[..8].iter().zip(&reply0.pcm[..8]) {
        for channel in 0..2 {
            assert!((out_frame[channel] - in_frame[channel] * expected0).abs() < 1e-5);
        }
    }

    // Trigger kParamTitlesChanged changing GAIN_ID step_count 0 -> 3 while INDEPENDENT_ID stays 0.
    let signature_before = page(&mut instance, ParameterPageQuery::default()).descriptor_signature;
    fs::write(case.release(), b"change gain step count to 3").unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    let refreshed = loop {
        let current = page(&mut instance, ParameterPageQuery::default());
        if let Some(gain) = current.as_slice().iter().find(|p| p.id == GAIN_ID)
            && gain.step_count == 3
        {
            assert_ne!(current.descriptor_signature, signature_before);
            let indep = current
                .as_slice()
                .iter()
                .find(|p| p.id == INDEPENDENT_ID)
                .unwrap();
            assert_eq!(indep.step_count, 0);
            break current;
        }
        assert!(Instant::now() < until, "SDK metadata did not refresh");
        thread::yield_now();
    };

    // Block 1 (before reconciliation): GAIN_ID point carries stale step_count 0
    // and must be skipped; INDEPENDENT_ID remains compatible and applies on schedule.
    let block1 = make_block(
        &instance,
        1,
        &[(0, GAIN_ID, 0.125), (0, INDEPENDENT_ID, 0.75)],
    );
    let reply1 = instance.exchange_armed_authored_on_worker(block1).unwrap();
    let scale1 = 0.5 + 1.0 * 0.125;
    let retained_gain = 0.75 * 4.0;
    let updated_indep = 0.75 * 4.0;
    let expected1 = (scale1 * retained_gain * updated_indep) as f32;
    for (in_frame, out_frame) in block1.pcm[..8].iter().zip(&reply1.pcm[..8]) {
        for channel in 0..2 {
            assert!((out_frame[channel] - in_frame[channel] * expected1).abs() < 1e-5);
        }
    }
    assert_eq!(instance.completed_blocks_on_control(), 2);

    // Explicit reconciliation on the running worker: stale step count 0 is refused,
    // new step count 3 arms cleanly while preserving the original base witness.
    let query = ParameterPageQuery {
        first: 0,
        revision: refreshed.revision,
        conversion: None,
    };
    let poll_extension = |instance: &mut Prepared| {
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            match instance
                .poll_authored_parameter_extension_on_worker()
                .unwrap()
            {
                Progress::Pending => {
                    assert!(Instant::now() < until, "extension timed out");
                    thread::yield_now();
                }
                terminal => break terminal,
            }
        }
    };
    instance
        .begin_authored_parameter_extension_on_worker(class, GAIN_ID, 0, query)
        .unwrap();
    assert!(matches!(poll_extension(&mut instance), Progress::Refused(_)));
    instance
        .begin_authored_parameter_extension_on_worker(class, GAIN_ID, 3, query)
        .unwrap();
    assert!(matches!(
        poll_extension(&mut instance),
        Progress::Armed {
            id: GAIN_ID,
            steps: 3,
            ..
        }
    ));

    // Block 2 (after reconciliation): freshly admitted points with step_count 3
    // apply alongside the compatible lane on the same original processor.
    let block2 = make_block(
        &instance,
        2,
        &[(0, GAIN_ID, 0.5), (0, INDEPENDENT_ID, 0.25)],
    );
    let reply2 = instance.exchange_armed_authored_on_worker(block2).unwrap();
    let scale2 = 0.5 + 2.0 * 0.125;
    let expected2 = (scale2 * (0.5 * 4.0) * (0.25 * 4.0)) as f32;
    for (in_frame, out_frame) in block2.pcm[..8].iter().zip(&reply2.pcm[..8]) {
        for channel in 0..2 {
            assert!((out_frame[channel] - in_frame[channel] * expected2).abs() < 1e-5);
        }
    }
    assert_eq!(instance.completed_blocks_on_control(), 3);
    assert!(instance.stop_and_reap_on_control().unwrap().status.success());
    assert_eq!(case.observation().unwrap()[10], 3);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn authored_quantum_partition_preserves_signed_pcm_after_pipeline_latency() {
    use crate::transport::{
        AuthoredParameterProgram, AuthoredSegment, Fault, ParameterPoint, Parameters,
        ProcessTiming, SegmentTiming, TimingChanges, channel,
    };
    use std::num::NonZeroU64;

    struct FixtureEnvelope;
    impl FixtureEnvelope {
        fn normalized(frame: u64) -> f64 {
            if frame < 8 {
                0.25 + frame as f64 / 16.0
            } else {
                0.75
            }
        }
    }
    impl AuthoredParameterProgram for FixtureEnvelope {
        fn quantum_program_key(&self) -> NonZeroU64 {
            NonZeroU64::MIN
        }

        fn render_quantum(
            &self,
            origins: &[Option<u64>],
            _: &TimingChanges,
            output: &mut Parameters,
        ) -> std::result::Result<(), Fault> {
            for (frame, &origin) in origins.iter().enumerate() {
                if let Some(origin) = origin {
                    output.push(ParameterPoint {
                        frame: frame as u16,
                        id: 0,
                        normalized: Self::normalized(origin),
                    })?;
                }
            }
            Ok(())
        }
    }

    let build = build();
    let origins = [
        Some(0),
        Some(1),
        Some(2),
        Some(3),
        Some(4),
        Some(5),
        Some(6),
        Some(7),
        None,
        None,
        None,
        None,
        Some(20),
        Some(21),
        Some(0),
        Some(1),
    ];
    for partitions in [[8, 8, 8, 8, 0], [3, 6, 8, 7, 8]] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build,
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(80),
        )
        .unwrap();
        let class = instance.configuration().identity.class;
        let metadata = instance
            .read_authored_parameter_metadata_on_control(class, &[0])
            .unwrap();
        let (_control, mut callback, mut worker) = channel(metadata.binding(), 8).unwrap();
        instance
            .arm_authored_parameter_metadata_on_control(metadata)
            .unwrap();
        let mut position = 0;
        let mut pcm = [[0.0; 2]; 32];
        for frames in partitions.into_iter().filter(|&frames| frames != 0) {
            callback.begin_physical_callback(frames).unwrap();
            let cut = frames / 2;
            for (offset, len) in [(0, cut), (cut, frames - cut)] {
                let origin = |index| origins[(position + offset + index) % origins.len()];
                callback
                    .stage_segment_with_authored_parameters(
                        offset,
                        &[[0.25, -0.125]; 8][..len],
                        &[],
                        &mut pcm[position + offset..position + offset + len],
                        SegmentTiming {
                            playing: None,
                            at: |index| {
                                Some(ProcessTiming {
                                    arrangement_frame: origin(index)? as i64,
                                    playing: true,
                                    arrangement_beat_raw: None,
                                    tempo_micro_bpm: None,
                                    meter: None,
                                    cycle_beats_raw: None,
                                })
                            },
                        },
                        AuthoredSegment {
                            program: &FixtureEnvelope,
                            origin: &origin,
                        },
                    )
                    .unwrap();
            }
            assert!(worker.receive_request().unwrap().is_none());
            callback.finish(true).unwrap();
            if let Some(request) = worker.receive_request().unwrap() {
                assert!(request.authored_program.is_some());
                worker
                    .complete(
                        instance
                            .exchange_armed_authored_on_worker(request.block)
                            .unwrap(),
                    )
                    .unwrap();
            }
            position += frames;
        }
        assert_eq!(position, pcm.len());
        assert!(pcm[..16].iter().all(|frame| *frame == [0.0; 2]));
        for (index, (&origin, actual)) in origins.iter().zip(&pcm[16..]).enumerate() {
            // Compensation had no origin for frames 8–11. The first SDK
            // slice holds the previous quantum's last value, even though a
            // new authored value arrives at offset four of the same request.
            let sdk_slice = if index < 8 {
                0
            } else if index < 12 {
                1
            } else {
                2
            };
            let gain = (FixtureEnvelope::normalized(origin.unwrap_or(7))
                * 4.0
                * (0.5 + sdk_slice as f64 * 0.125)) as f32;
            assert_eq!(*actual, [0.25 * gain, -0.125 * gain], "frame {index}");
        }
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn live_editor_detach_waits_for_real_gesture_without_stopping_pcm() {
    use crate::protocol::{ControllerRequest, PluginEditorState};
    let case = Case::new();
    let end = case.root.join("end");
    let end_for_child = end.clone();
    let setup = case.setup(147);
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        move |command| {
            setup(command);
            command.env("HEX_ORIGINAL_EDITOR_END_RELEASE", end_for_child);
        },
    )
    .unwrap();
    let child = instance.child_id_on_control();
    fs::write(case.release(), b"begin gesture").unwrap();
    let until = Instant::now() + Duration::from_millis(850);
    while case.observation().is_none_or(|trace| trace[0] != 25) {
        assert!(Instant::now() < until, "SDK gesture did not begin");
        thread::yield_now();
    }
    let query = |instance: &mut Prepared| {
        instance
            .begin_controller_request_on_worker(ControllerRequest::DetachEditorWhenIdle)
            .unwrap();
        loop {
            match instance.poll_parameter_page_on_worker().unwrap() {
                ParameterPageProgress::Pending => {}
                ParameterPageProgress::Editor(state) => return state,
                _ => panic!("unexpected guarded detach reply"),
            }
            assert!(Instant::now() < until, "guarded detach did not complete");
            thread::yield_now();
        }
    };
    assert_eq!(query(&mut instance), PluginEditorState::GestureActive);
    let input = request(instance.configuration(), 0);
    let output = instance.exchange_on_worker(input).unwrap();
    assert!(output.pcm[..8].iter().any(|frame| *frame != [0.0; 2]));
    assert_eq!(instance.child_id_on_control(), child);
    fs::write(end, b"end gesture").unwrap();
    loop {
        match query(&mut instance) {
            PluginEditorState::GestureActive => {}
            PluginEditorState::Closed => break,
            other => panic!("unexpected detach terminal: {other:?}"),
        }
        assert!(Instant::now() < until, "SDK gesture did not finish");
    }
    let input = request(instance.configuration(), 1);
    let output = instance.exchange_on_worker(input).unwrap();
    assert!(output.pcm[..8].iter().any(|frame| *frame != [0.0; 2]));
    assert_eq!(instance.child_id_on_control(), child);
    let mut edits = Vec::new();
    while edits.len() < 3 {
        edits.extend_from_slice(
            instance
                .poll_parameter_edits_on_worker()
                .unwrap()
                .as_slice(),
        );
        assert!(
            Instant::now() < until,
            "accepted editor receipts did not arrive"
        );
        thread::yield_now();
    }
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[0].kind, crate::protocol::ParameterEditKind::Begin);
    assert_eq!(edits[1].kind, crate::protocol::ParameterEditKind::Perform);
    assert_eq!(edits[2].kind, crate::protocol::ParameterEditKind::End);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn replacement_editor_commands_report_closed_and_unavailable_without_opening_windows() {
    use crate::protocol::{ControllerRequest, PluginEditorPosition, PluginEditorState};
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(0),
    )
    .unwrap();
    // Enter the native helper's closed-editor quiet interval before querying.
    thread::sleep(Duration::from_millis(60));
    for (request, expected) in [
        (
            ControllerRequest::EditorVisibility,
            PluginEditorState::Closed,
        ),
        (ControllerRequest::DetachEditor, PluginEditorState::Closed),
        (
            ControllerRequest::ReopenEditor(PluginEditorPosition::new(-204.25, 300.5)),
            PluginEditorState::Unavailable,
        ),
        (
            ControllerRequest::ReopenEditor(PluginEditorPosition::with_size(
                -204.25, 300.5, 540, 360,
            )),
            PluginEditorState::Unavailable,
        ),
    ] {
        instance
            .begin_controller_request_on_worker(request)
            .unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            match instance.poll_parameter_page_on_worker().unwrap() {
                ParameterPageProgress::Editor(state) => {
                    assert_eq!(state, expected);
                    break;
                }
                ParameterPageProgress::Pending => {}
                _ => panic!("expected exact editor state"),
            }
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
    }
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn editor_seal_preserves_burst_and_refuses_an_active_sdk_gesture() {
    use crate::protocol::{ControllerRequest, EditorSealState, ParameterEditKind};

    fn seal(instance: &mut Prepared) -> EditorSealState {
        instance
            .begin_controller_request_on_worker(ControllerRequest::SealEditorEdits)
            .unwrap();
        let until = Instant::now() + Duration::from_millis(750);
        loop {
            match instance.poll_parameter_page_on_worker().unwrap() {
                ParameterPageProgress::EditorSeal(result) => return result,
                ParameterPageProgress::Pending => {}
                other => panic!("unexpected editor seal terminal: {other:?}"),
            }
            assert!(
                Instant::now() < until,
                "original helper did not answer the seal"
            );
            thread::yield_now();
        }
    }
    fn frontier(instance: &mut Prepared) -> u64 {
        instance
            .begin_controller_request_on_worker(ControllerRequest::ReadEditorFrontier)
            .unwrap();
        let until = Instant::now() + Duration::from_millis(750);
        loop {
            match instance.poll_parameter_page_on_worker().unwrap() {
                ParameterPageProgress::EditorFrontier(result) => return result,
                ParameterPageProgress::Pending => {}
                other => panic!("unexpected editor admission terminal: {other:?}"),
            }
            assert!(
                Instant::now() < until,
                "original helper must report admission"
            );
            thread::yield_now();
        }
    }

    for (variant, count) in [(116, 14), (147, 3)] {
        let case = Case::new();
        let setup = case.setup_restore(variant);
        let end = case.root.join("end");
        let end_gate = end.clone();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            move |command| {
                setup(command);
                if variant == 147 {
                    command.env("HEX_ORIGINAL_EDITOR_END_RELEASE", end_gate);
                }
            },
        )
        .unwrap();
        let child = instance.child_id_on_control();
        assert_eq!(frontier(&mut instance), 0);
        fs::write(case.release(), b"emit actual SDK editor callbacks").unwrap();
        let until = Instant::now() + Duration::from_millis(750);
        while case.observation().is_none_or(|trace| trace[0] != 25) {
            assert!(
                Instant::now() < until,
                "actual editor callbacks must arrive"
            );
            thread::yield_now();
        }
        if variant == 147 {
            assert_eq!(frontier(&mut instance), 2);
            assert_eq!(seal(&mut instance), EditorSealState::NotSealed);
            fs::write(end, b"finish actual SDK gesture").unwrap();
            while seal(&mut instance) != EditorSealState::Sealed {
                assert!(
                    Instant::now() < until,
                    "completed SDK gesture must permit sealing"
                );
                thread::yield_now();
            }
        } else {
            assert_eq!(seal(&mut instance), EditorSealState::Sealed);
        }
        let admitted = frontier(&mut instance);
        assert_eq!(admitted, count as u64);
        let mut edits = Vec::new();
        while edits.len() < count {
            let batch = instance.service_idle_editor_edits_on_worker().unwrap();
            edits.extend_from_slice(batch.edits.as_slice());
            assert!(
                Instant::now() < until,
                "sealed source must drain accepted callbacks"
            );
            thread::yield_now();
        }
        assert_eq!(edits.len(), count);
        assert_eq!(frontier(&mut instance), admitted);
        for (index, edit) in edits.iter().enumerate() {
            assert_eq!(
                (edit.sequence, edit.gesture, edit.id),
                (index as u64 + 1, 1, 7)
            );
            let kind = if index == 0 {
                ParameterEditKind::Begin
            } else if index + 1 == count {
                ParameterEditKind::End
            } else {
                ParameterEditKind::Perform
            };
            assert_eq!(edit.kind, kind);
        }
        assert_eq!(instance.child_id_on_control(), child);
        assert_eq!(instance.completed_blocks_on_control(), 0);
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn temporary_editor_hold_preserves_accepted_input_and_live_pcm() {
    use crate::protocol::{ControllerRequest, EditorAdmissionState, ParameterEditKind};
    use std::num::NonZeroU64;

    fn observe(instance: &mut Prepared, request: ControllerRequest) -> ParameterPageProgress {
        instance
            .begin_controller_request_on_worker(request)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match instance.poll_parameter_page_on_worker().unwrap() {
                ParameterPageProgress::Pending => {}
                terminal => return terminal,
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
    }

    use EditorAdmissionState::{Held, Refused, Released};
    use ParameterPageProgress::{EditorAdmission, EditorFrontier};
    let token = NonZeroU64::new(11).unwrap();
    let newer = NonZeroU64::new(12).unwrap();
    let hold = ControllerRequest::HoldEditorAdmission(token);
    let release = ControllerRequest::ReleaseEditorAdmission(token);
    let frontier = ControllerRequest::ReadEditorFrontier;
    for variant in [116, 147] {
        let case = Case::new();
        let setup = case.setup_restore(variant);
        let end = case.root.join("end");
        let end_gate = end.clone();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            move |command| {
                setup(command);
                command.env("HEX_ORIGINAL_EDITOR_END_RELEASE", end_gate);
            },
        )
        .unwrap();
        let child = instance.child_id_on_control();
        if variant == 116 {
            assert_eq!(
                observe(&mut instance, hold),
                EditorAdmission(Held {
                    admitted_through: 0
                })
            );
            assert_eq!(
                observe(
                    &mut instance,
                    ControllerRequest::ReleaseEditorAdmission(newer)
                ),
                EditorAdmission(Refused),
            );
        }
        fs::write(case.release(), b"emit actual SDK edit").unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while case.observation().is_none_or(|trace| trace[0] != 25) {
            assert!(
                Instant::now() < deadline,
                "actual SDK callbacks did not run"
            );
            thread::yield_now();
        }
        if variant == 116 {
            assert_eq!(observe(&mut instance, frontier), EditorFrontier(0));
            assert!(
                instance
                    .service_idle_editor_edits_on_worker()
                    .unwrap()
                    .edits
                    .as_slice()
                    .is_empty()
            );
        } else {
            assert_eq!(observe(&mut instance, frontier), EditorFrontier(2));
            assert_eq!(observe(&mut instance, hold), EditorAdmission(Refused));
            fs::write(end, b"finish actual SDK gesture").unwrap();
            while observe(&mut instance, hold)
                != EditorAdmission(Held {
                    admitted_through: 3,
                })
            {
                assert!(
                    Instant::now() < deadline,
                    "the real End did not permit holding admission"
                );
            }
            let mut edits = Vec::new();
            while edits.len() < 3 {
                let page = instance.service_idle_editor_edits_on_worker().unwrap();
                edits.extend_from_slice(page.edits.as_slice());
                assert!(Instant::now() < deadline);
            }
            assert_eq!(
                edits.iter().map(|edit| edit.kind).collect::<Vec<_>>(),
                [
                    ParameterEditKind::Begin,
                    ParameterEditKind::Perform,
                    ParameterEditKind::End,
                ]
            );
        }
        let input = request(instance.configuration(), 0);
        instance.exchange_on_worker(input).unwrap();
        assert_eq!(instance.child_id_on_control(), child);
        assert_eq!(instance.completed_blocks_on_control(), 1);
        assert_eq!(observe(&mut instance, release), EditorAdmission(Released));
        assert_eq!(observe(&mut instance, hold), EditorAdmission(Refused));
        assert_eq!(
            observe(
                &mut instance,
                ControllerRequest::ReleaseEditorAdmission(newer)
            ),
            EditorAdmission(Refused)
        );
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn sealed_helper_must_not_resume_as_editable_source() {
    use crate::protocol::{ControllerRequest, EditorSealState};
    let case = Case::new();
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(116),
    )
    .unwrap();
    instance
        .begin_controller_request_on_worker(ControllerRequest::SealEditorEdits)
        .unwrap();
    let until = Instant::now() + Duration::from_millis(600);
    loop {
        match instance.poll_parameter_page_on_worker().unwrap() {
            ParameterPageProgress::EditorSeal(EditorSealState::Sealed) => break,
            ParameterPageProgress::Pending => {}
            other => panic!("seal terminal: {other:?}"),
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    let old = instance.configuration().binding;
    let stopped = instance.quiesce_on_control().unwrap();
    let mut failure = match stopped.resume_retained_on_control(
        Binding {
            epoch: old.epoch + 1,
            ..old
        },
        Some(options().presentation),
    ) {
        Err(failure) => failure,
        Ok(_) => panic!("sealed helper must not report a reusable epoch"),
    };
    assert!(matches!(failure.cause(), Error::Worker(16)));
    loop {
        match failure.poll_disposal_on_control().unwrap() {
            Some(PreparationDisposal::Reaped(retired)) => {
                assert!(!retired.status.success());
                assert!(retired.terminal.is_none());
                break;
            }
            Some(PreparationDisposal::NoInstance) => panic!("original child custody disappeared"),
            None => {}
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
}
