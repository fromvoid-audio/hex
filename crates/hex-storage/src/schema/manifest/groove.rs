//! Schema 189 stores one cycle per named performance in exact beat units.
//! Schema 190 adds pairs of placement ID and pool index. Earlier projects have no links.
//! Older schemas and projects with no entries use an empty pool in memory.
use super::{bounded, invalid};
use crate::StorageError;
use hex_project::{BeatTime, Groove, GroovePool, GrooveSettings, MAX_GROOVE_HITS, MAX_GROOVES};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GrooveDto {
    name: String,
    cycle: u64,
    #[serde(deserialize_with = "read_hits")]
    hits: Vec<(u64, u8)>,
    base: u8,
    quantize: u8,
    timing: u8,
    accent: u8,
    random: u8,
}

fn read_hits<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(u64, u8)>, D::Error> {
    bounded(d, MAX_GROOVE_HITS)
}

pub(super) fn read_pool<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<GrooveDto>, D::Error> {
    let entries = bounded(d, MAX_GROOVES)?;
    if entries.is_empty() {
        return Err(serde::de::Error::custom(
            "empty groove pools must be omitted",
        ));
    }
    Ok(entries)
}

pub(super) fn read_links<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(u64, usize)>, D::Error> {
    let links = bounded(d, hex_project::MAX_CLIPS)?;
    if links.is_empty() {
        return Err(serde::de::Error::custom(
            "empty groove links must be omitted",
        ));
    }
    Ok(links)
}

impl From<&Groove> for GrooveDto {
    fn from(g: &Groove) -> Self {
        let GrooveSettings {
            base,
            quantize,
            timing,
            accent,
            random,
        } = g.settings;
        Self {
            name: g.name.to_string(),
            cycle: g.cycle.raw(),
            hits: g.hits.iter().map(|(at, v)| (at.raw(), *v)).collect(),
            base,
            quantize,
            timing,
            accent,
            random,
        }
    }
}

pub(super) fn restore(entries: Vec<GrooveDto>) -> Result<GroovePool, StorageError> {
    GroovePool::new(
        entries
            .into_iter()
            .map(|g| Groove {
                name: g.name.into(),
                cycle: BeatTime::from_raw(g.cycle),
                hits: g
                    .hits
                    .into_iter()
                    .map(|(at, v)| (BeatTime::from_raw(at), v))
                    .collect(),
                settings: GrooveSettings {
                    base: g.base,
                    quantize: g.quantize,
                    timing: g.timing,
                    accent: g.accent,
                    random: g.random,
                },
            })
            .collect(),
    )
    .map_err(invalid)
}
