use super::*;

// ---------------------------------------------------------------------------
// Clip Aliases
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum AliasContentSer<'a> {
    Audio {
        asset: u64,
        content: AudioContentSer<'a>,
    },
    Midi {
        source_length_raw: u64,
        notes: Vec<MidiNoteDto>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        expression_lanes: Vec<MidiExpressionLaneDto>,
    },
    ConsoleAudio {
        asset: u64,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum AliasContentDe {
    Audio {
        asset: u64,
        content: AudioContentDe,
    },
    Midi {
        source_length_raw: u64,
        #[serde(deserialize_with = "read_notes")]
        notes: Vec<MidiNoteDto>,
        #[serde(default, deserialize_with = "read_expression_lanes")]
        expression_lanes: Vec<MidiExpressionLaneDto>,
    },
    ConsoleAudio {
        asset: u64,
    },
}

#[derive(Serialize)]
struct AliasSourceSer<'a> {
    id: u64,
    content: AliasContentSer<'a>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasSourceDe {
    id: u64,
    content: AliasContentDe,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasMemberDto {
    clip: u64,
    source: u64,
}

#[derive(Serialize)]
pub(in super::super) struct AliasesSer<'a> {
    sources: Vec<AliasSourceSer<'a>>,
    members: Vec<AliasMemberDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct AliasesDe {
    #[serde(deserialize_with = "read_alias_sources")]
    sources: Vec<AliasSourceDe>,
    #[serde(deserialize_with = "read_alias_members")]
    members: Vec<AliasMemberDto>,
}

fn read_alias_sources<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<AliasSourceDe>, D::Error> {
    bounded(d, MAX_CLIPS)
}

fn read_alias_members<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<AliasMemberDto>, D::Error> {
    bounded(d, MAX_CLIPS)
}

impl<'a> AliasesSer<'a> {
    pub(in super::super) fn from_snapshot(
        aliases: &'a ClipAliasesSnapshot,
    ) -> Result<Self, StorageError> {
        let sources = aliases
            .sources
            .iter()
            .map(|s| {
                let content = match &s.content {
                    AliasContentSnapshot::Audio { asset, content } => AliasContentSer::Audio {
                        asset: *asset,
                        content: AudioContentSer::from_model(content)?,
                    },
                    AliasContentSnapshot::Midi {
                        source_length_raw,
                        notes,
                        expression_lanes,
                    } => AliasContentSer::Midi {
                        source_length_raw: *source_length_raw,
                        notes: notes.iter().map(MidiNoteDto::from).collect(),
                        expression_lanes: expression_lanes
                            .iter()
                            .map(MidiExpressionLaneDto::from)
                            .collect(),
                    },
                    AliasContentSnapshot::ConsoleAudio { asset } => {
                        AliasContentSer::ConsoleAudio { asset: *asset }
                    }
                };
                Ok(AliasSourceSer { id: s.id, content })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let members = aliases
            .members
            .iter()
            .map(|m| AliasMemberDto {
                clip: m.clip,
                source: m.source,
            })
            .collect();
        Ok(Self { sources, members })
    }
}

impl AliasesDe {
    pub(in super::super) fn into_snapshot(self) -> Result<ClipAliasesSnapshot, StorageError> {
        let sources = self
            .sources
            .into_iter()
            .map(|s| {
                let content = match s.content {
                    AliasContentDe::Audio { asset, content } => AliasContentSnapshot::Audio {
                        asset,
                        content: Arc::new(content.into_model(0)?),
                    },
                    AliasContentDe::Midi {
                        source_length_raw,
                        notes,
                        expression_lanes,
                    } => AliasContentSnapshot::Midi {
                        source_length_raw,
                        notes: notes.into_iter().map(MidiNoteSnapshot::from).collect(),
                        expression_lanes: expression_lanes
                            .into_iter()
                            .map(hex_project::MidiExpressionLane::from)
                            .collect(),
                    },
                    AliasContentDe::ConsoleAudio { asset } => {
                        AliasContentSnapshot::ConsoleAudio { asset }
                    }
                };
                Ok(AliasSourceSnapshot { id: s.id, content })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let members = self
            .members
            .into_iter()
            .map(|m| AliasMemberSnapshot {
                clip: m.clip,
                source: m.source,
            })
            .collect();
        Ok(ClipAliasesSnapshot { sources, members })
    }
}
