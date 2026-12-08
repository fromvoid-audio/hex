//! Caller-selected local factory-discovery helper provenance, checked before
//! every scanner spawn. This receipt is a trust root supplied by the caller,
//! not an attestation.
use super::{
    identity::{MAX_PATH_BYTES, read_file, relative_file},
    macho::{self, Image, Role},
};
use crate::{MAX_BINARY, PUBLIC_SDK, SDK, hash};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const APP: &str = "hex-vst3-host.app";
const HELPER: &str = "hex-vst3-host.app/Contents/MacOS/hex-vst3-factory-scan";

mod inventory;
use inventory::{MAX_MEMBERS, inventory};

const NATIVE_SOURCE_INPUTS: &[(&str, &[u8])] = &[
    (
        "macos_bootstrap.py",
        include_bytes!("../../native/macos_bootstrap.py"),
    ),
    (
        "macos_helper.mm",
        include_bytes!("../../native/macos_helper.mm"),
    ),
    (
        "macos_fixture.cpp",
        include_bytes!("../../native/macos_fixture.cpp"),
    ),
    ("build.py", include_bytes!("../../native/build.py")),
    (
        "macos_scan.mm",
        include_bytes!("../../native/macos_scan.mm"),
    ),
    (
        "macos_scan_wire.hpp",
        include_bytes!("../../native/macos_scan_wire.hpp"),
    ),
    (
        "macos_factory_fixture.cpp",
        include_bytes!("../../native/macos_factory_fixture.cpp"),
    ),
    (
        "launch_ignored.cpp",
        include_bytes!("../../native/launch_ignored.cpp"),
    ),
    (
        "macos_instance.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_instance.hpp"),
    ),
    (
        "macos_lifecycle_fixture.cpp",
        include_bytes!("../../native/macos_lifecycle_fixture.cpp"),
    ),
    (
        "macos_lifecycle_case.hpp",
        include_bytes!("../../native/macos_lifecycle_case.hpp"),
    ),
    (
        "macos_host_messages.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_host_messages.hpp"),
    ),
    (
        "macos_host.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_host.hpp"),
    ),
    (
        "macos_parameters.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_parameters.hpp"),
    ),
    (
        "macos_editor_touch.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_editor_touch.hpp"),
    ),
    (
        "macos_parameter_page.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_parameter_page.hpp"),
    ),
    (
        "macos_host_case.hpp",
        include_bytes!("../../native/macos_host_case.hpp"),
    ),
    (
        "macos_stream_case.hpp",
        include_bytes!("../../native/macos_stream_case.hpp"),
    ),
    (
        "macos_processing.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_processing.hpp"),
    ),
    (
        "macos_processing_fixture.cpp",
        include_bytes!("../../native/macos_processing_fixture.cpp"),
    ),
    (
        "macos_processing_case.hpp",
        include_bytes!("../../native/macos_processing_case.hpp"),
    ),
    (
        "macos_bundle.hpp",
        include_bytes!("../../native/macos_bundle.hpp"),
    ),
    (
        "macos_state_stream.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_state_stream.hpp"),
    ),
    (
        "macos_instance_shm.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_instance_shm.hpp"),
    ),
    (
        "macos_instance_wire.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_instance_wire.hpp"),
    ),
    (
        "macos_input_notes.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_input_notes.hpp"),
    ),
    (
        "macos_editor.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_editor.hpp"),
    ),
    (
        "macos_editor_position.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_editor_position.hpp"),
    ),
    (
        "macos_instance_worker.mm",
        include_bytes!("../../../hex-plugin-worker/native/macos_instance_worker.mm"),
    ),
    (
        "macos_slice_clock_observation.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_slice_clock_observation.hpp"),
    ),
    (
        "macos_worker_runtime.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_worker_runtime.hpp"),
    ),
    (
        "macos_worker_state.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_worker_state.hpp"),
    ),
    (
        "macos_worker_edits.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_worker_edits.hpp"),
    ),
    (
        "macos_worker_pcm.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_worker_pcm.hpp"),
    ),
    (
        "macos_worker_audio_lane.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_worker_audio_lane.hpp"),
    ),
    (
        "macos_worker_main_lane.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_worker_main_lane.hpp"),
    ),
    (
        "macos_editor_frame.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_editor_frame.hpp"),
    ),
    (
        "macos_instance_wire_framing.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_instance_wire_framing.hpp"),
    ),
    (
        "macos_host_types.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_host_types.hpp"),
    ),
    (
        "macos_host_dispatch.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_host_dispatch.hpp"),
    ),
    (
        "macos_instance_lifecycle.hpp",
        include_bytes!("../../../hex-plugin-worker/native/macos_instance_lifecycle.hpp"),
    ),
];

fn native_source() -> String {
    let mut h = Sha256::new();
    for (name, bytes) in NATIVE_SOURCE_INPUTS {
        h.update(name.as_bytes());
        h.update([0]);
        h.update(bytes);
        h.update([0]);
    }
    h.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn validate_packaged_profile(data: &serde_json::Value) -> Result<(), String> {
    let observation = data["build_commands"].as_array().is_some_and(|commands| {
        commands
            .iter()
            .filter_map(serde_json::Value::as_array)
            .flatten()
            .any(|argument| {
                argument.as_str().is_some_and(|value| {
                    value.starts_with("-DHEX_ORIGINAL_SLICE_CLOCK_OBSERVATION")
                })
            })
    });
    if !data["package_layout"].is_null() && observation {
        return Err("diagnostic slice clock helper cannot be packaged".into());
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Build {
    pub helper: PathBuf,
    pub helper_sha256: String,
    pub receipt_sha256: String,
    path: PathBuf,
    root: PathBuf,
    files: BTreeMap<String, String>,
}

impl Build {
    pub fn inspect(path: &Path) -> Result<Self, String> {
        let raw = read_file(path, MAX_BINARY)?;
        let data: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|_| "invalid helper build receipt")?;
        let pins = data
            .get("sdk_pins")
            .and_then(serde_json::Value::as_object)
            .ok_or("SDK pins missing")?;
        let expected = [
            ("sdk", SDK),
            ("public.sdk", PUBLIC_SDK),
            ("base", "fcf9da0bd27a16f7f03773a3a39822f28f5c8477"),
            ("cmake", "054c9143cbb8d47fc4694e473f2ee3b4d951a8f5"),
            ("pluginterfaces", "4f547e8e102b47de4a8b8aaf343c73b700786372"),
        ];
        validate_packaged_profile(&data)?;
        let valid_scope = data["scope"] == "native-macos-factory-discovery"
            || data["scope"] == "original-macos-bootstrap";
        let valid_helper =
            data["factory_scan_helper"] == HELPER && data["instance_helper"].is_null();
        if data["version"] != 1
            || !valid_scope
            || data["platform"] != "darwin-arm64"
            || data["source_sha256"] != native_source()
            || !valid_helper
            || pins.len() != expected.len()
            || expected
                .iter()
                .any(|(name, value)| pins.get(*name).and_then(|v| v.as_str()) != Some(*value))
        {
            return Err("unsupported, changed or stale Mac helper build".into());
        }
        let declared = data["bundle_files"]
            .as_object()
            .ok_or("helper inventory missing")?;
        if declared.is_empty() || declared.len() > MAX_MEMBERS {
            return Err("helper inventory bound".into());
        }
        let mut files = BTreeMap::new();
        for (name, value) in declared {
            let digest = value.as_str().ok_or("helper file digest missing")?;
            if name.len() > MAX_PATH_BYTES
                || digest.len() != 64
                || !digest
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            {
                return Err("helper inventory entry refused".into());
            }
            files.insert(name.clone(), digest.to_owned());
        }
        if data["scope"] == "native-macos-factory-discovery" {
            let allowed = [
                format!("{APP}/Contents/Info.plist"),
                HELPER.to_owned(),
                format!("{APP}/Contents/Resources/sdk-notices.json"),
                format!("{APP}/Contents/_CodeSignature/CodeResources"),
            ];
            if files.len() != allowed.len()
                || allowed.iter().any(|key| !files.contains_key(key))
                || data["factory_fixtures"] != serde_json::json!([])
                || !data["factory_scan_fault_helper"].is_null()
            {
                return Err("minimal helper package contains unexpected or fault assets".into());
            }
        }
        let path = path
            .canonicalize()
            .map_err(|_| "helper receipt path failed")?;
        let parent = path.parent().ok_or("helper root missing")?;
        let root = if data["package_layout"].is_null() {
            parent.to_path_buf()
        } else if data["package_layout"] == "hex-app-discovery-v1"
            && data["scope"] == "native-macos-factory-discovery"
            && path.file_name().and_then(|v| v.to_str()) == Some("vst3-discovery.json")
            && parent.file_name().and_then(|v| v.to_str()) == Some("Resources")
            && parent
                .parent()
                .and_then(Path::file_name)
                .and_then(|v| v.to_str())
                == Some("Contents")
        {
            parent
                .parent()
                .ok_or("app contents missing")?
                .join("Helpers")
        } else {
            return Err("unknown helper package layout".into());
        };
        if inventory(&root, APP)? != files {
            return Err("helper bundle content changed".into());
        }
        let helper = relative_file(&root, HELPER)?;
        let bytes = read_file(&helper, MAX_BINARY)?;
        if macho::inspect(&bytes, Role::Helper)? != Image::ThinArm64 {
            return Err("pinned native thin-arm64 helper required".into());
        }
        Ok(Self {
            helper,
            helper_sha256: hash(&bytes),
            receipt_sha256: hash(&raw),
            path,
            root,
            files,
        })
    }

    pub fn unchanged(&self) -> Result<(), String> {
        let receipt = {
            let bytes = read_file(&self.path, MAX_BINARY)?;
            hash(&bytes)
        };
        if receipt != self.receipt_sha256 {
            return Err("helper or build receipt changed during operation".into());
        }
        if inventory(&self.root, APP)? != self.files {
            return Err("helper or build receipt changed during operation".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::NATIVE_SOURCE_INPUTS;

    #[test]
    fn native_source_inputs_match_plugin_worker_inventory_exactly() {
        let worker_src = include_str!("../../../hex-plugin-worker/src/macos/build_identity.rs");
        let start = worker_src
            .find("const NATIVE_SOURCE_INPUTS")
            .expect("worker NATIVE_SOURCE_INPUTS");
        let body = &worker_src[start..];
        let end = body.find("];").expect("worker NATIVE_SOURCE_INPUTS end");
        let worker_names: Vec<&str> = body[..end]
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                let quoted = trimmed.strip_prefix('"')?;
                let (name, rest) = quoted.split_once("\",")?;
                if rest.is_empty() && !name.contains('/') {
                    Some(name)
                } else {
                    None
                }
            })
            .collect();
        let scan_names: Vec<&str> = NATIVE_SOURCE_INPUTS.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            scan_names, worker_names,
            "hex-plugin-scan and hex-plugin-worker NATIVE_SOURCE_INPUTS must stay aligned"
        );
    }
}
