//! Exercise an explicitly supplied macOS CLAP bundle under the installed host sandbox.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
use hex_clap_scan::user_folder::inspect_clap_bundle;
use std::path::PathBuf;

#[test]
#[ignore = "requires an explicit native helper directory and CLAP fixture"]
fn installed_clap_effect() {
    let path = PathBuf::from(std::env::var_os("HEX_TEST_CLAP_BUNDLE").unwrap());
    let identity = inspect_clap_bundle(&path).unwrap();
    use hex_clap_scan::persistent_macos::{PersistentClapSession, ProcessBlockRequest};
    let helper =
        PathBuf::from(std::env::var_os("HEX_TEST_CLAP_TOOLS").unwrap()).join("hex-clap-live");
    let descriptors = PersistentClapSession::discover_installed(&helper, &identity).unwrap();
    let effect = descriptors
        .iter()
        .find(|d| d.features.iter().any(|f| f == "audio-effect"))
        .unwrap();
    assert!(
        PersistentClapSession::open_installed(&helper, &identity, "org.hex.nonexistent").is_err()
    );
    let mut session =
        PersistentClapSession::open_installed(&helper, &identity, &effect.id).unwrap();
    let token = session.token();
    assert_eq!(session.query_ports(token).unwrap().plugin_id, effect.id);
    session.activate(token, 48000, 1, 128).unwrap();
    session.start_processing(token).unwrap();
    let out = session
        .process_block(
            token,
            ProcessBlockRequest {
                left: &[0.1; 128],
                right: &[0.2; 128],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!((out.left.len(), out.right.len()), (128, 128));
    assert!(out.left.iter().any(|s| *s != 0.0));
    assert!(out.left.iter().chain(&out.right).all(|s| s.is_finite()));
    session.stop_processing(token).unwrap();
    session.deactivate(token).unwrap();
    let saved = session.save_state(token).unwrap();
    assert!(!saved.bytes.is_empty());
    assert!(session.destroy_and_unload(token).unwrap().direct_reaped);
    let mut reopened =
        PersistentClapSession::open_installed(&helper, &identity, &effect.id).unwrap();
    let token = reopened.token();
    reopened.load_state(token, 0, &saved.bytes).unwrap();
    assert!(reopened.destroy_and_unload(token).unwrap().direct_reaped);
    let mut changed = identity.clone();
    changed.executable_sha256 = "0".repeat(64);
    assert!(PersistentClapSession::open_installed(&helper, &changed, &effect.id).is_err());
}

#[test]
#[ignore = "requires an installed macOS CLAP effect with an embedded cocoa editor"]
fn installed_editor_parent() {
    use hex_clap_scan::persistent_macos::PersistentClapSession;
    let path = PathBuf::from(std::env::var_os("HEX_TEST_CLAP_BUNDLE").unwrap());
    let helper =
        PathBuf::from(std::env::var_os("HEX_TEST_CLAP_TOOLS").unwrap()).join("hex-clap-live");
    let id = std::env::var("HEX_TEST_CLAP_ID").unwrap();
    let bundle = inspect_clap_bundle(&path).unwrap();
    let mut session = PersistentClapSession::open_installed(&helper, &bundle, &id).unwrap();
    for generation in 1..=2 {
        session.gui_create("cocoa", false).unwrap();
        session
            .gui_set_parent(std::num::NonZeroU64::new(generation).unwrap())
            .unwrap();
        session.gui_destroy().unwrap();
    }
    assert!(
        session
            .destroy_and_unload(session.token())
            .unwrap()
            .direct_reaped
    );
}
