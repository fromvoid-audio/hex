use hex_project::{
    ClipCommand, Command, ConsolePad, ConsolePadAction, ConsolePadControl, Editor, Project,
};
use hex_storage::{decode, encode};
use serde_json::{Value, json};

#[test]
fn recording_pads_require_their_capability_and_survive_history() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mapping = ConsolePad {
        port: 7,
        port_name: "pads".into(),
        channel: 9,
        control: ConsolePadControl::Note(36),
        action: ConsolePadAction::LaunchSelected,
    };
    editor
        .execute(Command::from(ClipCommand::SetConsolePad(mapping)))
        .unwrap();
    let mut wire: Value = serde_json::from_slice(&encode(editor.project()).unwrap()).unwrap();
    assert_eq!(wire["version"], 185);
    assert_eq!(
        decode(&serde_json::to_vec(&wire).unwrap()).unwrap(),
        *editor.project()
    );
    wire["version"] = json!(201);
    let caps = wire["capabilities"].as_array_mut().unwrap();
    caps.push(json!("console_recording_pads"));
    caps.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    for action in ["record_selected", "stop_selected", "cancel_selected"] {
        wire["project"]["console_pads"][0]["action"] = json!(action);
        let reopened =
            decode(&serde_json::to_vec(&wire).unwrap()).expect("open a declared recording pad");
        assert_eq!(
            serde_json::from_slice::<Value>(&encode(&reopened).unwrap()).unwrap(),
            wire
        );
        let pad = reopened.console_pads()[0].clone();
        editor
            .execute(Command::from(ClipCommand::SetConsolePad(pad)))
            .unwrap();
        assert_eq!(editor.project(), &reopened);
        assert!(editor.undo());
        assert_eq!(
            editor.project().console_pads()[0].action,
            ConsolePadAction::LaunchSelected
        );
        assert!(editor.redo());
        assert_eq!(editor.project(), &reopened);
        assert!(editor.undo());

        let mut bad = wire.clone();
        bad["capabilities"]
            .as_array_mut()
            .unwrap()
            .retain(|v| v != "console_recording_pads");
        assert!(decode(&serde_json::to_vec(&bad).unwrap()).is_err());
        bad["version"] = json!(200);
        assert!(decode(&serde_json::to_vec(&bad).unwrap()).is_err());
    }
    wire["project"]["console_pads"][0]["action"] = json!("unknown");
    assert!(decode(&serde_json::to_vec(&wire).unwrap()).is_err());
}
