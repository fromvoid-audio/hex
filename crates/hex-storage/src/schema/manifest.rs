//! Unified capability-manifest schema (schema 126).
//!
//! Serializes all project metadata and post-63 features in a single pass
//! directly from `&Project` without cloning `Project::snapshot()`, running
//! `Project::from_snapshot()`, or stacking recursive `RawValue` wrappers.
//! Decodes in a single `serde_json::from_slice` + `Project::from_snapshot` pass.
//!
//! Historical schemas `1..=125` remain strictly frozen and unmodified.
//! Note: schema 125 is already frozen as `LARGE_VST3_STATE_SCHEMA_VERSION`, so
//! per the saved-project compatibility policy this unified layout uses fresh
//! schema identifier `126`.
use crate::StorageError;
use serde::{Deserialize, Deserializer, Serialize, de};

mod audio;
mod capabilities;
mod codec;
mod devices;
mod dto;
mod features;
mod groove;
mod scene_metronome;
#[cfg(test)]
mod tests;

#[cfg(test)]
use crate::CAPABILITY_MANIFEST_SCHEMA_VERSION;
pub(crate) use capabilities::capabilities_for;
pub(crate) use codec::{decode_with_metadata, encode};
#[cfg(test)]
use features::{SCHEMA_FEATURES, SUPPORTED_CAPABILITIES, post_112_feature_count};
pub(crate) use features::{
    pre_manifest_schema_version_below, refuse_post_63_features, schema_version_for,
};

pub(super) struct SliceSeq<'a, T, U>(&'a [T], fn(&'a T) -> U);

impl<'a, T, U: Serialize> Serialize for SliceSeq<'a, T, U> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(self.1))
    }
}

fn saved_tag(name: &str) -> Result<hex_project::TrackTag, StorageError> {
    let tag = hex_project::TrackTag::new(name).map_err(invalid)?;
    if tag.as_str() != name {
        return Err(StorageError::Invalid("noncanonical tag name"));
    }
    Ok(tag)
}

pub(super) fn invalid(error: hex_project::Invalid) -> StorageError {
    StorageError::Invalid(error.0)
}

pub(super) fn required_option<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(d)
}

pub(super) fn bounded<'de, D, T>(d: D, limit: usize) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Items<T>(usize, std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Items<T> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("bounded project inventory")
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut items = Vec::new();
            while let Some(item) = seq.next_element()? {
                if items.len() == self.0 {
                    return Err(de::Error::custom("project inventory limit exceeded"));
                }
                items.try_reserve(1).map_err(de::Error::custom)?;
                items.push(item);
            }
            Ok(items)
        }
    }
    d.deserialize_seq(Items(limit, std::marker::PhantomData))
}
