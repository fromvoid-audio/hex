//! Data-driven device gallery registry derived directly from `hex-devices`.
//!
//! Every shipped built-in native instrument, MIDI processor, and audio effect
//! (plus legacy `hex.eq8` and the synthetic review states) is enumerated from
//! the canonical `hex-devices` catalog so newly registered built-in devices
//! automatically appear in the native layout review without manual drift.
use hex_devices::device_view::{
    NativeDeviceCatalogEntry, NativeDeviceClass, native_device_catalog_for_class,
};
use hex_ui_kit::device_composition;

pub(in crate::gallery) const VECTOR_KEY: &str = "vector";
pub(in crate::gallery) const EQ_KEY: &str = "eq";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::gallery) enum EntryCategory {
    Instrument,
    MidiProcessor,
    Effect,
    Synthetic,
}

impl EntryCategory {
    pub(in crate::gallery) fn label(self) -> &'static str {
        match self {
            Self::Instrument => "instrument",
            Self::MidiProcessor => "midi processor",
            Self::Effect => "audio effect",
            Self::Synthetic => "review fixture",
        }
    }

    pub(in crate::gallery) fn section_heading(self) -> &'static str {
        match self {
            Self::Instrument => "instruments",
            Self::MidiProcessor => "midi processors",
            Self::Effect => "audio effects",
            Self::Synthetic => "review states",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::gallery) enum CompositionKind {
    Vector,
    Sampler,
    Utility,
    StackedPlot,
    Eq8,
    Eq,
    Compressor,
    PairedRails,
    CenteredRails,
    Rattle,
    GenericWrapped,
    Unsupported,
    Parts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::gallery) struct GalleryEntry {
    pub(in crate::gallery) key: String,
    pub(in crate::gallery) label: String,
    pub(in crate::gallery) type_id: Option<String>,
    pub(in crate::gallery) category: EntryCategory,
    pub(in crate::gallery) composition: CompositionKind,
    pub(in crate::gallery) parameter_count: usize,
}

impl GalleryEntry {
    pub(in crate::gallery) fn width(&self) -> f32 {
        match self.composition {
            CompositionKind::Vector => device_composition::VECTOR_WIDTH,
            CompositionKind::Utility => device_composition::UTILITY_FRAME_WIDTH,
            CompositionKind::Rattle => device_composition::RATTLE_FRAME_WIDTH,
            CompositionKind::Eq8 | CompositionKind::Eq | CompositionKind::Sampler => {
                device_composition::EQ8_FRAME_WIDTH
            }
            CompositionKind::Compressor => device_composition::COMPRESSOR_FRAME_WIDTH,
            CompositionKind::CenteredRails => match self.type_id.as_deref() {
                Some("hex.limiter") => device_composition::LIMITER_FRAME_WIDTH,
                _ => device_composition::AUTO_PAN_FRAME_WIDTH,
            },
            CompositionKind::PairedRails => match self.type_id.as_deref() {
                Some("hex.delay") => device_composition::DELAY_FRAME_WIDTH,
                Some("hex.chorus") => device_composition::CHORUS_FRAME_WIDTH,
                _ => device_composition::GATE_FRAME_WIDTH,
            },
            CompositionKind::StackedPlot => match self.type_id.as_deref() {
                Some("hex.overdrive") => device_composition::OVERDRIVE_FRAME_WIDTH,
                Some("hex.reverb") => device_composition::REVERB_FRAME_WIDTH,
                Some("hex.shifter") => device_composition::SHIFTER_FRAME_WIDTH,
                _ => device_composition::SATURATOR_FRAME_WIDTH,
            },
            CompositionKind::GenericWrapped
            | CompositionKind::Unsupported
            | CompositionKind::Parts => device_composition::GENERIC_FRAME_WIDTH,
        }
    }

    pub(in crate::gallery) fn is_effect(&self) -> bool {
        self.category == EntryCategory::Effect
            || matches!(self.key.as_str(), "effect" | "unsupported")
    }

    pub(in crate::gallery) fn counts(&self) -> (usize, usize, usize) {
        match self.composition {
            CompositionKind::Vector => (26, 4, 1),
            CompositionKind::Sampler => (6, 2, 1),
            CompositionKind::Utility => (4, 6, 1),
            CompositionKind::StackedPlot => (3, 0, 1),
            CompositionKind::Eq8 => (4, 8, 9),
            CompositionKind::Eq => (4, 9, 3),
            CompositionKind::Compressor | CompositionKind::PairedRails => (6, 0, 0),
            CompositionKind::CenteredRails => (3, 0, 0),
            CompositionKind::Rattle => (1, 0, 0),
            CompositionKind::Unsupported => (0, 0, 0),
            CompositionKind::GenericWrapped | CompositionKind::Parts => (3, 1, 1),
        }
    }
}

fn type_id_to_key(type_id: &str) -> String {
    type_id
        .strip_prefix("hex.")
        .unwrap_or(type_id)
        .replace(['.', '_'], "-")
}

fn specialized_spec(type_id: &str) -> Option<(&'static str, &'static str, CompositionKind)> {
    match type_id {
        "hex.instrument.operator" => {
            Some((VECTOR_KEY, "vector / operator", CompositionKind::Vector))
        }
        "hex.instrument.sampler" => Some(("sampler", "sampler", CompositionKind::Sampler)),
        "hex.utility" => Some(("utility", "mix", CompositionKind::Utility)),
        "hex.eq8" => Some(("eq8", "eq8", CompositionKind::Eq8)),
        "hex.eq" => Some((EQ_KEY, "eq", CompositionKind::Eq)),
        "hex.saturator" => Some(("saturator", "saturator", CompositionKind::StackedPlot)),
        "hex.compressor" => Some(("compressor", "compressor", CompositionKind::Compressor)),
        "hex.gate" => Some(("gate", "gate", CompositionKind::PairedRails)),
        "hex.limiter" => Some(("limiter", "limiter", CompositionKind::CenteredRails)),
        "hex.auto-pan" => Some(("auto-pan", "pan", CompositionKind::CenteredRails)),
        "hex.filter" => Some(("filter", "filter", CompositionKind::StackedPlot)),
        "hex.overdrive" => Some(("overdrive", "overdrive", CompositionKind::StackedPlot)),
        "hex.delay" => Some(("delay", "delay", CompositionKind::PairedRails)),
        "hex.reverb" => Some(("reverb", "reverb", CompositionKind::StackedPlot)),
        "hex.chorus" => Some(("chorus", "chorus", CompositionKind::PairedRails)),
        "hex.shifter" => Some(("shifter", "shifter", CompositionKind::StackedPlot)),
        "hex.rattle" => Some(("rattle", "rattle", CompositionKind::Rattle)),
        _ => None,
    }
}

fn entry_from_catalog(
    item: NativeDeviceCatalogEntry,
    category: EntryCategory,
) -> Option<GalleryEntry> {
    let type_id = item.type_id.as_str().ok()?.to_owned();
    let (key, label, composition) =
        if let Some((key, label, composition)) = specialized_spec(&type_id) {
            (key.to_owned(), label.to_owned(), composition)
        } else {
            (
                type_id_to_key(&type_id),
                item.name.to_lowercase(),
                CompositionKind::GenericWrapped,
            )
        };
    Some(GalleryEntry {
        key,
        label,
        type_id: Some(type_id),
        category,
        composition,
        parameter_count: item.parameters.len(),
    })
}

fn synthetic_entries() -> [GalleryEntry; 4] {
    [
        GalleryEntry {
            key: "instrument".into(),
            label: "generic instrument".into(),
            type_id: None,
            category: EntryCategory::Synthetic,
            composition: CompositionKind::GenericWrapped,
            parameter_count: 5,
        },
        GalleryEntry {
            key: "effect".into(),
            label: "generic effect".into(),
            type_id: None,
            category: EntryCategory::Synthetic,
            composition: CompositionKind::GenericWrapped,
            parameter_count: 5,
        },
        GalleryEntry {
            key: "unsupported".into(),
            label: "unsupported state".into(),
            type_id: None,
            category: EntryCategory::Synthetic,
            composition: CompositionKind::Unsupported,
            parameter_count: 0,
        },
        GalleryEntry {
            key: "parts".into(),
            label: "shared parts".into(),
            type_id: None,
            category: EntryCategory::Synthetic,
            composition: CompositionKind::Parts,
            parameter_count: 5,
        },
    ]
}

/// Build the complete gallery entry list directly from `hex-devices` registries.
pub(in crate::gallery) fn gallery_entries() -> Vec<GalleryEntry> {
    let mut entries = Vec::new();

    // 1. Built-in instruments (operator/vector first to preserve default landing fixture).
    if let Ok(instruments) = native_device_catalog_for_class(NativeDeviceClass::Instrument) {
        let mut mapped: Vec<_> = instruments
            .into_iter()
            .filter_map(|item| entry_from_catalog(item, EntryCategory::Instrument))
            .collect();
        mapped.sort_by_key(|entry| match entry.composition {
            CompositionKind::Vector => 0u8,
            CompositionKind::Sampler => 1,
            _ => 2,
        });
        entries.extend(mapped);
    }

    // 2. Built-in MIDI processors.
    if let Ok(midi_processors) = native_device_catalog_for_class(NativeDeviceClass::MidiProcessor) {
        entries.extend(
            midi_processors
                .into_iter()
                .filter_map(|item| entry_from_catalog(item, EntryCategory::MidiProcessor)),
        );
    }

    // 3. Built-in audio effects (including legacy `hex.eq8`, which remains in
    //    `hex_devices::native_registry()` for historical projects).
    if let Ok(effects) = native_device_catalog_for_class(NativeDeviceClass::Effect) {
        for item in effects {
            if let Some(entry) = entry_from_catalog(item, EntryCategory::Effect) {
                let is_eq = entry.key == EQ_KEY;
                if is_eq
                    && let Ok(eq8_id) = hex_devices::eq8::EQ8_TYPE_ID.as_str()
                    && let Ok(eq8_params) =
                        hex_devices::device_view::native_device_descriptors_for_class(
                            NativeDeviceClass::Effect,
                            hex_devices::eq8::EQ8_TYPE_ID,
                        )
                {
                    entries.push(GalleryEntry {
                        key: "eq8".into(),
                        label: "eq8".into(),
                        type_id: Some(eq8_id.to_owned()),
                        category: EntryCategory::Effect,
                        composition: CompositionKind::Eq8,
                        parameter_count: eq8_params.len(),
                    });
                }
                entries.push(entry);
            }
        }
    }

    // 4. Synthetic review states.
    entries.extend(synthetic_entries());
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn gallery_covers_every_builtin_native_instrument_midi_and_effect_without_drift() {
        let entries = gallery_entries();

        // Exact built-in counts against the authoritative hex-devices registries.
        let expected_effects = hex_devices::native_registry()
            .expect("built-in effect registry")
            .definitions()
            .len();
        let expected_instruments = hex_devices::native_instrument_registry()
            .expect("built-in instrument registry")
            .definitions()
            .len();
        let expected_midi = hex_devices::native_midi_processor_registry()
            .expect("built-in midi processor registry")
            .definitions()
            .len();

        let gallery_effects = entries
            .iter()
            .filter(|e| e.category == EntryCategory::Effect)
            .count();
        let gallery_instruments = entries
            .iter()
            .filter(|e| e.category == EntryCategory::Instrument)
            .count();
        let gallery_midi = entries
            .iter()
            .filter(|e| e.category == EntryCategory::MidiProcessor)
            .count();

        assert_eq!(
            gallery_effects, expected_effects,
            "every built-in audio effect (including legacy hex.eq8) must appear in gallery"
        );
        assert_eq!(
            gallery_instruments, expected_instruments,
            "every built-in instrument (including drum rack) must appear in gallery"
        );
        assert_eq!(
            gallery_midi, expected_midi,
            "every built-in MIDI processor (including midi rack) must appear in gallery"
        );

        // Every cataloged device type_id across all 3 classes + legacy hex.eq8 is present.
        let present_ids: HashSet<&str> = entries
            .iter()
            .filter_map(|e| e.type_id.as_deref())
            .collect();
        for (class, expected_category) in [
            (NativeDeviceClass::Instrument, EntryCategory::Instrument),
            (
                NativeDeviceClass::MidiProcessor,
                EntryCategory::MidiProcessor,
            ),
            (NativeDeviceClass::Effect, EntryCategory::Effect),
        ] {
            for item in native_device_catalog_for_class(class).expect("catalog") {
                let id = item.type_id.as_str().expect("valid type_id");
                let entry = entries
                    .iter()
                    .find(|e| e.type_id.as_deref() == Some(id))
                    .unwrap_or_else(|| panic!("missing built-in device {id} in gallery"));
                assert_eq!(entry.category, expected_category, "{id}");
            }
        }
        assert!(
            present_ids.contains(hex_devices::eq8::EQ8_TYPE_ID.as_str().unwrap()),
            "legacy hex.eq8 must remain covered in gallery"
        );

        // Unique keys, unique type_ids, lowercase non-empty labels, positive finite widths.
        let mut keys = HashSet::new();
        let mut type_ids = HashSet::new();
        for entry in &entries {
            assert!(
                keys.insert(entry.key.as_str()),
                "duplicate key {}",
                entry.key
            );
            if let Some(id) = entry.type_id.as_deref() {
                assert!(type_ids.insert(id), "duplicate type_id {id}");
            }
            assert!(!entry.label.is_empty());
            assert_eq!(entry.label, entry.label.to_lowercase(), "lowercase label");
            assert!(entry.width().is_finite() && entry.width() > 0.0);
        }

        // All 17 specialized panels resolve to dedicated compositions, never GenericWrapped.
        let dedicated_count = entries
            .iter()
            .filter(|e| e.type_id.is_some() && e.composition != CompositionKind::GenericWrapped)
            .count();
        assert_eq!(dedicated_count, 17);
        assert_eq!(entries[0].key, VECTOR_KEY);
    }
}
