//! JSON inventory indexing, domain projection, and alias member marking/restoration.
use super::*;

#[derive(Clone, Copy)]
pub(super) enum Location {
    Audio(usize, usize),
    Midi(usize, usize),
    ConsoleAudio(usize),
    ConsoleMidi(usize),
}
pub(super) fn array<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, StorageError> {
    value
        .get(key)
        .and_then(Value::as_array)
        .ok_or(StorageError::Invalid(
            "clip alias wrapper inventory is malformed",
        ))
}
pub(super) struct CodecIndex {
    clips: BTreeMap<u64, Location>,
    rows: BTreeMap<&'static str, BTreeMap<u64, usize>>,
}
impl CodecIndex {
    pub(super) fn new(value: &Value) -> Result<Self, StorageError> {
        let mut clips = BTreeMap::new();
        for (ti, track) in array(value, "tracks")?.iter().enumerate() {
            for (key, audio) in [("audio_clips", true), ("midi_clips", false)] {
                for (ci, clip) in array(track, key)?.iter().enumerate() {
                    let id =
                        clip.get("id")
                            .and_then(Value::as_u64)
                            .ok_or(StorageError::Invalid(
                                "clip alias wrapper identity is malformed",
                            ))?;
                    let location = if audio {
                        Location::Audio(ti, ci)
                    } else {
                        Location::Midi(ti, ci)
                    };
                    if clips.insert(id, location).is_some() {
                        return Err(StorageError::Invalid(
                            "duplicate clip alias wrapper identity",
                        ));
                    }
                }
            }
        }
        for (ci, cell) in array(
            value
                .get("session")
                .ok_or(StorageError::Invalid("session inventory missing"))?,
            "cells",
        )?
        .iter()
        .enumerate()
        {
            let content = cell
                .get("content")
                .ok_or(StorageError::Invalid("session content missing"))?;
            let candidate = match content.get("kind").and_then(Value::as_str) {
                Some("audio") => Some(Location::ConsoleAudio(ci)),
                Some("midi") => Some(Location::ConsoleMidi(ci)),
                Some("stop") => None,
                _ => return Err(StorageError::Invalid("clip alias session kind is invalid")),
            };
            if let Some(location) = candidate {
                let id = content
                    .get("clip")
                    .and_then(|c| c.get("id"))
                    .and_then(Value::as_u64)
                    .ok_or(StorageError::Invalid(
                        "session clip alias identity is malformed",
                    ))?;
                if clips.insert(id, location).is_some() {
                    return Err(StorageError::Invalid(
                        "duplicate clip alias wrapper identity",
                    ));
                }
            }
        }
        let mut rows = BTreeMap::new();
        for name in [
            "audio_clip_state",
            "audio_event_state",
            "audio_event_fades",
            "grouped_audio",
        ] {
            let mut by_clip = BTreeMap::new();
            for (index, row) in array(value, name)?.iter().enumerate() {
                let id = row
                    .get("clip")
                    .and_then(Value::as_u64)
                    .ok_or(StorageError::Invalid(
                        "clip alias state identity is malformed",
                    ))?;
                if by_clip.insert(id, index).is_some() {
                    return Err(StorageError::Invalid("duplicate clip alias state row"));
                }
            }
            rows.insert(name, by_clip);
        }
        Ok(Self { clips, rows })
    }
    pub(super) fn location(&self, id: u64) -> Result<Location, StorageError> {
        self.clips
            .get(&id)
            .copied()
            .ok_or(StorageError::Invalid("clip alias member has no clip"))
    }
    pub(super) fn row(&self, inventory: &'static str, id: u64) -> Result<usize, StorageError> {
        self.rows
            .get(inventory)
            .and_then(|rows| rows.get(&id))
            .copied()
            .ok_or(StorageError::Invalid("clip alias state row is missing"))
    }
}
pub(super) fn wrapper_mut(
    value: &mut Value,
    location: Location,
) -> Result<&mut Value, StorageError> {
    match location {
        Location::Audio(t, c) => value
            .get_mut("tracks")
            .and_then(|v| v.get_mut(t))
            .and_then(|v| v.get_mut("audio_clips"))
            .and_then(|v| v.get_mut(c)),
        Location::Midi(t, c) => value
            .get_mut("tracks")
            .and_then(|v| v.get_mut(t))
            .and_then(|v| v.get_mut("midi_clips"))
            .and_then(|v| v.get_mut(c)),
        Location::ConsoleAudio(c) => value
            .get_mut("session")
            .and_then(|v| v.get_mut("cells"))
            .and_then(|v| v.get_mut(c))
            .and_then(|v| v.get_mut("content"))
            .and_then(|v| v.get_mut("clip")),
        Location::ConsoleMidi(c) => value
            .get_mut("session")
            .and_then(|v| v.get_mut("cells"))
            .and_then(|v| v.get_mut(c))
            .and_then(|v| v.get_mut("content"))
            .and_then(|v| v.get_mut("clip"))
            .and_then(|v| v.get_mut("source")),
    }
    .ok_or(StorageError::Invalid("clip alias wrapper is missing"))
}
pub(super) fn object_mut(value: &mut Value) -> Result<&mut Map<String, Value>, StorageError> {
    value
        .as_object_mut()
        .ok_or(StorageError::Invalid("clip alias object is malformed"))
}
pub(super) fn row<'a>(
    value: &'a Value,
    index: &CodecIndex,
    inventory: &'static str,
    id: u64,
) -> Result<&'a Value, StorageError> {
    value
        .get(inventory)
        .and_then(|rows| rows.get(index.row(inventory, id).ok()?))
        .ok_or(StorageError::Invalid("clip alias state row is missing"))
}
pub(super) fn row_mut<'a>(
    value: &'a mut Value,
    index: &CodecIndex,
    inventory: &'static str,
    id: u64,
) -> Result<&'a mut Value, StorageError> {
    let position = index.row(inventory, id)?;
    value
        .get_mut(inventory)
        .and_then(|rows| rows.get_mut(position))
        .ok_or(StorageError::Invalid("clip alias state row is missing"))
}
pub(super) fn domain<'a>(
    value: &'a Value,
    index: &CodecIndex,
    id: u64,
) -> Result<&'a Value, StorageError> {
    row(value, index, "audio_clip_state", id)?
        .get("audio_edit")
        .and_then(|v| v.get("domain"))
        .ok_or(StorageError::Invalid("alias audio domain missing"))
}
pub(super) fn domain_mut<'a>(
    value: &'a mut Value,
    index: &CodecIndex,
    id: u64,
) -> Result<&'a mut Value, StorageError> {
    row_mut(value, index, "audio_clip_state", id)?
        .get_mut("audio_edit")
        .and_then(|v| v.get_mut("domain"))
        .ok_or(StorageError::Invalid("alias audio domain missing"))
}
pub(super) fn validate_shared_domain(domain: &Value) -> Result<(), StorageError> {
    let object = domain
        .as_object()
        .ok_or(StorageError::Invalid("alias audio content is malformed"))?;
    if object.len() != SHARED_DOMAIN_KEYS.len()
        || SHARED_DOMAIN_KEYS
            .iter()
            .any(|key| !object.contains_key(*key))
    {
        return Err(StorageError::Invalid("alias audio content fields differ"));
    }
    Ok(())
}
pub(super) fn extract_audio(
    value: &Value,
    index: &CodecIndex,
    id: u64,
) -> Result<AudioPayload, StorageError> {
    let source = domain(value, index, id)?
        .as_object()
        .ok_or(StorageError::Invalid("alias audio domain is malformed"))?;
    let mut shared = Map::new();
    for key in SHARED_DOMAIN_KEYS {
        shared.insert(
            key.into(),
            source
                .get(key)
                .cloned()
                .ok_or(StorageError::Invalid("alias audio content field missing"))?,
        );
    }
    Ok(AudioPayload {
        domain: shared.into(),
        next_id: row(value, index, "audio_event_state", id)?
            .get("next_id")
            .cloned()
            .ok_or(StorageError::Invalid("alias event allocator missing"))?,
        events: row(value, index, "audio_event_state", id)?
            .get("events")
            .cloned()
            .ok_or(StorageError::Invalid("alias events missing"))?,
        event_fades: row(value, index, "audio_event_fades", id)?
            .get("events")
            .cloned()
            .ok_or(StorageError::Invalid("alias event fades missing"))?,
        group: row(value, index, "grouped_audio", id)?
            .get("group")
            .cloned()
            .ok_or(StorageError::Invalid("alias event roots missing"))?,
    })
}
fn marker(
    object: &mut Value,
    key: &str,
    replacement: Value,
    restoring: bool,
) -> Result<(), StorageError> {
    let map = object_mut(object)?;
    let field = map
        .get_mut(key)
        .ok_or(StorageError::Invalid("clip alias shared field missing"))?;
    if restoring && !field.is_null() {
        return Err(StorageError::Invalid(
            "clip alias member contains inline shared content",
        ));
    }
    *field = replacement;
    Ok(())
}
pub(super) fn mark_member(
    value: &mut Value,
    index: &CodecIndex,
    id: u64,
    content: &Content,
) -> Result<(), StorageError> {
    let location = index.location(id)?;
    match (content, location) {
        (Content::Midi { .. }, Location::Midi(..) | Location::ConsoleMidi(..)) => {
            let wrapper = wrapper_mut(value, location)?;
            marker(wrapper, "source_length_raw", Value::Null, false)?;
            marker(wrapper, "notes", Value::Null, false)?;
        }
        (Content::Audio { .. }, Location::Audio(..)) => {
            marker(wrapper_mut(value, location)?, "asset", Value::Null, false)?;
            for key in SHARED_DOMAIN_KEYS {
                marker(domain_mut(value, index, id)?, key, Value::Null, false)?;
            }
            marker(
                row_mut(value, index, "audio_event_state", id)?,
                "next_id",
                Value::Null,
                false,
            )?;
            marker(
                row_mut(value, index, "audio_event_state", id)?,
                "events",
                Value::Null,
                false,
            )?;
            marker(
                row_mut(value, index, "audio_event_fades", id)?,
                "events",
                Value::Null,
                false,
            )?;
            marker(
                row_mut(value, index, "grouped_audio", id)?,
                "group",
                Value::Null,
                false,
            )?;
        }
        (Content::ConsoleAudio { .. }, Location::ConsoleAudio(..)) => {
            marker(wrapper_mut(value, location)?, "asset", Value::Null, false)?;
        }
        _ => {
            return Err(StorageError::Invalid(
                "clip alias source kind differs from member",
            ));
        }
    }
    Ok(())
}
pub(super) fn restore_member(
    value: &mut Value,
    index: &CodecIndex,
    id: u64,
    content: &Content,
    representative: bool,
) -> Result<(), StorageError> {
    let location = index.location(id)?;
    match (content, location) {
        (
            Content::Midi {
                source_length_raw, ..
            },
            Location::Midi(..) | Location::ConsoleMidi(..),
        ) => {
            let wrapper = wrapper_mut(value, location)?;
            marker(
                wrapper,
                "source_length_raw",
                (*source_length_raw).into(),
                true,
            )?;
            marker(wrapper, "notes", Value::Array(Vec::new()), true)?;
        }
        (Content::Audio { asset, payload }, Location::Audio(..)) => {
            marker(
                wrapper_mut(value, location)?,
                "asset",
                (*asset).into(),
                true,
            )?;
            for key in SHARED_DOMAIN_KEYS {
                let source = payload
                    .domain
                    .get(key)
                    .cloned()
                    .ok_or(StorageError::Invalid("alias audio content field missing"))?;
                let replacement = if representative {
                    source
                } else {
                    match key {
                        "warp_enabled" => false.into(),
                        "warp" => Value::Null,
                        "source_gain" => Value::Array(Vec::new()),
                        _ => source,
                    }
                };
                marker(domain_mut(value, index, id)?, key, replacement, true)?;
            }
            marker(
                row_mut(value, index, "audio_event_state", id)?,
                "next_id",
                if representative {
                    payload.next_id.clone()
                } else {
                    Value::Null
                },
                true,
            )?;
            marker(
                row_mut(value, index, "audio_event_state", id)?,
                "events",
                if representative {
                    payload.events.clone()
                } else {
                    Value::Array(Vec::new())
                },
                true,
            )?;
            marker(
                row_mut(value, index, "audio_event_fades", id)?,
                "events",
                if representative {
                    payload.event_fades.clone()
                } else {
                    Value::Array(Vec::new())
                },
                true,
            )?;
            marker(
                row_mut(value, index, "grouped_audio", id)?,
                "group",
                if representative {
                    payload.group.clone()
                } else {
                    Value::Null
                },
                true,
            )?;
        }
        (Content::ConsoleAudio { asset }, Location::ConsoleAudio(..)) => {
            marker(
                wrapper_mut(value, location)?,
                "asset",
                (*asset).into(),
                true,
            )?;
        }
        _ => {
            return Err(StorageError::Invalid(
                "clip alias source kind differs from member",
            ));
        }
    }
    Ok(())
}
