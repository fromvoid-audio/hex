//! Independent native device preset envelope. Payload bytes are never interpreted
//! here; native provider validation and prepared admission belong to the session.
pub mod defaults;
pub(crate) mod unit;

pub use unit::{
    CHAIN_PRESET_SCHEMA, MAX_UNIT_PRESET_BYTES, PresetContents, UNIT_PRESET_SCHEMA,
    decode_contents, encode_unit, load_contents, save_unit_new,
};

use hex_lattice_contract::{
    DeviceTypeId, MAX_DEVICE_TYPE_ID_BYTES, MAX_NATIVE_DEVICE_STATE_BYTES, NativeDeviceState,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const EXTENSION: &str = "hex-device-preset.json";
const PRESET_FORMAT: &str = "hex-device-preset";
// Compact JSON needs at most four bytes per payload byte (255 plus comma),
// plus the bounded type id and a fixed envelope allowance. No state cap changes.
pub const MAX_PRESET_BYTES: usize =
    8 * MAX_NATIVE_DEVICE_STATE_BYTES + 2 * MAX_DEVICE_TYPE_ID_BYTES + 512;
/// Saved state-only preset schema. Supported on open:
/// - 1 (2b4acb829 until 5165e3053, 18 Oct 2026): the same envelope without
///   `comparison`; it opens with no A/B comparison.
/// - 2 (current): `comparison` is required, `null` when there is none.
///
/// Saving always writes the current schema. Newer, unknown and malformed
/// envelopes are refused, including a schema-1 envelope carrying `comparison`.
pub const PRESET_SCHEMA: u32 = 2;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClass {
    MidiProcessor,
    Instrument,
    Effect,
}

impl From<hex_project::DeviceUnitClass> for DeviceClass {
    fn from(value: hex_project::DeviceUnitClass) -> Self {
        match value {
            hex_project::DeviceUnitClass::MidiProcessor => Self::MidiProcessor,
            hex_project::DeviceUnitClass::Instrument => Self::Instrument,
            hex_project::DeviceUnitClass::Effect => Self::Effect,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    pub class: DeviceClass,
    pub state: NativeDeviceState,
    pub comparison: Option<hex_project::DeviceComparison>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    format: String,
    schema: u32,
    class: DeviceClass,
    type_id: String,
    state_version: u32,
    payload: Vec<u8>,
    #[serde(deserialize_with = "crate::schema::device_assets::required_comparison")]
    comparison: Option<crate::schema::device_assets::ComparisonDto>,
}

/// Format and schema only, read first to choose the envelope layout.
#[derive(Deserialize)]
struct Header {
    format: String,
    schema: u32,
}

/// Schema 1, the envelope before A/B comparisons were preserved.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvelopeV1 {
    format: String,
    schema: u32,
    class: DeviceClass,
    type_id: String,
    state_version: u32,
    payload: Vec<u8>,
}
impl From<EnvelopeV1> for Envelope {
    fn from(value: EnvelopeV1) -> Self {
        Self {
            format: value.format,
            schema: value.schema,
            class: value.class,
            type_id: value.type_id,
            state_version: value.state_version,
            payload: value.payload,
            comparison: None,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Json(serde_json::Error),
    Invalid(&'static str),
    PublishedButNotDurable {
        path: PathBuf,
        source: std::io::Error,
    },
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => f.write_str(match error.kind() {
                std::io::ErrorKind::AlreadyExists => {
                    "device preset destination exists · choose a new filename"
                }
                std::io::ErrorKind::NotFound => "device preset file or folder is missing",
                std::io::ErrorKind::PermissionDenied => {
                    "device preset access denied · check file and folder permissions"
                }
                std::io::ErrorKind::ReadOnlyFilesystem => {
                    "device preset location is read-only · choose a writable folder"
                }
                _ => "device preset file operation failed · check the file and folder",
            }),
            Self::Json(_) => {
                f.write_str("invalid device preset json · choose a complete preset file")
            }
            Self::Invalid(reason) => f.write_str(reason),
            Self::PublishedButNotDurable { path, .. } => write!(
                f,
                "complete device preset exists at {}; directory cleanup or durability failed",
                crate::text::verbatim(path.display())
            ),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(source) | Self::PublishedButNotDurable { source, .. } => Some(source),
            Self::Json(source) => Some(source),
            Self::Invalid(_) => None,
        }
    }
}
impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}
impl From<serde_json::Error> for Error {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

pub fn encode(preset: &Preset) -> Result<Vec<u8>, Error> {
    validate_state_sizes(&preset.state, preset.comparison.as_ref())?;
    if preset
        .comparison
        .as_ref()
        .is_some_and(|comparison| comparison.inactive().type_id() != preset.state.type_id())
    {
        return Err(Error::Invalid(
            "comparison provider does not match device preset",
        ));
    }
    if preset.comparison.as_ref().is_some_and(|comparison| {
        comparison.inactive().input_gain_millidb() != preset.state.input_gain_millidb()
            || comparison.inactive().output_gain_millidb() != preset.state.output_gain_millidb()
    }) {
        return Err(Error::Invalid(
            "comparison host gains must be device-global",
        ));
    }
    if preset.state.input_gain_millidb() != 0 || preset.state.output_gain_millidb() != 0 {
        return Err(Error::Invalid(
            "state-only device preset does not support host trims · use a complete unit preset",
        ));
    }
    if !preset.state.asset_references().is_empty()
        || preset
            .comparison
            .as_ref()
            .is_some_and(|value| !value.inactive().asset_references().is_empty())
    {
        return Err(Error::Invalid(
            "device asset presets require a portable asset manifest",
        ));
    }
    let bytes = serde_json::to_vec(&Envelope {
        format: PRESET_FORMAT.into(),
        schema: PRESET_SCHEMA,
        class: preset.class,
        type_id: preset
            .state
            .type_id()
            .as_str()
            .map_err(|_| Error::Invalid("invalid device preset type id"))?
            .into(),
        state_version: preset.state.state_version(),
        payload: preset.state.payload().to_vec(),
        comparison: preset
            .comparison
            .as_ref()
            .map(crate::schema::device_assets::ComparisonDto::from_comparison)
            .transpose()
            .map_err(|_| Error::Invalid("invalid comparison state"))?,
    })?;
    if bytes.len() > MAX_PRESET_BYTES {
        return Err(Error::Invalid("device preset exceeds byte limit"));
    }
    Ok(bytes)
}

pub fn decode(bytes: &[u8]) -> Result<Preset, Error> {
    if bytes.len() > MAX_PRESET_BYTES {
        return Err(Error::Invalid("device preset exceeds byte limit"));
    }
    let header: Header = serde_json::from_slice(bytes)?;
    if header.format != PRESET_FORMAT {
        return Err(Error::Invalid("not a hex device preset file"));
    }
    let envelope: Envelope = match header.schema {
        1 => serde_json::from_slice::<EnvelopeV1>(bytes)?.into(),
        PRESET_SCHEMA => serde_json::from_slice(bytes)?,
        UNIT_PRESET_SCHEMA | CHAIN_PRESET_SCHEMA => {
            return Err(Error::Invalid(
                "complete device preset requires a unit load",
            ));
        }
        _ => {
            return Err(Error::Invalid(
                "device preset uses an unsupported schema · open it with a newer hex",
            ));
        }
    };
    let type_id = DeviceTypeId::new(&envelope.type_id)
        .map_err(|_| Error::Invalid("invalid device preset type id"))?;
    let state = NativeDeviceState::new(type_id, envelope.state_version, envelope.payload)
        .map_err(|_| Error::Invalid("invalid device preset version or payload size"))?;
    let comparison = envelope
        .comparison
        .map(|value| value.into_comparison(&state))
        .transpose()
        .map_err(|_| Error::Invalid("invalid comparison state"))?;
    validate_state_sizes(&state, comparison.as_ref())?;
    if comparison
        .as_ref()
        .is_some_and(|value| !value.inactive().asset_references().is_empty())
    {
        return Err(Error::Invalid(
            "device asset presets require a portable asset manifest",
        ));
    }
    Ok(Preset {
        comparison,
        class: envelope.class,
        state,
    })
}

fn validate_state_sizes(
    state: &NativeDeviceState,
    comparison: Option<&hex_project::DeviceComparison>,
) -> Result<(), Error> {
    if std::iter::once(state)
        .chain(comparison.map(hex_project::DeviceComparison::inactive))
        .any(|state| state.payload().len() > MAX_NATIVE_DEVICE_STATE_BYTES)
    {
        return Err(Error::Invalid(
            "device state exceeds the preset format limit · save it in a project",
        ));
    }
    Ok(())
}

pub fn load(path: &Path) -> Result<Preset, Error> {
    decode(&read_bounded(path, MAX_PRESET_BYTES)?)
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, Error> {
    let (file, metadata) = crate::files::open_document(path)?;
    if metadata.len() > limit as u64 {
        return Err(Error::Invalid(if limit == MAX_PRESET_BYTES {
            "device preset exceeds byte limit"
        } else {
            "portable device preset exceeds byte limit"
        }));
    }
    let bytes = crate::files::read_sized(&file, metadata.len() as usize)?;
    if !crate::files::read_still_current(path, &file, &metadata)? {
        return Err(Error::Invalid("device preset changed during read"));
    }
    Ok(bytes)
}

struct Temporary(Option<PathBuf>);
impl Temporary {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }
    fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or_else(|| Path::new(""))
    }
    fn disarm(&mut self) {
        self.0 = None;
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Atomically publish a complete create-new preset. Existing destinations are
/// never overwritten, including collisions appearing during serialization.
pub fn save_new(path: &Path, preset: &Preset) -> Result<(), Error> {
    publish_new(path, || encode(preset))
}

fn publish_new(path: &Path, encode: impl FnOnce() -> Result<Vec<u8>, Error>) -> Result<(), Error> {
    if path.file_name().is_none() {
        return Err(Error::Invalid("device preset target needs a filename"));
    }
    match fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "device preset destination exists · choose a new filename",
            )
            .into());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let bytes = encode()?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = stage(parent, &bytes)?;
    let published = crate::publication::publish_new(temporary.path(), path)?;
    let cleanup_error = if published.staging_remains() {
        let error = fs::remove_file(temporary.path()).err();
        if error.is_none() {
            temporary.disarm();
        }
        error
    } else {
        temporary.disarm();
        None
    };
    let sync_error = crate::files::sync_directory(parent).err();
    if let Some(source) = cleanup_error.or(sync_error) {
        return Err(Error::PublishedButNotDurable {
            path: path.into(),
            source,
        });
    }
    Ok(())
}

/// A bounded same-directory staging file, fully written and synced before publication.
fn stage(parent: &Path, bytes: &[u8]) -> Result<Temporary, Error> {
    let mut reserved = None;
    for _ in 0..32 {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".hex-preset-pending-{}-{id}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                reserved = Some((Temporary::new(candidate), file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let (temporary, mut file) = reserved.ok_or(Error::Invalid(
        "could not reserve device preset temporary file",
    ))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    Ok(temporary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_preset_schemas_refuse_large_vst3_state() {
        let mut preset = fixture();
        preset.state = NativeDeviceState::new(
            hex_lattice_contract::VST3_DEVICE_TYPE_ID,
            1,
            vec![0; MAX_NATIVE_DEVICE_STATE_BYTES + 1],
        )
        .unwrap();
        assert!(encode(&preset).is_err());
        let historical = serde_json::json!({
            "format": "hex-device-preset",
            "schema": 1,
            "class": "instrument",
            "type_id": "hex.vst3",
            "state_version": 1,
            "payload": preset.state.payload(),
        });
        assert!(decode(&serde_json::to_vec(&historical).unwrap()).is_err());
    }

    fn fixture() -> Preset {
        Preset {
            comparison: None,
            class: DeviceClass::Instrument,
            state: NativeDeviceState::new(
                DeviceTypeId::from_static("hex.instrument.operator"),
                8,
                (0..=255)
                    .cycle()
                    .take(MAX_NATIVE_DEVICE_STATE_BYTES)
                    .collect(),
            )
            .unwrap(),
        }
    }
    #[test]
    fn complete_maximum_opaque_payload_roundtrips_without_version_rewriting() {
        let preset = fixture();
        let bytes = encode(&preset).unwrap();
        assert!(bytes.len() <= MAX_PRESET_BYTES);
        assert_eq!(decode(&bytes).unwrap(), preset);
    }
    #[test]
    fn complete_maximum_pair_roundtrips_and_wrong_provider_never_publishes() {
        let mut preset = fixture();
        let inactive = NativeDeviceState::new(
            preset.state.type_id(),
            9,
            vec![255; MAX_NATIVE_DEVICE_STATE_BYTES],
        )
        .unwrap();
        preset.comparison = Some(hex_project::DeviceComparison::new(
            hex_project::DeviceVariant::B,
            inactive,
        ));
        let bytes = encode(&preset).unwrap();
        assert!(bytes.len() <= MAX_PRESET_BYTES);
        assert_eq!(decode(&bytes).unwrap(), preset);
        let directory = std::env::temp_dir().join(format!(
            "hex-invalid-pair-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("invalid.hex-device-preset.json");
        preset.comparison = Some(hex_project::DeviceComparison::new(
            hex_project::DeviceVariant::A,
            NativeDeviceState::new(DeviceTypeId::from_static("other.provider"), 1, vec![1])
                .unwrap(),
        ));
        assert!(save_new(&path, &preset).is_err());
        assert!(!path.exists());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        fs::remove_dir(&directory).unwrap();
    }

    #[test]
    fn preset_pair_refuses_mismatched_global_trims_before_file_publication() {
        for input in [true, false] {
            let mut preset = fixture();
            let inactive = if input {
                preset.state.clone().with_input_gain_millidb(-1200).unwrap()
            } else {
                preset.state.clone().with_output_gain_millidb(2300).unwrap()
            };
            preset.comparison = Some(hex_project::DeviceComparison::new(
                hex_project::DeviceVariant::A,
                inactive,
            ));
            assert!(
                encode(&preset).is_err(),
                "mismatched global trims must refuse"
            );
            let directory = std::env::temp_dir().join(format!(
                "hex-preset-trim-refusal-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&directory).unwrap();
            let path = directory.join("refused.hex-device-preset.json");
            assert!(save_new(&path, &preset).is_err());
            assert!(!path.exists());
            fs::remove_dir(&directory).unwrap();
        }
    }

    #[test]
    fn preset_encode_refuses_nonzero_host_trims_before_publication() {
        for input in [true, false] {
            let mut preset = fixture();
            preset.state = if input {
                preset.state.with_input_gain_millidb(-1200).unwrap()
            } else {
                preset.state.with_output_gain_millidb(2300).unwrap()
            };
            assert!(
                encode(&preset).is_err(),
                "state-only preset must refuse non-zero host trims rather than discarding them"
            );
            // Matching trims on both active and inactive comparison variants must also refuse.
            preset.comparison = Some(hex_project::DeviceComparison::new(
                hex_project::DeviceVariant::B,
                preset.state.clone(),
            ));
            let err = encode(&preset).unwrap_err().to_string();
            assert!(err.contains("host trims"), "unexpected error: {err}");

            let directory = std::env::temp_dir().join(format!(
                "hex-preset-nonzero-trim-refusal-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&directory).unwrap();
            let path = directory.join("refused.hex-device-preset.json");
            assert!(save_new(&path, &preset).is_err());
            assert!(!path.exists());
            assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
            fs::remove_dir(&directory).unwrap();
        }
    }

    #[test]
    fn schema_1_preset_opens_without_comparison_and_saves_as_schema_2() {
        // A preset as saved by 2b4acb829 through 5165e3053.
        let v1 = br#"{"format":"hex-device-preset","schema":1,"class":"effect","type_id":"hex.effect.compressor","state_version":3,"payload":[1,2,3,4]}"#;
        let preset = decode(v1).unwrap();
        assert_eq!(preset.class, DeviceClass::Effect);
        assert_eq!(
            preset.state.type_id().as_str().unwrap(),
            "hex.effect.compressor"
        );
        assert_eq!(preset.state.state_version(), 3);
        assert_eq!(preset.state.payload(), [1, 2, 3, 4]);
        assert_eq!(preset.comparison, None);
        let saved = encode(&preset).unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(envelope["schema"], PRESET_SCHEMA);
        assert_eq!(envelope["comparison"], serde_json::Value::Null);
        assert_eq!(decode(&saved).unwrap(), preset);
        // Schema 1 never carried a comparison, and its fields stay required.
        let mut changed: serde_json::Value = serde_json::from_slice(v1).unwrap();
        changed["comparison"] = serde_json::Value::Null;
        assert!(decode(&serde_json::to_vec(&changed).unwrap()).is_err());
        let mut missing: serde_json::Value = serde_json::from_slice(v1).unwrap();
        missing.as_object_mut().unwrap().remove("class");
        assert!(decode(&serde_json::to_vec(&missing).unwrap()).is_err());
    }
    #[test]
    fn malformed_unknown_newer_and_unbounded_envelopes_refuse() {
        let bytes = encode(&fixture()).unwrap();
        let original: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for (key, value) in [
            ("schema", serde_json::json!(3)),
            ("schema", serde_json::json!(0)),
            ("format", serde_json::json!("project")),
            ("class", serde_json::json!("plugin")),
            ("type_id", serde_json::json!("INVALID")),
            ("state_version", serde_json::json!(0)),
            ("unknown", serde_json::json!(true)),
            (
                "payload",
                serde_json::json!(vec![0u8; MAX_NATIVE_DEVICE_STATE_BYTES + 1]),
            ),
        ] {
            let mut changed = original.clone();
            changed[key] = value;
            assert!(
                decode(&serde_json::to_vec(&changed).unwrap()).is_err(),
                "{key}"
            );
        }
        assert!(decode(b"{broken").is_err());
        assert!(decode(&vec![b' '; MAX_PRESET_BYTES + 1]).is_err());
    }
    #[test]
    fn create_new_collision_missing_and_oversized_files_are_safe() {
        let directory = std::env::temp_dir().join(format!(
            "hex-preset-test-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("ExactCase.hex-device-preset.json");
        assert!(load(&path).is_err());
        save_new(&path, &fixture()).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(load(&path).unwrap(), fixture());
        assert!(
            matches!(save_new(&path, &fixture()), Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
        );
        let collision = save_new(&path, &fixture()).unwrap_err().to_string();
        let late_collision = Error::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "File exists",
        ))
        .to_string();
        assert_eq!(collision, late_collision);
        assert!(collision.contains("choose a new filename"));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let huge = directory.join("huge.json");
        fs::write(&huge, vec![b' '; MAX_PRESET_BYTES + 1]).unwrap();
        assert!(matches!(load(&huge), Err(Error::Invalid(_))));
        assert_eq!(
            fs::read_dir(&directory).unwrap().count(),
            2,
            "no leaked temporary files"
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
