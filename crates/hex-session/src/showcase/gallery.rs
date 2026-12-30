//! Device gallery project: one track per built-in device and modulator, so the
//! offscreen screenshot run can photograph each one for the user manual.
//!
//! Tracks are named after the stable type ID they present. The device picker's
//! catalogs and the modulator registry are the only inventory, so a newly
//! registered device joins the gallery without an edit here.

use super::{
    media::{IdAlloc, SAMPLE_RATE, synth_drums_wav},
    tracks::{base_track, sculpted_lead_eq},
};
use crate::ResidentNativeReservation;
use hex_devices::{
    device_view::{NativeDeviceClass, native_device_catalog_for_class},
    drum_rack_drop, eq,
    modulation::{adsr, ahd_release, note_counter, note_snapshots, ramp},
    sampler::{
        Envelope, Region,
        state::{AuthoredMode, SamplerState},
    },
    utility::UTILITY_TYPE_ID,
    wavetable::WAVETABLE_TYPE_ID,
};
use hex_engine::native_device_resources::original_pcm_facts_on_control;
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceTypeId, ModulationSourceId,
    NativeDeviceState,
};
use hex_project::{
    AssetFingerprint, AssetSnapshot, DeviceModulation, DeviceSnapshot, ElementColor,
    IDENTITY_CONVERSION, Modulator, OriginalSourceFacts, Project, TrackKind,
    TrackMidiProcessorSnapshot, TrackSnapshot,
};
use std::{
    fs,
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

const PROJECT_FILENAME: &str = "gallery.hex";
/// Bounds for reading back the short synthesized sample.
const MAX_SAMPLE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SAMPLE_FRAMES: usize = 60 * SAMPLE_RATE as usize;
/// Pads filled in the pictured drum rack.
const PAD_NAMES: [&str; 6] = ["kick", "snare", "clap", "hat", "open hat", "tom"];

/// A generated gallery project and the track name of every entry, in registry order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryArtifacts {
    pub project_path: PathBuf,
    pub entries: Vec<String>,
}

/// Resident storage for opening the gallery: a few short samples, no live output.
#[must_use]
pub fn gallery_native_reservation() -> ResidentNativeReservation {
    let runtime = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    ResidentNativeReservation {
        storage: hex_engine::AudioStorageLedgerReservation {
            data_rows: 512,
            handle_rows: 256,
            root_rows: 128,
            max_retained_bytes: runtime * 2,
            max_construction_peak_bytes: runtime * 3,
        },
        max_scan_frames: MAX_SAMPLE_FRAMES as u64,
    }
}

/// The synthesized sound loaded into the sampler. Devices that own samples
/// reopen only with the identity of both the file and its audio.
pub struct GallerySample {
    pub path: PathBuf,
    pub frames: u64,
    pub file: AssetFingerprint,
    pub content: OriginalSourceFacts,
}

impl GallerySample {
    fn synthesize(path: PathBuf) -> Result<Self, String> {
        let frames = synth_drums_wav(&path)?;
        let file = contract(
            hex_media::source_file_fingerprint(&path, AssetFingerprint::MAX_BYTE_LEN, || false),
            "sample file",
        )?;
        let audio = contract(
            hex_media::decode_audio_file(
                &path,
                hex_media::Limits::new(MAX_SAMPLE_BYTES, MAX_SAMPLE_FRAMES),
            ),
            "sample audio",
        )?;
        let content = contract(
            original_pcm_facts_on_control(
                SAMPLE_RATE,
                audio.audio().frames(),
                frames,
                &AtomicBool::new(false),
            ),
            "sample content",
        )?;
        Ok(Self {
            path,
            frames,
            file,
            content,
        })
    }
}

fn contract<T, E: std::fmt::Debug>(result: Result<T, E>, what: &str) -> Result<T, String> {
    result.map_err(|error| format!("gallery {what}: {error:?}"))
}

fn device(ids: &mut IdAlloc, state: NativeDeviceState) -> DeviceSnapshot {
    super::device(ids, state)
}

fn loaded_sampler(asset: u64, frames: u64) -> Result<NativeDeviceState, String> {
    let frames = contract(usize::try_from(frames), "sample length")?;
    let mut state = contract(SamplerState::for_source_frames(frames), "sampler")?;
    // Give the manual illustration visible trim, loop and envelope landmarks.
    // These are settings for the gallery's disposable sample only.
    let eighth = frames / 8;
    state.region = Region {
        start: eighth,
        end: frames - eighth,
    };
    state.mode = AuthoredMode::Classic {
        loop_enabled: true,
        loop_region: Region {
            start: 3 * eighth,
            end: state.region.end,
        },
    };
    state.v4.source_frames = frames;
    state.loop_crossfade_ms = 24.;
    state.envelope = Envelope {
        attack_seconds: 0.18,
        decay_seconds: 0.56,
        sustain: 0.52,
        release_seconds: 0.6,
    };
    state.v4.amp_hold_seconds = 0.14;
    state.v4.amp_curve = 0.45;
    let reference = DeviceAssetReference {
        slot: contract(DeviceAssetSlot::new(1), "sampler slot")?,
        asset: contract(DeviceAssetKey::new(asset), "sampler asset")?,
    };
    contract(
        contract(state.to_native(), "sampler state")?.with_asset_references(vec![reference]),
        "sampler reference",
    )
}

/// Pads hold synthesizers: a rack with samples needs a live output to reopen.
fn filled_drum_rack() -> Result<NativeDeviceState, String> {
    let mut rack = contract(
        drum_rack_drop::default_drum_rack_with_empty_pads(NonZeroU64::MIN, 36, 16),
        "drum rack",
    )?;
    let pads = contract(drum_rack_drop::pad_summaries(&rack), "drum pads")?;
    for (pad, name) in pads.iter().zip(PAD_NAMES) {
        rack = contract(
            drum_rack_drop::build_pad_instrument_state(
                &rack,
                pad.pad_id,
                WAVETABLE_TYPE_ID,
                Some(name),
            ),
            "drum pad",
        )?;
    }
    Ok(rack)
}

/// The device whose strip can present `modulator`.
fn modulator_host(modulator: DeviceTypeId) -> DeviceTypeId {
    match modulator {
        adsr::TYPE_ID
        | ahd_release::TYPE_ID
        | note_counter::TYPE_ID
        | note_snapshots::TYPE_ID
        | ramp::TYPE_ID => WAVETABLE_TYPE_ID,
        _ => UTILITY_TYPE_ID,
    }
}

fn catalog(class: NativeDeviceClass) -> Result<Vec<DeviceTypeId>, String> {
    let entries = contract(native_device_catalog_for_class(class), "catalog")?;
    Ok(entries.into_iter().map(|entry| entry.type_id).collect())
}

fn track(ids: &mut IdAlloc, name: &str, color: ElementColor) -> TrackSnapshot {
    base_track(ids.next(), name, TrackKind::Ordinary, None, color, 1.0, 0.0)
}

fn name_of(type_id: DeviceTypeId) -> Result<String, String> {
    contract(type_id.as_str(), "type id").map(str::to_owned)
}

/// Build the validated gallery and list its entries.
pub fn build_gallery_project(sample: &GallerySample) -> Result<(Project, Vec<String>), String> {
    let mut ids = IdAlloc::new();
    let asset = ids.next();
    let mut tracks = Vec::new();
    let mut processors = Vec::new();

    let effects = contract(hex_devices::native_registry(), "effects")?;
    let instruments = contract(hex_devices::native_instrument_registry(), "instruments")?;

    for type_id in catalog(NativeDeviceClass::Instrument)? {
        let name = name_of(type_id)?;
        let state = match name.as_str() {
            "hex.instrument.sampler" => loaded_sampler(asset, sample.frames)?,
            "hex.rack.drum" => filled_drum_rack()?,
            _ => contract(instruments.default_state(type_id), &name)?,
        };
        let mut entry = track(&mut ids, &name, ElementColor::Cyan);
        entry.instrument = Some(device(&mut ids, state));
        entry.instrument_position = Some(0);
        tracks.push(entry);
    }
    for type_id in catalog(NativeDeviceClass::Effect)? {
        let name = name_of(type_id)?;
        let state = if type_id == eq::EQ_TYPE_ID {
            sculpted_lead_eq()?
        } else {
            contract(effects.default_state(type_id), &name)?
        };
        let mut entry = track(&mut ids, &name, ElementColor::Orange);
        entry.devices = vec![device(&mut ids, state)];
        tracks.push(entry);
    }
    let midi = contract(
        hex_devices::native_midi_processor_registry(),
        "midi effects",
    )?;
    for type_id in catalog(NativeDeviceClass::MidiProcessor)? {
        let name = name_of(type_id)?;
        let entry = track(&mut ids, &name, ElementColor::Green);
        processors.push(TrackMidiProcessorSnapshot {
            track: entry.id,
            device: device(&mut ids, contract(midi.default_state(type_id), &name)?),
        });
        tracks.push(entry);
    }
    let mut banks = Vec::new();
    let modulators = contract(hex_devices::native_modulator_registry(), "modulators")?;
    for definition in modulators.definitions() {
        let type_id = definition.type_id();
        let name = name_of(type_id)?;
        let source = Modulator {
            input_track: None,
            scale: Default::default(),
            id: contract(ModulationSourceId::new(ids.next()), "modulator id")?,
            color: ElementColor::Violet,
            enabled: true,
            state: contract(definition.default_state(), &name)?,
        };
        let host = modulator_host(type_id);
        let state = contract(
            effects
                .default_state(host)
                .or_else(|_| instruments.default_state(host)),
            "modulator host",
        )?;
        let is_effect = effects.definition(host).is_some();
        let snapshot = device(&mut ids, state);
        banks.push((
            snapshot.id,
            contract(DeviceModulation::new(vec![source], Vec::new()), &name)?,
        ));
        let mut entry = track(&mut ids, &name, ElementColor::Violet);
        if is_effect {
            entry.devices = vec![snapshot];
        } else {
            entry.instrument = Some(snapshot);
            entry.instrument_position = Some(0);
        }
        tracks.push(entry);
    }

    let entries = tracks.iter().map(|track| track.name.clone()).collect();
    let mut snapshot = contract(Project::new(SAMPLE_RATE), "project")?.snapshot();
    snapshot.assets = vec![AssetSnapshot {
        original_source: Some(sample.content),
        source_fingerprint: Some(sample.file),
        id: asset,
        path: sample.path.clone(),
        source_sample_rate: SAMPLE_RATE,
        source_frames: sample.frames,
        playback_frames: sample.frames,
        conversion_version: IDENTITY_CONVERSION,
    }];
    snapshot.tracks = tracks;
    snapshot.track_midi_processors = processors;
    snapshot.next_id = ids.next();
    // The legacy adapter creates each instrument's source. It carries no
    // modulation, so the banks join the strict snapshot it produces.
    let mut snapshot = contract(Project::from_legacy_snapshot(snapshot), "tracks")?.snapshot();
    let devices = (snapshot.tracks.iter_mut())
        .flat_map(|track| track.devices.iter_mut())
        .chain((snapshot.native_sources.iter_mut()).flat_map(|source| source.devices.iter_mut()));
    for device in devices {
        if let Some(index) = banks.iter().position(|(id, _)| *id == device.id) {
            device.modulation = banks.swap_remove(index).1;
        }
    }
    if !banks.is_empty() {
        return Err("gallery modulator host is missing".into());
    }
    let project = contract(Project::from_snapshot(snapshot), "validation")?;
    Ok((project, entries))
}

/// Synthesize the sample and save `gallery.hex` into `directory`.
pub fn write_gallery_project(directory: &Path) -> Result<GalleryArtifacts, String> {
    contract(fs::create_dir_all(directory), "directory")?;
    let directory = contract(fs::canonicalize(directory), "directory")?;
    let sample = GallerySample::synthesize(directory.join("drums.wav"))?;
    let (project, entries) = build_gallery_project(&sample)?;
    let project_path = directory.join(PROJECT_FILENAME);
    contract(hex_storage::save_new(&project_path, &project), "save")?;
    Ok(GalleryArtifacts {
        project_path,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{Request, Service};
    use std::time::{Duration, Instant};

    impl GallerySample {
        fn placeholder() -> Self {
            Self {
                path: "/gallery/drums.wav".into(),
                frames: 96_000,
                file: AssetFingerprint::new(1, [1; 32]).unwrap(),
                content: OriginalSourceFacts::new(OriginalSourceFacts::LAW_VERSION, [1; 32])
                    .unwrap(),
            }
        }
    }

    #[test]
    fn gallery_presents_every_registered_device_and_modulator_once() {
        let sample = GallerySample::placeholder();
        let (project, entries) = build_gallery_project(&sample).unwrap();
        let expected = [
            NativeDeviceClass::Instrument,
            NativeDeviceClass::Effect,
            NativeDeviceClass::MidiProcessor,
        ]
        .map(|class| catalog(class).unwrap().len())
        .iter()
        .sum::<usize>()
            + hex_devices::native_modulator_registry()
                .unwrap()
                .definitions()
                .len();
        assert_eq!(entries.len(), expected);
        assert_eq!(project.tracks().len(), expected);
        let unique: std::collections::BTreeSet<_> = entries.iter().collect();
        assert_eq!(unique.len(), expected);
    }
    #[test]
    fn gallery_project_opens_with_its_reservation() {
        let directory = std::env::temp_dir().join(format!("hex-gallery-{}", std::process::id()));
        let gallery = write_gallery_project(&directory).unwrap();
        let service =
            Service::with_native_reservation(48_000, 8, 8_000_000, gallery_native_reservation())
                .unwrap();
        service
            .submit(Request::Open(gallery.project_path))
            .map_err(|error| format!("{error:?}"))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            match service.try_event() {
                Ok(event) => {
                    assert_eq!(event.error.as_deref(), None);
                    if event.state.document_path.is_some() {
                        assert_eq!(event.state.project.tracks().len(), gallery.entries.len());
                        drop(service);
                        fs::remove_dir_all(&directory).unwrap();
                        return;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        panic!("gallery project did not open");
    }

    /// Run by `ship`, after the manual was updated for the release.
    #[test]
    #[ignore = "release check: the manual may trail a new device until the next release"]
    fn manual_describes_every_device_and_modulator() {
        let manual = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/manual/manual.md"),
        )
        .unwrap();
        let sample = GallerySample::placeholder();
        let (_, entries) = build_gallery_project(&sample).unwrap();
        let missing: Vec<_> = entries
            .iter()
            // Test builds register an instrument that Hex does not ship.
            .filter(|id| *id != hex_devices::TEST_INSTRUMENT_TYPE_ID.as_str().unwrap())
            .filter(|id| !manual.contains(&format!("(devices/{id}.png)")))
            .collect();
        assert!(missing.is_empty(), "not in the manual: {missing:?}");
        // The release photographs every device shown, and only these can be.
        let unknown: Vec<_> = manual
            .split("(devices/")
            .skip(1)
            .filter_map(|rest| rest.split_once(".png)"))
            .map(|(id, _)| id)
            .filter(|id| !entries.iter().any(|entry| entry == id))
            .collect();
        assert!(unknown.is_empty(), "no such device: {unknown:?}");
    }
}
