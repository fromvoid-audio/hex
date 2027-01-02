//! Saved-project schema version identifiers and document admission size bounds.

/// Current saved-project schema for projects without sinc v2 media; independent
/// of the application version. Such projects keep the layout older readers open.
/// Schema63 records automatic track names; earlier names migrate as user-set.
/// Schema62 adds independent MIDI clip gain; schema61 migrates at unity.
/// Schema59 is a reserved incompatible development layout and remains unsupported.
pub const CURRENT_SCHEMA_VERSION: u32 = 63;

/// Schema written only for projects containing `SINC_CONVERSION_V2` assets:
/// schema63 plus each catalog row's actual conversion version. Readers before
/// schema64 refuse it as newer, so saving one over an older file needs consent.
pub const SINC_V2_SCHEMA_VERSION: u32 = 64;

/// Schema written only for projects whose audio content names a warp resampler
/// law other than the one its pitch/warp state implies (in practice, content
/// rendered with the v2 law): schema64 (or schema63) plus an optional
/// `warp_resampler` domain field. See `schema::warp_resampler` for migration.
/// Readers before schema65 refuse it as newer, so such a save needs consent.
pub const WARP_RESAMPLER_SCHEMA_VERSION: u32 = 65;

/// Schema written only for projects with a directed audio content view whose
/// read resampler law differs from the one its clip clock implies (in practice,
/// a new musical-clock view read with v2): the schema65-or-older layout plus an
/// optional `read_resampler` view field. See `schema::content_view_resampler`.
/// Readers before schema66 refuse it as newer, so such a save needs consent.
pub const CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION: u32 = 66;

/// Schema written only for projects containing a saved native device state
/// newer than schema66 readers decode (in practice a Sampler v3 state with a
/// loop crossfade): the schema66-or-older layout, unchanged. See
/// `schema::sampler_crossfade`. Readers before schema67 refuse it as newer, so
/// such a save needs consent.
pub const DEVICE_STATE_SCHEMA_VERSION: u32 = 67;

/// Schema68 stores receiver-owned retained source paths; earlier readers refuse
/// these projects, so overwriting an older-format file requires consent.
pub const RETAINED_RECEIVER_SCHEMA_VERSION: u32 = 68;
/// Schema69 stores the Compressor's authored stereo sidechain source.
pub const SIDECHAIN_SCHEMA_VERSION: u32 = 69;
/// Newest schema this build opens; anything above it is refused as newer.
pub const NEWEST_SCHEMA_VERSION: u32 = MIDI_GENERATOR_SCHEMA_VERSION;
/// Only live MIDI generator recipes require schema 202. Earlier clips have no live layer.
pub const MIDI_GENERATOR_SCHEMA_VERSION: u32 = 202;
/// Schema 201 adds explicit actions for the selected Console cell. Earlier
/// mappings keep their launch, stop-all and cancel-all semantics.
pub const CONSOLE_RECORDING_PAD_SCHEMA_VERSION: u32 = 201;
/// Schema 200 stores a positive musical period beside a Console source cycle.
/// Earlier cycles have only source frames and remain free-running on open.
pub const CONSOLE_AUDIO_PERIOD_SCHEMA_VERSION: u32 = 200;
/// Directed Console MIDI read windows.
pub const CONSOLE_MIDI_WINDOW_SCHEMA_VERSION: u32 = 199;
/// Console MIDI clips with explicit Arrangement return lengths.
pub const CONSOLE_MIDI_SPAN_SCHEMA_VERSION: u32 = 198;
/// Only complete Console audio placements require schema 197.
pub const CONSOLE_AUDIO_PLACEMENT_SCHEMA_VERSION: u32 = 197;
/// Schema 196 binds individual Audio Rate sources to project tracks.
pub const MODULATION_AUDIO_INPUT_SCHEMA_VERSION: u32 = 196;
/// Schema 195 distinguishes constant dB reach from earlier dial movement.
pub const GAIN_MODULATION_SCHEMA_VERSION: u32 = 195;
/// Schema 194 stores metronome choices beyond the default or selected scene print.
pub const METRONOME_SETTINGS_SCHEMA_VERSION: u32 = 194;
/// Schema 193 stores a non-unity source scale. Earlier banks omit this value
/// and load with unity, preserving signed routes and their original sound.
pub const MODULATION_SCALE_SCHEMA_VERSION: u32 = 193;
/// Schema 192 adds the dedicated DrumPad track kind and its two keys. Older
/// racks keep their embedded instruments, with no inferred track ownership.
pub const DRUM_PAD_CHANNELS_SCHEMA_VERSION: u32 = 192;
/// Only Note Snapshots with more than 24 keys require schema 191. Earlier
/// projects keep their version 1 patches and need no extra key data.
pub const FULL_NOTE_SNAPSHOTS_SCHEMA_VERSION: u32 = 191;
/// Only live groove assignments require schema 190.
pub const GROOVE_LINKS_SCHEMA_VERSION: u32 = 190;
/// Only a nonempty groove pool requires schema 189.
pub const GROOVE_POOL_SCHEMA_VERSION: u32 = 189;
/// Schema 188 carries a frozen scene metronome. Projects without one keep
/// their former schema. Older projects start with no custom metronome.
pub const SCENE_METRONOME_SCHEMA_VERSION: u32 = 188;
/// Schema 185 stores the MIDI pads that trigger console actions. Projects
/// without one keep their previous schema.
pub const CONSOLE_PADS_SCHEMA_VERSION: u32 = 185;
/// Schema 186 stores the values console scenes set. Projects without one keep
/// their previous schema.
pub const SCENE_RECALL_SCHEMA_VERSION: u32 = 186;
/// Schema 187 stores the bars console scenes take to reach their values.
/// Projects without such a scene keep their previous schema.
pub const SCENE_MORPH_SCHEMA_VERSION: u32 = 187;
/// Schema 182 stores what console clips start after a number of passes, by clip.
/// Projects without such a rule keep their previous schema.
pub const CLIP_FOLLOW_ACTION_SCHEMA_VERSION: u32 = 182;
/// Schema 183 stores which console clips start a random clip from their track's
/// pool. Projects without such a rule keep their previous schema.
pub const CLIP_FOLLOW_POOL_SCHEMA_VERSION: u32 = 183;
/// Schema 184 stores the clips that lead into console scenes. Projects without
/// one keep their previous schema.
pub const SCENE_LEAD_IN_SCHEMA_VERSION: u32 = 184;
/// Schema 181 admits Multiband Dynamics state v2 with per-band enable, solo
/// and mute. Unedited v1 states retain their existing document schema.
pub const MULTIBAND_SWITCHES_SCHEMA_VERSION: u32 = 181;
/// Schema 180 stores the lanes that tracks inside a group write for the group's
/// devices, by track and device. Projects without one keep their previous schema.
pub const GROUP_DEVICE_AUTOMATION_SCHEMA_VERSION: u32 = 180;
/// Schema 179 admits an instrument on a group track, played by the tracks
/// inside. The layout is unchanged: the group is the retained receiver of its
/// source. Projects without one keep their previous schema.
pub const GROUP_INSTRUMENT_SCHEMA_VERSION: u32 = 179;
/// Schema 178 stores the project's automation write style. Only `latch` is
/// written; a missing field, as in every earlier schema, means `touch`, so
/// projects left on touch keep their previous schema.
pub const AUTOMATION_WRITE_STYLE_SCHEMA_VERSION: u32 = 178;
/// Schema 177 retains the existing envelope representation, with one shared
/// resource budget. Smaller inventories keep their previous schema.
pub const DEVICE_AUTOMATION_CAPACITY_SCHEMA_VERSION: u32 = 177;
/// Schema 176 admits repeat placements on section programs too large for
/// ordinary event groups. Existing smaller placements and all prior tables
/// migrate unchanged, using the same clock, placement and event encoding.
pub const AUDIO_SECTION_REPEAT_SCHEMA_VERSION: u32 = 176;
/// Schema 175 allows multiple batches in one section table and preserves
/// separate playback and capture positions for large tables. Earlier tables
/// migrate unchanged. The retained root and event wire layouts are unchanged.
pub const RECONSOLIDATED_AUDIO_SCHEMA_VERSION: u32 = 175;
/// Schema 174 permits more than 16,384 retained roots across consolidated
/// loops. The section encoding is unchanged. Earlier inventories migrate
/// intact in memory and keep their original format until this is needed.
pub const AUDIO_LOOP_CAPACITY_SCHEMA_VERSION: u32 = 174;
/// Schema 173 admits one retained section per Arrangement clip for large
/// consolidated loops. Schemas through 172 keep the 1024-event bound and
/// migrate unchanged in memory. Only larger sequences need the new reader.
pub const AUDIO_LOOP_SECTIONS_SCHEMA_VERSION: u32 = 173;
/// Grain settings use sampler v6. Earlier payloads migrate with grains disabled.
pub const SAMPLER_V6_SCHEMA_VERSION: u32 = 172;
/// Older device payloads default to clock-independent repitch in memory.
pub const SAMPLER_V5_SCHEMA_VERSION: u32 = 171;
/// Older scenes migrate with no timeline and keep their original cell playback.
pub const SCENE_TIMELINE_SCHEMA_VERSION: u32 = 170;
/// Schema 169 uses the existing gain points on a composite's frame clock.
/// Previous groups always had an empty envelope and open unchanged at unity.
pub const GROUPED_GAIN_SCHEMA_VERSION: u32 = 169;
/// Schema 168 adds project tag colors. Older tags
/// keep their sorted labels and automatic colors with an empty palette.
pub const TRACK_TAG_COLORS_SCHEMA_VERSION: u32 = 168;
/// Schema 167 adds an optional RGB variant to clip appearance. Earlier
/// manifests use the unchanged muted and accent variants. Only an explicit
/// color requires the new reader, and opening never rewrites older projects.
pub const CLIP_RGB_SCHEMA_VERSION: u32 = 167;
/// Schema 166 stores the sorted frame positions of L markers. Older projects
/// had session-only markers and migrate to an empty list without a disk write.
pub const REVIEW_MARKERS_SCHEMA_VERSION: u32 = 166;
/// Schema 165 records pattern mode on individual Arrangement and Session MIDI
/// clips. Earlier projects open in piano roll, including clips with trig counts.
/// Only an explicit pattern choice requires the newer reader.
pub const MIDI_PATTERN_MODE_SCHEMA_VERSION: u32 = 165;
/// Schema 164 adds sorted (receive pitch, trig count) pairs to Arrangement
/// and Session MIDI sources. Through 163 there is no authored cycle length.
/// Missing fields migrate in memory to empty settings without inferring cycles
/// from the notes. Only projects with explicit counts require the new reader.
pub const MIDI_PATTERN_LENGTHS_SCHEMA_VERSION: u32 = 164;
/// Schema 163 persists multi-stage pre-instrument MIDI processor chains
/// (more than one entry per track in `track_midi_processors`, up to
/// `hex_project::MAX_MIDI_PROCESSORS_PER_TRACK`) under the
/// `midi_processor_chain` capability. Projects with at most one MIDI processor
/// per track retain their prior minimum schema (Schema 132 when present).
pub const MIDI_PROCESSOR_CHAIN_SCHEMA_VERSION: u32 = 163;
/// Schema 162 persists DAW-wide cross-device (`PeerDevice`) and track/return/main
/// mixer (`Mixer`) modulation route destinations (`daw_wide_modulation` capability).
/// Historical schemas `<= 161` migrate cleanly with no external routes, and
/// projects without DAW-wide modulation routes retain their prior minimum schema.
pub const DAW_WIDE_MODULATION_SCHEMA_VERSION: u32 = 162;
/// Schema 161 persists device modulator banks on Subtractive, Wavetable,
/// Multisample, Drum Rack, VST3 instruments, and track/source MIDI processors
/// (`extended_device_modulation` capability). Historical schemas `<= 160`
/// migrate cleanly, and projects without modulation on these device classes
/// retain their prior minimum schema version.
pub const EXTENDED_DEVICE_MODULATION_SCHEMA_VERSION: u32 = 161;
/// Schema 160 persists the optional project-stored reference track (audio asset
/// reference, level-matching gain trim, active cue slot, and 4 cue/loop slots)
/// under the `reference_track` capability. Historical schemas `<= 159` migrate
/// with `reference_track = None`, and projects without a reference track retain
/// their prior minimum schema version.
pub const REFERENCE_TRACK_SCHEMA_VERSION: u32 = 160;
/// Schema 159 persists non-default (`!= Read`) console automation modes
/// (`Off`, `Touch`, `Latch`, `Write`) for tracks, return buses, and Main
/// (`automation_modes` capability). Historical schemas `<= 158` migrate with
/// every owner in `Read`, and all-`Read` projects retain their prior minimum
/// schema version.
pub const AUTOMATION_MODES_SCHEMA_VERSION: u32 = 159;
/// Sampler v4 persists filter/env, pitch env, mono/legato/glide, choke,
/// ping-pong loop, equal-power crossfade, cubic down-pitch, curved ADSR/hold,
/// source fades, internal LFO, Mod Wheel routing, and trimmed `source_frames`.
/// Projects using only v1/v2/v3 sampler settings stay on their older schema.
pub const SAMPLER_V4_SCHEMA_VERSION: u32 = 158;
/// Rack v5 includes serial pad effects. Earlier racks open with empty chains.
pub const DRUM_PAD_EFFECTS_SCHEMA_VERSION: u32 = 157;
/// Schema 156 adds optional historical section origins to independent console
/// scenes. Older scenes keep their identity and have no alternative origin.
pub const SECTION_ALTERNATIVE_SCHEMA_VERSION: u32 = 156;
/// Schema 155 adds independent authored device snapshots. Older projects
/// migrate to an empty bank and retain their prior minimum version until capture.
pub const TRACK_SOUND_SCHEMA_VERSION: u32 = 155;
/// Schema 154 adds optional review text and resolution to manifest locators.
/// Versions through 153 decode locators with no review and keep their names.
pub const LOCATOR_REVIEW_SCHEMA_VERSION: u32 = 154;
/// Drum rack v4 retains solo and colour. v1-v3 have no flags.
pub const DRUM_PAD_FLAGS_SCHEMA_VERSION: u32 = 153;
/// Drum rack v3 admits all MIDI notes. Existing v1 and v2 racks retain
/// their original slot identities until an explicit edit.
pub const FULL_DRUM_GRID_SCHEMA_VERSION: u32 = 152;
/// Schema 151 retains the v1/v2 rack codec. Schema 150 and earlier admit
/// at most 4096 payload bytes per rack and need no conversion on open.
pub const LARGE_DRUM_RACK_SCHEMA_VERSION: u32 = 151;

/// Older returns migrate as post-fader. Only a pre-fader return requires schema 150.
pub const PRE_FADER_RETURNS_SCHEMA_VERSION: u32 = 150;

/// Schema 149 reserves mark reference zero for output mute intervals. Older
/// schemas only allow nonzero authored mark IDs and migrate unchanged with no
/// active mutes, even for custom labels named "mute". Only active marks opt in.
pub const TRACK_MUTE_MARKS_SCHEMA_VERSION: u32 = 149;

/// Schema 148 adds optional exact file fingerprints for missing-media recovery.
/// Older projects migrate with no fingerprints and retain their original format
/// until a file identity is captured. Earlier readers refuse this capability.
pub const ASSET_FINGERPRINT_SCHEMA_VERSION: u32 = 148;

/// Returns `true` when `version` uses the unified capability-manifest layout
/// (`CAPABILITY_MANIFEST_SCHEMA_VERSION..=NEWEST_SCHEMA_VERSION`).
///
/// Single canonical registry guard shared across encoding, decoding, and file
/// compatibility inspection so adding schema `N + 1` updates only
/// [`NEWEST_SCHEMA_VERSION`] and `schema::manifest::features::SCHEMA_FEATURES`.
pub const fn is_capability_manifest_schema(version: u32) -> bool {
    version >= CAPABILITY_MANIFEST_SCHEMA_VERSION && version <= NEWEST_SCHEMA_VERSION
}
/// Schema147 persists the Main-track mono summing flag (`main_mono` capability)
/// on top of the unified capability manifest layout. Older schema146 readers
/// refuse schema147 cleanly; historical schemas `<= 146` migrate with stereo
/// Main output (`main_mono = false`), and projects with stereo Main keep their
/// oldest compatible schema.
pub const MAIN_MONO_SCHEMA_VERSION: u32 = 147;
/// Schema146 persists track and Main processing-bypass flags
/// (`processing_bypass` capability) on top of the unified capability manifest
/// layout. Older schema145 readers refuse schema146 cleanly; historical
/// schemas `<= 145` migrate with processing active on every track and Main,
/// and projects without processing bypass keep their oldest compatible schema.
pub const PROCESSING_BYPASS_SCHEMA_VERSION: u32 = 146;
/// Schema145 persists locked track/group solo flags (`solo_lock` capability) on
/// top of the unified capability manifest layout. Older schema144 readers refuse
/// schema145 cleanly; historical schemas `<= 144` migrate with no locked solos,
/// and projects without locked solos keep their oldest compatible schema.
pub const SOLO_LOCK_SCHEMA_VERSION: u32 = 145;
/// Schema144 persists optional retained unlooped `loop_range` bounds and looped
/// `repeat_lead_in` offsets on audio clip edits (`audio_clip_loop_lead_in`
/// capability) on top of the unified capability manifest layout. Older
/// schema143 readers refuse schema144 cleanly; historical schemas `<= 143`
/// migrate with `loop_range = None` and `repeat_lead_in = None`, and projects
/// without those fields keep their oldest compatible schema.
pub const AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION: u32 = 144;
/// Schema143 persists optional visual-only group track-count warning limits
/// (`1..=999`, `group_track_limit` capability) on top of the unified capability
/// manifest layout. Older schema142 readers refuse schema143 cleanly;
/// historical schemas `<= 142` migrate with no group track limits (`None`),
/// and projects without group track limits keep their oldest compatible schema.
pub const GROUP_TRACK_LIMIT_SCHEMA_VERSION: u32 = 143;
/// Schema142 persists far-right `out` section device counts on tracks, return
/// tracks, and Main (`device_chain_out_section` capability) on top of the
/// unified capability manifest layout. Older schema141 readers refuse schema142
/// cleanly; historical schemas `<= 141` migrate with zero out-section devices,
/// and projects without out-section devices keep their oldest compatible schema.
pub const DEVICE_CHAIN_OUT_SECTION_SCHEMA_VERSION: u32 = 142;
/// Schema141 persists the optional project-wide meter target gain in dBFS
/// (`project_target_gain` capability) on top of the unified capability manifest
/// layout. Older schema140 readers refuse schema141 cleanly; historical schemas
/// `<= 140` migrate with no target gain (`None`), and projects without a target
/// gain keep their oldest compatible schema.
pub const TARGET_GAIN_SCHEMA_VERSION: u32 = 141;
/// Schema140 persists host-owned device bypass automation lanes (`HostBypass`,
/// `device_bypass_automation` capability) across all device classes on top of
/// the unified capability manifest layout. Older schema139 readers refuse
/// schema140 cleanly, and projects without bypass automation keep their oldest
/// compatible schema.
pub const DEVICE_BYPASS_AUTOMATION_SCHEMA_VERSION: u32 = 140;
/// Schema139 persists bounded opaque CLAP device state envelopes (`hex.clap`,
/// `clap_device_state` capability) on top of the unified capability manifest
/// layout. Older schema138 readers refuse schema139 cleanly, and projects
/// without CLAP device states keep their oldest compatible schema.
pub const CLAP_DEVICE_STATE_SCHEMA_VERSION: u32 = 139;
/// Schema138 persists note-triggered parameter snapshot modulators
/// (`note_snapshots_modulator` capability) on top of the unified capability
/// manifest layout. Older schema137 readers refuse schema138 cleanly, and
/// projects without note-snapshot modulators keep their oldest compatible schema.
pub const NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION: u32 = 138;
/// Schema137 persists project-defined visual mark types (`track_mark_types`
/// capability) and binds each track focal range to a `MarkTypeId` on top of
/// the unified capability manifest layout. Older schema136 readers refuse
/// schema137 cleanly; historical schemas `135..=136` with untyped
/// `track_focal_ranges` migrate explicitly by synthesizing one `"focus"` mark
/// type, and projects without mark types keep their oldest compatible schema.
pub const TRACK_MARK_TYPES_SCHEMA_VERSION: u32 = 137;
/// Schema136 persists non-zero vertical fade endpoint floor gains
/// (`fade_endpoint_floors` capability) on top of the unified capability
/// manifest layout. Older schema135 readers refuse schema136 cleanly, and
/// historical schemas `<= 135` migrate with zero endpoint floors.
pub const FADE_ENDPOINT_FLOORS_SCHEMA_VERSION: u32 = 136;
/// Schema135 persists per-track visual Arrangement focal ranges
/// (`track_focal_ranges` capability) on top of the unified capability
/// manifest layout. Older schema134 readers refuse schema135 cleanly, and
/// historical schemas `<= 134` migrate with empty focal ranges.
pub const TRACK_FOCAL_RANGES_SCHEMA_VERSION: u32 = 135;
/// Schema134 persists automatic first-section lifecycle state
/// (`auto_first_section` capability) on top of the unified capability
/// manifest layout. Older schema133 readers refuse schema134 cleanly, and
/// historical schemas `<= 133` migrate as `AutoFirstSection::Manual`.
pub const AUTO_FIRST_SECTION_SCHEMA_VERSION: u32 = 134;
/// Schema133 adds canonical multi-output device bus routes
/// (`device_output_routes` capability) on top of the unified capability
/// manifest layout. Older schema132 readers refuse schema133 cleanly.
pub const DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION: u32 = 133;
/// Schema132 adds optional per-track pre-instrument native MIDI processors
/// (`midi_processor` capability) on top of the unified capability manifest
/// layout. Older schema131 readers refuse schema132 cleanly.
pub const MIDI_PROCESSOR_SCHEMA_VERSION: u32 = 132;
/// Schema131 adds optional `linked_scene_id` references on Arrangement sections
/// (`linked_scene_placements` capability) on top of the unified capability
/// manifest layout. Older schema130 readers refuse schema131 cleanly.
pub const LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION: u32 = 131;
/// Schema130 adds bounded deterministic next-scene Session follow actions
/// (`session_follow_action` capability) on top of the unified capability
/// manifest layout. Older schema129 readers refuse schema130 cleanly.
pub const SESSION_FOLLOW_ACTION_SCHEMA_VERSION: u32 = 130;
/// Schema129 adds canonical per-track exclusive output routing and In/Auto/Off
/// input monitoring (`track_io_routing` capability) on top of the unified
/// capability manifest layout. Older schema128 readers refuse schema129 cleanly.
pub const TRACK_IO_ROUTING_SCHEMA_VERSION: u32 = 129;
/// Schema128 adds automation curve tension, canonical track mixer automation
/// lanes (balance/pan, mute, return sends), and persisted reversible track
/// freeze (`automation_curves_and_freeze` capability) on top of the unified
/// capability manifest layout. Older schema127 readers refuse schema128 cleanly.
pub const AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION: u32 = 128;
/// Schema127 adds bounded clip MIDI CC/pitch-bend lanes and per-note MPE
/// expression (`midi_expression` capability) on top of the unified capability
/// manifest layout. Older schema126 readers refuse schema127 cleanly.
pub const MIDI_EXPRESSION_SCHEMA_VERSION: u32 = 127;
/// Schema126 consolidates multi-feature projects into a single-pass canonical
/// layout with an explicit sorted capability manifest header. Schema125 is
/// already frozen as [`LARGE_VST3_STATE_SCHEMA_VERSION`].
pub const CAPABILITY_MANIFEST_SCHEMA_VERSION: u32 = 126;
/// Schema125 keeps large opaque VST3 envelopes outside the predecessor document.
pub const LARGE_VST3_STATE_SCHEMA_VERSION: u32 = 125;
/// Schema124 adds event-owned marker forks over an unchanged live source clock.
pub const EVENT_WARP_SOURCE_SCHEMA_VERSION: u32 = 124;
/// Schema123 admits an independent musical event source alongside a finite scope.
pub const SCOPED_MUSICAL_EVENTS_SCHEMA_VERSION: u32 = 123;
/// Schema122 preserves the instance fade's unwrapped destination clock.
pub const OUTER_CLIP_FADE_SCHEMA_VERSION: u32 = 122;
/// Schema121 stores long raw clips with retained inactive Warp settings.
pub const LONG_INACTIVE_WARP_SCHEMA_VERSION: u32 = 121;
/// Schema120 stores bounded long Tones/Texture roots over a valid prior document.
/// Older readers refuse this extension; see `schema::long_granular`.
pub const LONG_GRANULAR_SCHEMA_VERSION: u32 = 120;
/// Full-source long pitch with its retained frame-clock fade.
pub const LONG_PITCH_FADE_SCHEMA_VERSION: u32 = 119;
/// Independent frame-clock audio repeat periods containing silence.
pub const SILENT_REPEAT_SCHEMA_VERSION: u32 = 118;
/// Exact plain pitch of full frame domains beyond the resident transform cap.
pub const LONG_PITCH_SCHEMA_VERSION: u32 = 117;
/// Exact plain reversals of frame domains beyond the resident transform cap.
pub const LONG_REVERSE_SCHEMA_VERSION: u32 = 116;
/// Adds ordered pairs of device automation points at the same beat.
pub const COINCIDENT_AUTOMATION_SCHEMA_VERSION: u32 = 115;
/// Schema114 persists frame-anchored arrangement locators.
pub const ARRANGEMENT_LOCATOR_SCHEMA_VERSION: u32 = 114;
/// Schema113 stores the explicit S-curve laws over a complete prior project.
pub const S_CURVE_FADE_SCHEMA_VERSION: u32 = 113;

/// Schema70 stores an independent original source span for signed musical event placement.
pub const MUSICAL_EVENT_SOURCE_SCHEMA_VERSION: u32 = 70;
/// Schema71 extends the accepted frame extent for sparse one-shot Arrangement
/// event roots. Historical schemas keep the original dense extent contract.
pub const EXTENDED_FRAME_EVENTS_SCHEMA_VERSION: u32 = 71;
/// Schema72 adds canonical track tag assignments to the complete event layout.
pub const TRACK_TAGS_SCHEMA_VERSION: u32 = 72;
/// Schema73 stores a leading silent gate for a finite musical one-shot.
pub const LEADING_AUDIO_ONCE_SCHEMA_VERSION: u32 = 73;
/// Schema74 adds authored Arrangement group output mute ranges.
pub const GROUP_OUTPUT_MUTE_SCHEMA_VERSION: u32 = 74;
/// Schema75 preserves VST3 device envelopes beyond the historical 4 KiB bound.
pub const VST3_STATE_SIZE_SCHEMA_VERSION: u32 = 75;
/// Schema76 persists Follow Interface with its last applied effective rate.
/// Fixed-rate projects keep the oldest compatible schema.
pub const SAMPLE_RATE_MODE_SCHEMA_VERSION: u32 = 76;
/// Class-bound raw VST3 automation targets use a separate required inventory.
pub const VST3_AUTOMATION_SCHEMA_VERSION: u32 = 77;
/// Native Arrangement touch overlays above the original authored envelope.
pub const DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION: u32 = 78;
/// Class-bound raw VST3 touch overlays; schema78 retains its native-only contract.
pub const VST3_AUTOMATION_TOUCH_SCHEMA_VERSION: u32 = 79;
/// Schema80 adds bounded canonical serial-device parent membership.
pub const SERIAL_DEVICE_SCHEMA_VERSION: u32 = 80;
/// Schema81 retains device-local module configuration and source/route identities
/// over the complete prior envelope; older projects migrate with empty banks.
pub const DEVICE_MODULATION_SCHEMA_VERSION: u32 = 81;
/// Schema82 adds a required semantic color on every modulator slot.
pub const MODULATION_SLOT_COLOR_SCHEMA_VERSION: u32 = 82;
/// Schema83 opts in to bound source units with serial native effects.
pub const BOUND_SOURCE_EFFECT_SCHEMA_VERSION: u32 = 83;
/// Schema84 admits newer LFO payloads and retains full slot colors and bound units.
pub const LFO_SHAPE_SCHEMA_VERSION: u32 = 84;
/// Schema85 admits the typed free LFO rate destination in the existing source bank.
pub const LFO_RATE_ROUTE_SCHEMA_VERSION: u32 = 85;
/// Schema86 admits rate assignments to tempo-synced LFO slots.
pub const TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION: u32 = 86;
/// Schema87 admits the Audio Rate source alongside every prior bank configuration.
pub const AUDIO_RATE_MODULATOR_SCHEMA_VERSION: u32 = 87;
/// Native instrument touches retain their exact source role and base read mode.
pub const NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION: u32 = 88;
/// A device touch lane may exceed the original combined point limit.
pub const EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION: u32 = 89;
/// FM4 source banks retain their complete underlying automation envelope.
pub const INSTRUMENT_MODULATION_SCHEMA_VERSION: u32 = 90;
/// Occurrence-owned pressure slots require a reader with the native voice grant.
pub const NOTE_PRESSURE_MODULATOR_SCHEMA_VERSION: u32 = 91;
/// A modulation inventory containing a latched Button source.
pub const BUTTON_MODULATOR_SCHEMA_VERSION: u32 = 92;
/// Schema93 admits the four-output Macro-4 module.
pub const MACRO_FOUR_MODULATOR_SCHEMA_VERSION: u32 = 93;
/// Schema94 requires a reader that can play a loaded Sampler modulation bank.
pub const SAMPLER_MODULATION_SCHEMA_VERSION: u32 = 94;
/// Schema95 admits the two-input Math source.
pub const MATH_MODULATOR_SCHEMA_VERSION: u32 = 95;
/// Schema96 admits the two-output Buttons source.
pub const BUTTONS_MODULATOR_SCHEMA_VERSION: u32 = 96;
/// Schema97 admits the three-input Mix source.
pub const MIX_MODULATOR_SCHEMA_VERSION: u32 = 97;
/// Schema98 admits a note-event Note Counter source.
pub const NOTE_COUNTER_MODULATOR_SCHEMA_VERSION: u32 = 98;
/// Schema100 retains native post-instrument source effect touch rows over the
/// complete prior codec, including modulation and other touch lanes.
pub const NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION: u32 = 100;
/// Schema101 admits the note-triggered Ramp source.
pub const RAMP_MODULATOR_SCHEMA_VERSION: u32 = 101;
/// Schema102 preserves source effect touches around a schema101 Ramp bank.
pub const SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION: u32 = 102;
/// Schema103 admits the note-off AHD source.
pub const AHD_RELEASE_MODULATOR_SCHEMA_VERSION: u32 = 103;
/// Schema104 preserves recorded source effect touches with an AHD bank.
pub const SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION: u32 = 104;
/// Schema105 admits the receiving-instrument ADSR source.
pub const ADSR_MODULATOR_SCHEMA_VERSION: u32 = 105;
/// Schema106 preserves recorded source effect touches with an ADSR bank.
pub const SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION: u32 = 106;
/// Schema107 admits the signed Steps provider.
pub const STEPS_MODULATOR_SCHEMA_VERSION: u32 = 107;
/// Schema108 preserves recorded source effect touches with a Steps bank.
pub const SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION: u32 = 108;
/// Schema109 admits Arrangement-synced Steps alongside free-running patterns.
pub const ARRANGEMENT_STEPS_SCHEMA_VERSION: u32 = 109;
/// Schema110 preserves recorded source effect touches with Arrangement Steps.
pub const SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION: u32 = 110;
/// Schema111 admits playable mutable Vector modulation banks.
pub const OPERATOR_MODULATION_SCHEMA_VERSION: u32 = 111;
/// Schema112 preserves recorded source effect touches with a Vector bank.
pub const SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION: u32 = 112;

/// Older readers rejected documents above this size. This is compatibility
/// metadata for overwrite consent, never an admission limit for this reader.
pub const LEGACY_READER_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;
/// Largest project document this build writes or opens. Valid projects stay far
/// below it: the largest contributors are names (tracks, scenes, clips, devices
/// at up to 1 KiB each, at most six JSON bytes per escaped byte), asset paths
/// and the variable-length note and automation inventories. Asset paths have no separate model
/// bound, so this is a declared admission limit rather than a computed maximum.
/// Encoding refuses a larger document, so hex never saves a project it would
/// then refuse to open; reading refuses a wrong or sparse multi-gigabyte file
/// before allocating for it.
pub const MAX_PROJECT_DOCUMENT_BYTES: usize = hex_project::MAX_PROJECT_DOCUMENT_BYTES;
