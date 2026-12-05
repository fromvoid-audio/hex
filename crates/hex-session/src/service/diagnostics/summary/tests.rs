//! Unit tests for privacy-safe command, request, and gesture projections.

use super::{command::command, request::request};
use crate::service::Request;
use hex_project::Command;

mod default_tests {
    use super::*;

    #[test]
    fn retained_source_rename_redacts_the_name() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
        let hex_project::Created::NativeSource(source) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::CreateNativeSource {
                    name: "source".into(),
                    devices: vec![hex_project::default_instrument_state().unwrap()],
                    instrument_index: 0,
                },
            ))
            .unwrap()
        else {
            panic!("source")
        };
        let description = request(&Request::RenameRetainedSource {
            project_generation: 0,
            revision: 1,
            source,
            name: "private source name".into(),
        });
        assert_eq!(description.name, "rename_retained_source");
        assert!(description.details.text.contains("name_redacted_bytes=19"));
        assert!(!description.details.text.contains("private source name"));
        let description = request(&Request::CreateRetainedNativeSource {
            project_generation: 0,
            revision: 1,
            type_id: Box::new(hex_project::default_instrument_state().unwrap().type_id()),
            name: "private source name".into(),
        });
        assert_eq!(description.name, "create_retained_native_source");
        assert!(description.details.text.contains("name_redacted_bytes=19"));
        assert!(!description.details.text.contains("private source name"));
    }

    #[test]
    fn source_reorder_projection_keeps_source_device_and_anchor_identities() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
        let hex_project::Created::NativeSource(source) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::CreateNativeSource {
                    name: "source".into(),
                    devices: vec![hex_project::default_instrument_state().unwrap(); 2],
                    instrument_index: 0,
                },
            ))
            .unwrap()
        else {
            panic!("source")
        };
        let devices: Vec<_> = editor
            .project()
            .native_source(source)
            .unwrap()
            .devices()
            .map(hex_project::Device::id)
            .collect();
        let description = command(&Command::from(
            hex_project::DeviceCommand::MoveNativeSourceDevice {
                source,
                device: devices[0],
                before: Some(devices[1]),
            },
        ));
        assert_eq!(description.name, "move_native_source_device");
        assert!(
            description
                .details
                .text
                .contains(&format!("source={}", source.value()))
        );
        assert!(
            description
                .details
                .text
                .contains(&format!("device={}", devices[0].value()))
        );
        assert!(
            description
                .details
                .text
                .contains(&format!("before=Some({})", devices[1].value()))
        );
    }

    #[test]
    fn initialized_device_projection_preserves_kind_without_names_or_bank_payloads() {
        let secret = "秘密の音🎵";
        let type_id = hex_lattice_contract::DeviceTypeId::from_static("test.device");
        let state =
            hex_lattice_contract::NativeDeviceState::new(type_id, 1, secret.as_bytes().to_vec())
                .unwrap();
        let initialization = hex_project::DeviceInitialization::new(
            Command::from(hex_project::TrackCommand::InsertDefaultTrackWithDevice {
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: state.clone(),
                device_name: secret.into(),
            }),
            Some(hex_project::DeviceComparison::new(
                hex_project::DeviceVariant::B,
                state,
            )),
        )
        .unwrap();
        let description = command(&Command::from(
            hex_project::DeviceCommand::InitializeDevice(Box::new(initialization)),
        ));
        assert_eq!(description.name, "initialize_device");
        let details = description.details.text;
        assert!(details.contains("creation=insert_default_track_with_device"));
        assert!(details.contains("comparison_present=true"));
        assert!(details.contains("state_payload_bytes="));
        assert!(!details.contains(secret));
        assert!(!details.contains("秘密"));
    }

    #[test]
    fn device_default_projection_redacts_the_configured_data_folder() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "fixture".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let class = hex_engine::NativeDeviceClass::Effect;
        let type_id = hex_lattice_contract::DeviceTypeId::from_static("hex.utility");
        let state = hex_engine::default_native_device_state_for_class(class, type_id).unwrap();
        let hex_project::Created::Device(device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap()
        else {
            panic!("device");
        };
        let root = std::path::PathBuf::from("/private/秘密の既定🎵");
        let description = request(&Request::SaveDeviceDefault {
            owner: crate::service::preset::Owner {
                project_generation: 3,
                revision: 7,
                device,
                class,
                type_id,
            },
            root: root.clone(),
        });
        assert_eq!(description.name, "save_device_default");
        let details = description.details.text;
        assert!(details.contains(&format!("root_redacted_bytes={}", root.as_os_str().len())));
        assert!(!details.contains("秘密"));
        assert!(!details.contains("/private/"));
    }
}

mod append_tests {
    use super::*;

    #[test]
    fn absolute_placement_gap_names_are_redacted() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
        let hex_project::Created::ArrangementSection(section) = editor
            .execute(Command::from(
                hex_project::SectionCommand::AddArrangementSection {
                    name: "source".into(),
                    color: hex_project::ElementColor::Blue,
                    start: hex_project::BeatTime::ZERO,
                    end: hex_project::BeatTime::from_quarters(4).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("source");
        };
        let start = hex_project::BeatTime::from_quarters(8).unwrap();
        for (edit, name) in [
            (
                Command::from(hex_project::SectionCommand::AppendArrangementSectionCopy {
                    section,
                    start,
                    gap_name: "private secret gap".into(),
                    gap_color: hex_project::ElementColor::Rose,
                }),
                "append_arrangement_section_copy",
            ),
            (
                Command::from(
                    hex_project::SectionCommand::MoveArrangementSectionBeyondEnd {
                        section,
                        start,
                        gap_name: "private secret gap".into(),
                        gap_color: hex_project::ElementColor::Rose,
                    },
                ),
                "move_arrangement_section_beyond_end",
            ),
        ] {
            let description = command(&edit);
            assert_eq!(description.name, name);
            assert!(
                description
                    .details
                    .text
                    .contains("gap_name_redacted_bytes=")
            );
            assert!(!description.details.text.contains("private secret"));
        }
    }
}
