//! # Purpose
//! Own controlled native VST3 plugin-discovery records, offline scan protocols,
//! and factory-scan helper provenance (`Build`, `Package`, `macos_owner`).
//!
//! # Dependencies
//! Uses `hex-scan-supervisor` for shared static Mach-O/bundle identity,
//! Linux fixture receipt validation, and Unix child supervision, plus
//! `serde`/`serde_json` and `sha2`. Native factory inspection stays inside
//! the separate supported helper process.
//!
//! # Does not own
//! Does not own the live VST3 ordinary-instance worker (`hex-plugin-worker`),
//! runtime plugin hosting (`hex-plugin-host`), or realtime audio paths
//! (`hex-audio`).
pub mod macos;
pub mod offline_protocol;
pub use hex_scan_supervisor::common::{
    License, LinuxFixtureReceiptFields, LinuxFixtureReceiptSpec, MAX_BINARY, Module,
    binary_identity, controlled_path, digest_hex, file_bytes, hash, hex_digest,
    validate_linux_fixture_receipt,
};
pub use hex_scan_supervisor::folder;
pub use hex_scan_supervisor::io::{DrainOutcome, drain_bounded};
#[cfg(any(test, feature = "test-support"))]
pub use hex_scan_supervisor::test_temp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
pub const SDK: &str = "3cdf9ca5d1f5b1b21e0a86832aa4abe55607bd96";
pub const PUBLIC_SDK: &str = "586dc5e6c8012c3e4b01c79389375cbe96bdb1da";
pub const MAX_PACKET: usize = 1024 * 1024;
pub const NAMES: [&str; 5] = ["good", "hang", "crash", "descendant", "discardable"];
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub version: u32,
    pub scope: String,
    pub platform: String,
    pub sdk: String,
    pub public_sdk: String,
    pub native_source_sha256: String,
    pub helper_sha256: String,
    pub launcher_sha256: String,
    pub modules: Vec<Module>,
    pub compiler: String,
    pub toolchain_sha256: String,
    pub runtime_closure: BTreeMap<String, String>,
    pub runtime_notices: BTreeMap<String, License>,
    pub build_closure: BTreeMap<String, String>,
    pub licenses: BTreeMap<String, License>,
}
pub fn source_hash() -> String {
    let mut h = Sha256::new();
    for (name, bytes) in [
        (
            "fixture.cpp",
            include_bytes!("../native/fixture.cpp").as_slice(),
        ),
        (
            "probe.cpp",
            include_bytes!("../native/probe.cpp").as_slice(),
        ),
    ] {
        h.update(name);
        h.update([0]);
        h.update(bytes);
        h.update([0]);
    }
    digest_hex(h.finalize().into())
}
pub fn platform() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x86_64"
    } else {
        "unsupported"
    }
}
impl Receipt {
    pub fn load(path: &Path) -> Result<Self, String> {
        let data = file_bytes(path, 512 * 1024)?;
        let receipt: Self = serde_json::from_slice(&data).map_err(|_| "invalid receipt")?;
        receipt.validate()?;
        Ok(receipt)
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.public_sdk != PUBLIC_SDK {
            return Err("unsupported or unbound controlled receipt".into());
        }
        let expected_source = source_hash();
        validate_linux_fixture_receipt(
            &LinuxFixtureReceiptFields {
                version: self.version,
                scope: &self.scope,
                platform: &self.platform,
                sdk: &self.sdk,
                native_source_sha256: &self.native_source_sha256,
                helper_sha256: &self.helper_sha256,
                launcher_sha256: &self.launcher_sha256,
                modules: &self.modules,
                compiler: &self.compiler,
                toolchain_sha256: &self.toolchain_sha256,
                runtime_closure: &self.runtime_closure,
                runtime_notices: &self.runtime_notices,
                build_closure: &self.build_closure,
                licenses: &self.licenses,
            },
            &LinuxFixtureReceiptSpec {
                current_platform: platform(),
                expected_scope: "original-controlled-sdk-fixtures",
                expected_sdk: SDK,
                expected_source_hash: &expected_source,
                expected_module_names: &NAMES,
                expected_licenses: &["sdk", "base", "cmake", "pluginterfaces", "public.sdk"],
                license_label: "SDK",
                expected_binary_path: |name| format!("{name}.vst3/Contents/x86_64-linux/{name}.so"),
            },
        )
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Class {
    pub cid: [u8; 16],
    pub cardinality: i32,
    pub category: String,
    pub name: String,
    pub class_flags: Option<u32>,
    pub subcategories: Option<String>,
    pub class_vendor: Option<String>,
    pub class_version: Option<String>,
    pub class_sdk_version: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Discovery {
    pub request: u64,
    pub sdk: String,
    pub public_sdk: String,
    pub platform: String,
    pub factory_flags: u32,
    pub vendor: String,
    pub url: String,
    pub email: String,
    pub classes: Vec<Class>,
}
impl Discovery {
    pub fn cacheable(&self) -> bool {
        self.factory_flags & (1 | 8) == 0 && self.factory_flags & !(1 | 2 | 8 | 16) == 0
    }
}
struct Decoder<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Decoder<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.offset.checked_add(n).ok_or("packet overflow")?;
        let value = self.bytes.get(self.offset..end).ok_or("truncated packet")?;
        self.offset = end;
        Ok(value)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| "packet width")?,
        ))
    }
    fn text(&mut self, limit: usize) -> Result<String, String> {
        let n = self.u32()? as usize;
        if n > limit {
            return Err("metadata string bound".into());
        }
        let value =
            String::from_utf8(self.take(n)?.to_vec()).map_err(|_| "invalid metadata encoding")?;
        if value.contains('\0') {
            return Err("embedded metadata null".into());
        }
        Ok(value)
    }
}
pub fn decode_packet(bytes: &[u8], request: u64) -> Result<Discovery, String> {
    decode_packet_for_platform(bytes, request, platform())
}
fn decode_packet_for_platform(
    bytes: &[u8],
    request: u64,
    expected_platform: &str,
) -> Result<Discovery, String> {
    if bytes.len() < 12 || bytes.len() > MAX_PACKET + 12 || &bytes[..8] != b"HVSCAN01" {
        return Err("invalid packet header".into());
    }
    let mut d = Decoder { bytes, offset: 8 };
    let n = d.u32()? as usize;
    if n != bytes.len() - 12 {
        return Err("packet length mismatch".into());
    }
    let extended = expected_platform == "darwin-arm64";
    if d.take(2)? != [if extended { 2 } else { 1 }, 0] {
        return Err("unknown protocol version for platform".into());
    }
    let id = u64::from_le_bytes(d.take(8)?.try_into().map_err(|_| "request width")?);
    if id != request || id == 0 {
        return Err("stale request identity".into());
    }
    let sdk = d.text(40)?;
    let public_sdk = d.text(40)?;
    let platform_id = d.text(32)?;
    if sdk != SDK || public_sdk != PUBLIC_SDK || platform_id != expected_platform {
        return Err("helper claim differs from pinned identity".into());
    }
    let factory_flags = d.u32()?;
    let vendor = d.text(64)?;
    let url = d.text(256)?;
    let email = d.text(128)?;
    let count = d.u32()? as usize;
    if count > 1024 {
        return Err("class count bound".into());
    }
    let mut classes = Vec::new();
    let mut ids = BTreeSet::new();
    for _ in 0..count {
        let cid: [u8; 16] = d.take(16)?.try_into().map_err(|_| "class id width")?;
        let cardinality = d.u32()? as i32;
        if cardinality < 0 {
            return Err("invalid cardinality".into());
        }
        let category = d.text(32)?;
        // The VST3 compatibility service may share the processor's CID. It
        // supplies migration metadata and is outside Hex's discovery catalog.
        let compatibility = extended && category == "Plugin Compatibility Class";
        if cid == [0; 16] || (!compatibility && !ids.insert(cid)) {
            return Err("invalid or duplicate class identity".into());
        }
        let name = d.text(64)?;
        let has_extension = if extended {
            match d.take(1)? {
                [0] => false,
                [1] => true,
                _ => return Err("invalid optional factory marker".into()),
            }
        } else {
            false
        };
        let (class_flags, subcategories, class_vendor, class_version, class_sdk_version) =
            if has_extension {
                (
                    Some(d.u32()?),
                    Some(d.text(128)?),
                    Some(d.text(64)?),
                    Some(d.text(64)?),
                    Some(d.text(64)?),
                )
            } else {
                (None, None, None, None, None)
            };
        if compatibility {
            continue;
        }
        classes.push(Class {
            cid,
            cardinality,
            category,
            name,
            class_flags,
            subcategories,
            class_vendor,
            class_version,
            class_sdk_version,
        });
    }
    if d.offset != bytes.len() {
        return Err("trailing packet data".into());
    }
    Ok(Discovery {
        request: id,
        sdk,
        public_sdk,
        platform: platform_id,
        factory_flags,
        vendor,
        url,
        email,
        classes,
    })
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidRecord {
    pub module: String,
    pub binary_sha256: String,
    pub helper_sha256: String,
    pub native_source_sha256: String,
    pub compiler: String,
    pub discovery: Discovery,
}
pub type Catalog = hex_scan_supervisor::common::Catalog<ValidRecord>;

#[cfg(test)]
#[path = "macos/metadata_tests.rs"]
mod metadata_tests;
