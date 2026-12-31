//! Strict source cycles, musical periods and historical session migrations.
#[allow(dead_code)]
use crate::common;
use hex_project::{Command, Editor, SessionAudioLoop, SessionCellContent};
use hex_storage::{decode, encode, load_with_token, save_new};
use serde_json::{Value, json};
const OLD: &[u8] = include_bytes!("../fixtures/native-sources/schema47-console-one-shot.json");
fn fixture() -> Editor {
    Editor::new(decode(OLD).unwrap(), 16).unwrap()
}
#[test]
fn schema47_migrates_every_field_and_preserves_original_document_and_media() {
    let project = decode(OLD).unwrap();
    let mut current: Value = serde_json::from_slice(&encode(&project).unwrap()).unwrap();
    assert_eq!(current["version"], hex_storage::CURRENT_SCHEMA_VERSION);
    let rows = current
        .as_object_mut()
        .unwrap()
        .remove("session_audio_cycles")
        .unwrap();
    assert!(!rows.as_array().unwrap().is_empty());
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .all(|row| row["cycle"].is_null())
    );
    for source in current["native_sources"].as_array_mut().unwrap() {
        source.as_object_mut().unwrap().remove("receiver");
    }
    assert!(
        current
            .as_object_mut()
            .unwrap()
            .remove("device_automation")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    common::remove_empty_host_automation(&mut current);
    common::remove_empty_aliases(&mut current);
    current["version"] = 47.into();
    assert_eq!(
        current,
        serde_json::from_slice::<Value>(OLD).unwrap(),
        "every schema47 field must survive"
    );
    assert_eq!(decode(&encode(&project).unwrap()).unwrap(), project);
    let folder = crate::common::TempDir::new("hex-cycle-migration");
    let path = folder.join("old.hex");
    std::fs::write(&path, OLD).unwrap();
    let (loaded, _) = load_with_token(&path).unwrap();
    assert_eq!(loaded, project);
    assert_eq!(std::fs::read(&path).unwrap(), OLD);
}
#[test]
fn looping_audio_roundtrips_complete_state_and_history_without_losing_tail() {
    let mut editor = fixture();
    let clip = editor
        .project()
        .session_cells()
        .iter()
        .find_map(|cell| match cell.content() {
            SessionCellContent::Audio(c) => Some(c.id()),
            _ => None,
        })
        .unwrap();
    let original = editor.project().clone();
    let range = Some(SessionAudioLoop::new(17, 71).unwrap());
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetSessionAudioClipLoop {
                clip,
                loop_range: range,
            },
        ))
        .unwrap();
    let changed = editor.project().clone();
    let source = changed.session_audio_clip(clip).unwrap();
    assert_eq!(
        (
            source.source_start(),
            source.source_end(),
            source.loop_range()
        ),
        (5, 100, range)
    );
    assert_eq!(decode(&encode(&changed).unwrap()).unwrap(), changed);
    assert!(hex_storage::encode_schema22(&changed).is_err());
    assert!(editor.undo());
    assert_eq!(editor.project(), &original);
    assert!(editor.redo());
    assert_eq!(editor.project(), &changed);
    let path = crate::common::TempFile::new("hex-cycle-roundtrip", "hex");
    save_new(&path, &changed).unwrap();
    assert_eq!(load_with_token(&path).unwrap().0, changed);
}
#[test]
fn current_cycle_inventory_is_mandatory_ordered_complete_and_bounded_by_source() {
    let valid: Value = serde_json::from_slice(&encode(fixture().project()).unwrap()).unwrap();
    for mutation in 0..9 {
        let mut value = valid.clone();
        match mutation {
            0 => {
                value
                    .as_object_mut()
                    .unwrap()
                    .remove("session_audio_cycles");
            }
            1 => value["session_audio_cycles"] = json!([]),
            2 => value["session_audio_cycles"][0]["clip"] = json!(999999),
            3 => {
                value["session_audio_cycles"][0]["cycle"] = json!({"start_frame":17,"end_frame":17})
            }
            4 => {
                value["session_audio_cycles"][0]["cycle"] =
                    json!({"start_frame":17,"end_frame":101})
            }
            5 => value["session_audio_cycles"][0]["cycle"] = json!({"start_frame":0,"end_frame":5}),
            6 => {
                value["session_audio_cycles"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("cycle");
            }
            7 => value["session_audio_cycles"][0]["extra"] = json!(0),
            8 => {
                let row = value["session_audio_cycles"][0].clone();
                value["session_audio_cycles"]
                    .as_array_mut()
                    .unwrap()
                    .push(row);
            }
            _ => panic!("case"),
        }
        assert!(
            decode(&serde_json::to_vec(&value).unwrap()).is_err(),
            "mutation {mutation}"
        );
    }
    let raw = String::from_utf8(encode(fixture().project()).unwrap()).unwrap();
    let duplicate = raw.replacen(
        "\"session_audio_cycles\":",
        "\"session_audio_cycles\":[],\"session_audio_cycles\":",
        1,
    );
    assert!(decode(duplicate.as_bytes()).is_err());
}

const OLD48: &[u8] =
    include_bytes!("../fixtures/native-sources/schema48-console-loop-677a00f4.json");

#[test]
fn authentic_schema48_migrates_complete_loop_and_singleton_source_without_rewriting_bytes() {
    let old: Value = serde_json::from_slice(OLD48).unwrap();
    assert_eq!(old["version"], 48);
    assert_eq!(
        old["session_audio_cycles"][0]["cycle"],
        json!({"start_frame":17,"end_frame":71})
    );
    let project = decode(OLD48).unwrap();
    let source = &project.native_sources()[0];
    let contributor = project
        .tracks()
        .iter()
        .find(|track| track.source_id() == Some(source.id()))
        .unwrap();
    assert_eq!(source.receiver(), Some(contributor.id()));
    assert_eq!(project.source_contributors(source.id()).count(), 1);
    let mut current: Value = serde_json::from_slice(&encode(&project).unwrap()).unwrap();
    assert_eq!(current["version"], hex_storage::CURRENT_SCHEMA_VERSION);
    for source in current["native_sources"].as_array_mut().unwrap() {
        source.as_object_mut().unwrap().remove("receiver");
    }
    assert!(
        current
            .as_object_mut()
            .unwrap()
            .remove("device_automation")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    common::remove_empty_host_automation(&mut current);
    common::remove_empty_aliases(&mut current);
    current["version"] = 48.into();
    assert_eq!(
        current, old,
        "every historical field, including cycles, must survive"
    );
    assert_eq!(decode(&encode(&project).unwrap()).unwrap(), project);

    let folder = crate::common::TempDir::new("hex-schema48-cycle-migration");
    std::fs::create_dir_all(folder.join("Media")).unwrap();
    let path = folder.join("old.hex");
    let media = folder.join("Media/metadata-only.wav");
    std::fs::write(&path, OLD48).unwrap();
    std::fs::write(&media, b"original media sentinel").unwrap();
    let (loaded, token) = load_with_token(&path).unwrap();
    assert_eq!(loaded, project);
    assert!(token.requires_format_upgrade());
    assert!(token.requires_save_confirmation(&loaded).unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), OLD48);
    assert_eq!(std::fs::read(&media).unwrap(), b"original media sentinel");
    let reopened = folder.join("new49.hex");
    save_new(&reopened, &loaded).unwrap();
    assert_eq!(load_with_token(&reopened).unwrap().0, project);
    assert_eq!(std::fs::read(&path).unwrap(), OLD48);
    drop(folder);

    let mut receiver_forgery = old.clone();
    receiver_forgery["native_sources"][0]["receiver"] = Value::Null;
    assert!(decode(&serde_json::to_vec(&receiver_forgery).unwrap()).is_err());
    let mut shared_forgery = old;
    shared_forgery["track_source_bindings"][2]["source"] =
        shared_forgery["native_sources"][0]["id"].clone();
    shared_forgery["track_source_bindings"][2]["instrument_position"] = 0.into();
    assert!(
        decode(&serde_json::to_vec(&shared_forgery).unwrap()).is_err(),
        "schema48 remains singleton-only"
    );
}

#[test]
fn schema49_shared_source_receiver_and_console_cycle_roundtrip_together_with_history() {
    let mut editor = Editor::new(decode(OLD48).unwrap(), 16).unwrap();
    let source = editor.project().native_sources()[0].id();
    let original_receiver = editor.project().native_source(source).unwrap().receiver();
    let contributor = editor.project().tracks()[2].id();
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: contributor,
                source: Some(source),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::SetNativeSourceReceiver {
                source,
                track: Some(contributor),
            },
        ))
        .unwrap();
    let shared = editor.project().clone();
    assert_eq!(shared.source_contributors(source).count(), 2);
    let bytes = encode(&shared).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["version"], hex_storage::CURRENT_SCHEMA_VERSION);
    assert_eq!(value["native_sources"][0]["receiver"], contributor.value());
    assert_eq!(
        value["session_audio_cycles"][0]["cycle"],
        json!({"start_frame":17,"end_frame":71})
    );
    assert_eq!(decode(&bytes).unwrap(), shared);
    assert!(editor.undo());
    assert_eq!(
        editor.project().native_source(source).unwrap().receiver(),
        original_receiver
    );
    assert!(editor.redo());
    assert_eq!(editor.project(), &shared);

    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::SetNativeSourceReceiver {
                source,
                track: None,
            },
        ))
        .unwrap();
    let unassigned = editor.project().clone();
    let bytes = encode(&unassigned).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(value["native_sources"][0]["receiver"].is_null());
    assert_eq!(unassigned.source_contributors(source).count(), 2);
    assert_eq!(decode(&bytes).unwrap(), unassigned);
}

#[test]
fn schema49_receiver_is_mandatory_and_must_be_a_contributor_alongside_strict_cycles() {
    let valid: Value = serde_json::from_slice(&encode(&decode(OLD48).unwrap()).unwrap()).unwrap();
    for mutation in 0..5 {
        let mut value = valid.clone();
        match mutation {
            0 => {
                value["native_sources"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("receiver");
            }
            1 => value["native_sources"][0]["receiver"] = 999999.into(),
            2 => value["native_sources"][0]["receiver"] = value["tracks"][0]["id"].clone(),
            3 => value["native_sources"][0]["receiver"] = json!("7"),
            4 => value["version"] = 48.into(),
            _ => panic!("case"),
        }
        assert!(
            decode(&serde_json::to_vec(&value).unwrap()).is_err(),
            "mutation {mutation}"
        );
    }
    let raw = String::from_utf8(encode(&decode(OLD48).unwrap()).unwrap()).unwrap();
    let duplicate = raw.replacen("\"receiver\":", "\"receiver\":null,\"receiver\":", 1);
    assert!(decode(duplicate.as_bytes()).is_err());
}

#[test]
fn an_explicit_console_cycle_period_survives_without_changing_the_source_window() {
    use hex_project::{ClipFlavor, Project, SessionCellContentSnapshot};
    let mut snapshot = decode(OLD).unwrap().snapshot();
    let SessionCellContentSnapshot::Audio(clip) = &mut snapshot.session.cells[0].content else {
        panic!("expected an audio cell")
    };
    clip.flavor = ClipFlavor::Rgb([7, 136, 255]);
    clip.loop_range = Some(SessionAudioLoop::new(clip.source_start, clip.source_end).unwrap());
    // Start from a legacy manifest with an ordinary fixed-frame cycle.
    let old = Project::from_snapshot(snapshot).unwrap();
    let bytes = encode(&old).unwrap();
    let mut wire: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(wire["version"].as_u64().unwrap() < 200);
    assert_eq!(decode(&bytes).unwrap(), old);
    let at = "/project/session/cells/0/content/loop_range";
    let range = wire.pointer_mut(at).unwrap();
    assert_eq!(range, &json!({"start":5, "end":100}));
    let duration = hex_project::BeatTime::from_ratio(4, 3).unwrap();
    range["period_raw"] = duration.raw().into();
    wire["version"] = json!(200);
    let caps = wire["capabilities"].as_array_mut().unwrap();
    caps.push(json!("console_audio_periods"));
    caps.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    let saved = serde_json::to_vec(&wire).unwrap();
    let restored = decode(&saved).expect("a declared positive musical cycle should open");
    assert_ne!(restored, old);
    assert_eq!(
        serde_json::from_slice::<Value>(&encode(&restored).unwrap()).unwrap(),
        wire
    );
    for value in [json!(0), json!(-1), json!(null), json!("4/3"), json!([])] {
        let mut bad = wire.clone();
        bad.pointer_mut(at).unwrap()["period_raw"] = value;
        assert!(decode(&serde_json::to_vec(&bad).unwrap()).is_err());
    }
    let mut downgraded = wire.clone();
    downgraded["version"] = json!(199);
    assert!(decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
    downgraded["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "console_audio_periods");
    assert!(decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
    downgraded["version"] = json!(200);
    assert!(decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
    let mut no_period = wire.clone();
    no_period
        .pointer_mut(at)
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("period_raw");
    assert!(decode(&serde_json::to_vec(&no_period).unwrap()).is_err());
}

#[test]
fn recorded_period_survives_history_rate_changes_and_save_as_with_absent_media() {
    use hex_project::{BeatTime, ClipCommand};
    let mut editor = fixture();
    let original = editor.project().clone();
    let SessionCellContent::Audio(audio) = original.session_cells()[0].content() else {
        panic!("expected an audio cell")
    };
    let clip = audio.id();
    let cycle = SessionAudioLoop::new(5, 100).unwrap();
    assert!(cycle.with_period(BeatTime::ZERO).is_err());
    let dir = crate::common::TempDir::new("hex-musical-cycle");
    let path = dir.join("old.hex");
    std::fs::write(&path, OLD).unwrap();
    let (_, token) = load_with_token(&path).unwrap();
    for (n, d) in [(7, 2), (4, 3)] {
        let period = BeatTime::from_ratio(n, d).unwrap();
        let range = cycle.with_period(period).unwrap();
        editor
            .execute(
                ClipCommand::SetSessionAudioClipLoop {
                    clip,
                    loop_range: Some(range),
                }
                .into(),
            )
            .unwrap();
        let state = editor.project().clone();
        assert_eq!(
            state.session_audio_clip(clip).unwrap().loop_range(),
            Some(range)
        );
        assert_eq!(hex_storage::schema_version_for(&state), 200);
        assert!(token.requires_save_confirmation(&state).unwrap());
        assert!(hex_storage::encode_schema22(&state).is_err());
        let target = dir.join(format!("take-{n}.hex"));
        save_new(&target, &state).unwrap();
        assert_eq!(load_with_token(&target).unwrap().0, state);
        assert_eq!(std::fs::read(&path).unwrap(), OLD);
        let converted = state.at_sample_rate(96_000).unwrap();
        assert_eq!(
            converted.session_audio_clip(clip).unwrap().loop_range(),
            Some(
                SessionAudioLoop::new(10, 200)
                    .unwrap()
                    .with_period(period)
                    .unwrap()
            )
        );
        assert!(editor.undo());
        assert_eq!(editor.project(), &original);
        assert!(editor.redo());
        assert_eq!(editor.project(), &state);
        assert!(editor.undo());
    }
}
