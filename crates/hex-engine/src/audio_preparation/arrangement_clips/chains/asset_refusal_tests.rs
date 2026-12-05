use super::*;
use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};
use hex_project::{Command, Created, Editor, Project};

#[test]
fn closed_utility_paths_refuse_asset_metadata_before_constructor_or_migration() {
    for bypassed in [false, true] {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "audio".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::default_instrument_state()
                        .expect("fixture instrument state"),
                },
            ))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track },
            ))
            .unwrap();
        let Created::Asset(asset) = editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: "Original.WAV".into(),
                sample_rate: 48000,
                frames: 8,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let state = hex_devices::utility::UTILITY_DEFINITION
            .default_state()
            .unwrap()
            .with_asset_references(vec![DeviceAssetReference {
                slot: DeviceAssetSlot::new(1).unwrap(),
                asset: DeviceAssetKey::new(asset.value()).unwrap(),
            }])
            .unwrap();
        let Created::Device(device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap()
        else {
            panic!("device")
        };
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device,
                bypassed,
            }))
            .unwrap();
        assert_eq!(
            crate::audio_preparation::validate_constructor_project(editor.project()),
            Err(AudioStorageError::UnsupportedGraph)
        );
        let mut custody = ChainCustody::default();
        assert!(matches!(
            custody.prepare(
                editor.project().track(track).unwrap().devices(),
                track,
                48000
            ),
            Err(AudioStorageError::UnsupportedGraph)
        ));
        assert!(custody.entries.is_empty());
    }
}
