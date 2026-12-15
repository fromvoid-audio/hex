#![cfg(unix)]
use hex_device_abi::{BorrowedAbiPcm, BorrowedAbiResource, PackageModule};
use hex_lattice_contract::package_abi::*;
use std::process::Command;

#[test]
fn sdk_and_loader_agree_on_borrowed_resource_limit() {
    let dir = std::env::temp_dir().join(format!("hex-resources-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let source = dir.join("player.c");
    let path = dir.join("player.dylib");
    let fixture = format!(
        r#"
#include "resource_player_v1.c"
_Static_assert(HEX_PACKAGE_ABI_MAX_RESOURCES == {PACKAGE_ABI_MAX_RESOURCES}, "public resource limit");
"#
    );
    std::fs::write(&source, fixture).unwrap();
    assert!(
        Command::new("cc")
            .args([
                "-std=c11",
                "-shared",
                "-fPIC",
                "-I../hex-device-abi-qual/include",
                "-I../hex-device-abi-qual/fixtures"
            ])
            .arg(&source)
            .arg("-o")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let module = PackageModule::load(&path).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let mut instance = module.create_instance(48000).unwrap();
    let mut views = (1..=PACKAGE_ABI_MAX_RESOURCES + 1)
        .map(|slot| BorrowedAbiResource {
            meta: AbiResourceDescriptor {
                slot,
                asset_id: slot.into(),
                sample_rate: 48000,
                channel_layout: RESOURCE_LAYOUT_MONO,
                frame_count: 1,
                derivation_version: 1,
                ..AbiResourceDescriptor::empty()
            },
            pcm: BorrowedAbiPcm::Mono(&[0.5]),
        })
        .collect::<Vec<_>>();
    let mut output = [[1.; 2]];
    instance
        .process_with_resources(
            &[[0.; 2]],
            &mut output,
            &[],
            &[],
            &views[..PACKAGE_ABI_MAX_RESOURCES as usize],
        )
        .unwrap();
    // An individually malformed view would give InvalidRate. Excess count
    // must be rejected before visiting any descriptor or borrowing its PCM.
    views[0].meta.sample_rate = 0;
    output.fill([1.; 2]);
    assert_eq!(
        instance.process_with_resources(&[[0.; 2]], &mut output, &[], &[], &views),
        Err(AbiStatus::InvalidArg)
    );
    assert_eq!(output, [[0.; 2]]);
}
