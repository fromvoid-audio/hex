use crate::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Default headroom target gain (dBFS) when a user enables a project target.
pub const DEFAULT_TARGET_GAIN_DB: f32 = -6.0;
/// Minimum valid project target gain in dBFS.
pub const MIN_TARGET_GAIN_DB: f32 = -60.0;
/// Maximum valid project target gain in dBFS.
pub const MAX_TARGET_GAIN_DB: f32 = 0.0;

/// Validate a project target gain in dBFS (`-60.0..=0.0`, finite), normalizing `-0.0` to `0.0`.
pub fn validate_target_gain_db(target_db: f32) -> Result<f32, Invalid> {
    if !target_db.is_finite() || !(MIN_TARGET_GAIN_DB..=MAX_TARGET_GAIN_DB).contains(&target_db) {
        return Err(Invalid(
            "project target gain must be finite and within -60..0 db",
        ));
    }
    Ok(if target_db == 0.0 { 0.0 } else { target_db })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub(crate) track_sounds: Arc<Vec<crate::TrackSound>>,
    pub(crate) aliases: Arc<clip_alias::ClipAliases>,
    pub(crate) native_sources: CowContent<Vec<NativeSource>>,
    pub(crate) arrangement_sections: CowContent<Vec<ArrangementSection>>,
    pub(crate) auto_first_section: AutoFirstSection,
    pub(crate) review_markers: std::sync::Arc<Vec<u64>>,
    pub(crate) arrangement_locators: std::sync::Arc<Vec<ArrangementLocator>>,
    pub(crate) tag_colors:
        std::sync::Arc<std::collections::BTreeMap<crate::TrackTag, crate::ElementColor>>,
    pub(crate) mark_types: std::sync::Arc<Vec<MarkType>>,
    pub(crate) tuning: hex_tuning::ProjectTuning,
    pub(crate) routing: CowContent<Vec<ReturnFeed>>,
    pub(crate) audio_feeds: CowContent<Vec<AudioFeed>>,
    pub(crate) midi_routes: CowContent<Vec<MidiRoute>>,
    pub(crate) sidechains: CowContent<Vec<SidechainRoute>>,
    pub(crate) device_output_routes: CowContent<Vec<DeviceOutputRoute>>,
    pub(crate) import_provenance: Option<ImportProvenance>,
    pub(crate) sample_rate: u32,
    pub(crate) sample_rate_mode: SampleRateMode,
    pub(crate) next_id: u64,
    pub(crate) assets: CowContent<BTreeMap<AssetId, Asset>>,
    pub(crate) tracks: CowContent<Vec<Track>>,
    pub(crate) returns: CowContent<Vec<ReturnTrack>>,
    pub(crate) session: CowContent<SessionGrid>,
    pub(crate) loop_region: Option<LoopRegion>,
    pub(crate) master_gain: f32,
    pub(crate) target_gain_db: Option<f32>,
    /// How a released control ends an automation take. A project preference:
    /// see [`crate::Editor::set_automation_write_style`].
    pub(crate) automation_write_style: crate::AutomationWriteStyle,
    pub(crate) groove_pool: crate::GroovePool,
    pub(crate) metronome_settings: crate::MetronomeSettings,
    pub(crate) scene_metronome: Option<crate::SceneMetronome>,
    pub(crate) parameter_reader: crate::track_device_automation::InstalledReader,
    pub(crate) main_devices: CowContent<Vec<Device>>,
    /// Number of trailing devices in `main_devices` assigned to the far-right `out` section.
    pub(crate) main_out_device_count: usize,
    /// When true, all devices on the Main track are bypassed while preserving
    /// each device's individual bypass switch for dry master auditioning.
    pub(crate) main_processing_bypassed: bool,
    /// When true, the Main track sums stereo output (`0.5 * (L + R)`) to mono
    /// at the post-device master output stage.
    pub(crate) main_mono: bool,
    /// Console automation mode of the Main bus (`Off`/`Read`/`Touch`/`Latch`/`Write`).
    pub(crate) main_automation_mode: crate::AutomationMode,
    /// Optional project-stored reference track for A/B monitoring and spectrum comparison.
    pub(crate) reference_track: Option<Box<crate::ReferenceTrack>>,
    pub(crate) tempo_map: Arc<TempoMap>,
    pub(crate) meter_map: Arc<MeterMap>,
    /// Assets whose media was missing when the project opened. This is runtime
    /// availability, never saved: snapshots exclude it and reopening re-detects
    /// missing files. History clones carry it, so an edit that relinks an asset
    /// can undo back to offline. See [`Project::with_offline_assets`].
    pub(crate) offline_assets: CowContent<BTreeSet<AssetId>>,
}
impl Project {
    pub fn new(sample_rate: u32) -> Result<Self, Invalid> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(Invalid("project sample rate must be 8000..192000 hz"));
        }
        Ok(Self {
            aliases: Arc::default(),
            native_sources: CowContent::default(),
            arrangement_sections: Default::default(),
            auto_first_section: AutoFirstSection::Manual,
            track_sounds: Default::default(),
            review_markers: Default::default(),
            arrangement_locators: Default::default(),
            tag_colors: Default::default(),
            mark_types: Default::default(),
            tuning: hex_tuning::ProjectTuning::default(),
            routing: CowContent::default(),
            audio_feeds: CowContent::default(),
            midi_routes: CowContent::default(),
            sidechains: CowContent::default(),
            device_output_routes: CowContent::default(),
            sample_rate,
            sample_rate_mode: SampleRateMode::Fixed,
            next_id: 1,
            import_provenance: None,
            assets: CowContent::default(),
            tracks: CowContent::default(),
            returns: CowContent::default(),
            session: CowContent::default(),
            loop_region: None,
            master_gain: 1.0,
            target_gain_db: None,
            automation_write_style: Default::default(),
            groove_pool: Default::default(),
            metronome_settings: Default::default(),
            scene_metronome: None,
            parameter_reader: Default::default(),
            main_devices: CowContent::default(),
            main_out_device_count: 0,
            main_processing_bypassed: false,
            main_mono: false,
            main_automation_mode: crate::AutomationMode::Read,
            reference_track: None,
            tempo_map: TempoMap::constant(sample_rate, Tempo::new(120_000_000)?)?.into(),
            meter_map: Arc::new(MeterMap::common_time()),
            offline_assets: Default::default(),
        })
    }
    /// Project-saved tuning and audition settings; no local library identity.
    pub fn tuning(&self) -> hex_tuning::ProjectTuning {
        self.tuning
    }

    /// Compare every canonical field except project tuning without cloning metadata.
    /// Used by prepared tuning publications; it does not authorize playback itself.
    pub fn same_except_tuning(&self, other: &Self) -> bool {
        self.loop_region == other.loop_region && self.same_except_tuning_and_loop(other)
    }

    /// The saved loop is the same range, switched on or off. All other
    /// authored state must match, including tuning and automation.
    pub fn differs_only_by_loop_toggle(&self, other: &Self) -> bool {
        self.loop_region
            .zip(other.loop_region)
            .is_some_and(|(a, b)| {
                a.enabled() != b.enabled() && a.start() == b.start() && a.end() == b.end()
            })
            && self.tuning == other.tuning
            && self.same_except_tuning_and_loop(other)
    }

    fn same_except_tuning_and_loop(&self, other: &Self) -> bool {
        let Self {
            aliases,
            native_sources,
            arrangement_sections,
            auto_first_section,
            track_sounds,
            review_markers,
            arrangement_locators,
            tag_colors,
            mark_types,
            tuning: _,
            routing,
            audio_feeds,
            midi_routes,
            sidechains,
            device_output_routes,
            import_provenance,
            sample_rate,
            sample_rate_mode,
            next_id,
            assets,
            tracks,
            returns,
            session,
            loop_region: _,
            master_gain,
            target_gain_db,
            automation_write_style,
            groove_pool,
            metronome_settings,
            scene_metronome,
            parameter_reader: _,
            main_devices,
            main_out_device_count,
            main_processing_bypassed,
            main_mono,
            main_automation_mode,
            reference_track,
            tempo_map,
            meter_map,
            offline_assets,
        } = self;
        aliases == &other.aliases
            && native_sources == &other.native_sources
            && arrangement_sections == &other.arrangement_sections
            && auto_first_section == &other.auto_first_section
            && track_sounds == &other.track_sounds
            && review_markers == &other.review_markers
            && arrangement_locators == &other.arrangement_locators
            && tag_colors == &other.tag_colors
            && mark_types == &other.mark_types
            && routing == &other.routing
            && audio_feeds == &other.audio_feeds
            && midi_routes == &other.midi_routes
            && sidechains == &other.sidechains
            && device_output_routes == &other.device_output_routes
            && import_provenance == &other.import_provenance
            && sample_rate == &other.sample_rate
            && sample_rate_mode == &other.sample_rate_mode
            && next_id == &other.next_id
            && assets == &other.assets
            && tracks == &other.tracks
            && returns == &other.returns
            && session == &other.session
            && main_devices == &other.main_devices
            && main_out_device_count == &other.main_out_device_count
            && main_processing_bypassed == &other.main_processing_bypassed
            && main_mono == &other.main_mono
            && main_automation_mode == &other.main_automation_mode
            && reference_track == &other.reference_track
            && master_gain == &other.master_gain
            && target_gain_db == &other.target_gain_db
            && automation_write_style == &other.automation_write_style
            && groove_pool == &other.groove_pool
            && metronome_settings == &other.metronome_settings
            && scene_metronome == &other.scene_metronome
            && tempo_map == &other.tempo_map
            && meter_map == &other.meter_map
            && offline_assets == &other.offline_assets
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Install the Sine that tracks played implicitly in schema versions that
    /// predate the canonical slot. Hex no longer has Sine, so opening the project
    /// then removes it and names the tracks. New schema data must preserve
    /// `None` as an intentional silent slot and must not call this migration.
    pub fn install_legacy_default_instruments(&mut self) -> Result<(), Invalid> {
        let missing = self
            .tracks
            .iter()
            .filter(|track| track.instrument.is_none())
            .count();
        if missing == 0 {
            return Ok(());
        }
        let total_devices = crate::returns::device_count(self)?;
        if total_devices
            .checked_add(missing)
            .ok_or(Invalid("device count overflow"))?
            > MAX_DEVICES
        {
            return Err(Invalid("project device limit reached"));
        }
        if self
            .native_sources
            .len()
            .checked_add(missing)
            .is_none_or(|n| n > MAX_NATIVE_SOURCES)
            || missing
                .checked_mul(2)
                .and_then(|n| u64::try_from(n).ok())
                .and_then(|n| self.next_id.checked_add(n))
                .is_none()
        {
            return Err(Invalid(
                "legacy instrument source identities exceed project limits",
            ));
        }
        let state = hex_lattice_contract::NativeDeviceState::new(
            hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.sine"),
            1,
            Vec::new(),
        )
        .map_err(|_| Invalid("could not construct legacy instrument state"))?;
        let targets: Vec<_> = self
            .tracks
            .iter()
            .filter(|t| t.instrument.is_none())
            .map(|t| t.id)
            .collect();
        for track in targets {
            self.apply(Command::from(crate::DeviceCommand::InsertInstrument {
                track,
                state: state.clone(),
            }))?;
        }
        Ok(())
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }
    /// Return tracks are stored in pinned display order.
    pub fn return_tracks(&self) -> &[ReturnTrack] {
        &self.returns
    }
    pub fn session(&self) -> &SessionGrid {
        &self.session
    }
    pub fn scenes(&self) -> &[Scene] {
        &self.session.scenes
    }
    pub fn session_cells(&self) -> &[SessionCell] {
        &self.session.cells
    }
    pub fn session_cell(&self, track: TrackId, scene: SceneId) -> Option<&SessionCellContent> {
        self.session
            .cells
            .iter()
            .find(|cell| cell.track == track && cell.scene == scene)
            .map(|cell| &cell.content)
    }
    pub fn session_midi_clip(&self, id: ClipId) -> Option<&SessionMidiClip> {
        self.session
            .cells
            .iter()
            .find_map(|cell| match &cell.content {
                SessionCellContent::Midi(clip) if clip.id == id => Some(clip),
                _ => None,
            })
    }
    pub fn session_audio_clip(&self, id: ClipId) -> Option<&SessionAudioClip> {
        self.session
            .cells
            .iter()
            .find_map(|cell| match &cell.content {
                SessionCellContent::Audio(clip) if clip.id() == id => Some(clip),
                _ => None,
            })
    }
    pub fn midi_source(&self, id: ClipId) -> Option<&MidiSource> {
        self.midi_clip(id)
            .map(MidiClip::source)
            .or_else(|| self.session_midi_clip(id).map(SessionMidiClip::source))
    }
    pub fn loop_region(&self) -> Option<LoopRegion> {
        self.loop_region
    }
    /// Effect-only singleton Main chain; never a regular track or clip destination.
    pub fn main_devices(&self) -> &[Device] {
        &self.main_devices
    }
    /// Number of trailing Main effects assigned to the far-right `out` section.
    pub fn main_out_device_count(&self) -> usize {
        self.main_out_device_count.min(self.main_devices.len())
    }
    /// Index in [`Project::main_devices`] where the `out` section begins.
    pub fn main_out_section_start(&self) -> usize {
        self.main_devices
            .len()
            .saturating_sub(self.main_out_device_count())
    }
    /// Effects in the requested section of the singleton Main bus.
    pub fn main_section_devices(&self, section: DeviceChainSection) -> &[Device] {
        let split = self.main_out_section_start();
        match section {
            DeviceChainSection::Main => &self.main_devices[..split],
            DeviceChainSection::Out => &self.main_devices[split..],
        }
    }
    /// Number of trailing effects in the `out` section for `owner`.
    pub fn chain_out_device_count(&self, owner: DeviceChainOwner) -> Option<usize> {
        match owner {
            DeviceChainOwner::Track(id) => self.track(id).map(Track::out_device_count),
            DeviceChainOwner::Return(id) => self
                .returns
                .iter()
                .find(|r| r.id == id)
                .map(ReturnTrack::out_device_count),
            DeviceChainOwner::Main => Some(self.main_out_device_count()),
        }
    }
    /// Section that owns `id` inside `owner`, if present.
    pub fn device_section(
        &self,
        owner: DeviceChainOwner,
        id: DeviceId,
    ) -> Option<DeviceChainSection> {
        match owner {
            DeviceChainOwner::Track(track) => self.track(track)?.device_section(id),
            DeviceChainOwner::Return(ret) => self
                .returns
                .iter()
                .find(|r| r.id == ret)?
                .device_section(id),
            DeviceChainOwner::Main => {
                let index = self.main_devices.iter().position(|d| d.id == id)?;
                Some(if index >= self.main_out_section_start() {
                    DeviceChainSection::Out
                } else {
                    DeviceChainSection::Main
                })
            }
        }
    }
    /// True when any group track carries a visual track-count warning limit.
    pub fn has_group_track_limits(&self) -> bool {
        self.tracks.iter().any(|t| t.group_track_limit().is_some())
    }

    /// True when any track carries a locked solo.
    pub fn has_solo_locked_tracks(&self) -> bool {
        self.tracks.iter().any(|t| t.solo_locked())
    }

    /// True when all devices on the Main track are bypassed for dry auditioning.
    pub fn main_processing_bypassed(&self) -> bool {
        self.main_processing_bypassed
    }

    pub fn main_mono(&self) -> bool {
        self.main_mono
    }

    /// True when any track or the Main track has processing bypassed.
    pub fn has_processing_bypass(&self) -> bool {
        self.main_processing_bypassed || self.tracks.iter().any(|t| t.processing_bypassed())
    }

    /// True when any track, return track, or Main chain holds at least one `out` device.
    pub fn has_out_section_devices(&self) -> bool {
        self.main_out_device_count() > 0
            || self.tracks.iter().any(|t| t.out_device_count() > 0)
            || self.returns.iter().any(|r| r.out_device_count() > 0)
    }

    /// Linear master output gain in the inclusive range 0..=2.
    pub fn master_gain(&self) -> f32 {
        self.master_gain
    }

    /// Optional project-wide meter headroom target in dBFS (`-60.0..=0.0`).
    /// Visual metering reference only; does not alter audio rendering.
    pub fn target_gain_db(&self) -> Option<f32> {
        self.target_gain_db
    }

    /// Whether automation recording stops on release or holds until Stop.
    pub fn automation_write_style(&self) -> crate::AutomationWriteStyle {
        self.automation_write_style
    }
    /// Sound and level used when the transport metronome is enabled.
    pub fn metronome_settings(&self) -> crate::MetronomeSettings {
        self.metronome_settings
    }

    /// The project's frozen metronome, independent of its original scene.
    pub fn scene_metronome(&self) -> Option<&crate::SceneMetronome> {
        self.scene_metronome.as_ref()
    }

    /// Canonical piecewise-constant tempo map. Global tempo edits preserve
    /// musical onsets; each audio clip retains its own source-processing clock.
    pub fn tempo_map(&self) -> &TempoMap {
        &self.tempo_map
    }
    /// Retain the current tempo map for control-side views across project edits.
    pub fn shared_tempo_map(&self) -> Arc<TempoMap> {
        Arc::clone(&self.tempo_map)
    }
    /// Canonical meter map used for bar/beat display and snapping.
    pub fn meter_map(&self) -> &MeterMap {
        &self.meter_map
    }
    pub fn assets(&self) -> impl Iterator<Item = &Asset> {
        self.assets.values()
    }
    pub fn asset(&self, id: AssetId) -> Option<&Asset> {
        self.assets.get(&id)
    }

    /// Relocate media in a document image. Only paths change, so asset
    /// identities, source facts, and offline status remain valid.
    pub fn with_asset_paths(
        mut self,
        paths: impl IntoIterator<Item = (AssetId, PathBuf)>,
    ) -> Result<Self, Invalid> {
        for (id, path) in paths {
            if path.as_os_str().is_empty() {
                return Err(Invalid("media needs a path"));
            }
            let asset = self
                .assets
                .get_mut(&id)
                .ok_or(Invalid("media path refers to an unknown asset"))?;
            asset.path = path;
        }
        Ok(self)
    }

    /// Attach exact file identities to the save projection without editing live media paths.
    pub fn with_asset_fingerprints(
        mut self,
        fingerprints: impl IntoIterator<Item = (AssetId, crate::AssetFingerprint)>,
    ) -> Result<Self, Invalid> {
        for (id, fingerprint) in fingerprints {
            let asset = self
                .assets
                .get_mut(&id)
                .ok_or(Invalid("media fingerprint refers to an unknown asset"))?;
            asset.source_fingerprint = Some(fingerprint);
        }
        Ok(self)
    }

    /// Whether the asset's media was missing at open; its clips play silence.
    pub fn asset_offline(&self, id: AssetId) -> bool {
        self.offline_assets.contains(&id)
    }

    pub fn offline_assets(&self) -> impl Iterator<Item = AssetId> + '_ {
        self.offline_assets.iter().copied()
    }

    /// Mark assets whose media is missing as offline before the project is
    /// published. Ordinary file assets (Arrangement clips or unused) and
    /// device-original sources (e.g. Sampler / Drum Rack) may be offline and
    /// play silence until relinked in place; Session-grid audio cells still
    /// need their media, so they are refused. Paths, devices, and clips are kept.
    pub fn with_offline_assets(
        mut self,
        ids: impl IntoIterator<Item = AssetId>,
    ) -> Result<Self, Invalid> {
        let mut missing = BTreeSet::new();
        for id in ids {
            self.assets
                .get(&id)
                .ok_or(Invalid("offline media refers to an unknown asset"))?;
            missing.insert(id);
        }
        if !missing.is_empty() {
            self.validate_offline_references(&missing)?;
            self.offline_assets.append(&mut missing);
        }
        Ok(self)
    }
    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }
    /// Look up an audio clip. MIDI clips use `midi_clip` even though ClipIds share
    /// the same global identifier space.
    pub fn clip(&self, id: ClipId) -> Option<&Clip> {
        self.tracks
            .iter()
            .flat_map(Track::clips)
            .find(|c| c.id == id)
    }
    pub fn midi_clip(&self, id: ClipId) -> Option<&MidiClip> {
        self.tracks
            .iter()
            .flat_map(Track::midi_clips)
            .find(|c| c.id == id)
    }
    pub fn midi_note(&self, id: NoteId) -> Option<&MidiNote> {
        self.tracks
            .iter()
            .flat_map(Track::midi_clips)
            .flat_map(MidiClip::notes)
            .find(|n| n.id == id)
            .or_else(|| {
                self.session
                    .cells
                    .iter()
                    .find_map(|cell| match &cell.content {
                        SessionCellContent::Midi(clip) => {
                            clip.source.notes().iter().find(|note| note.id == id)
                        }
                        SessionCellContent::Audio(_) => None,
                        SessionCellContent::Stop => None,
                    })
            })
    }
    /// Next never-used project identity; opaque device editors reserve IDs
    /// with a compare-and-replace command, never by mutating this cursor.
    pub fn next_identity(&self) -> u64 {
        self.next_id
    }

    /// Inspect the next canonical `AssetId` that an immediate prepared import
    /// will allocate without advancing project identity state.
    pub fn peek_next_asset_id(&self) -> Result<AssetId, Invalid> {
        if self.next_id == 0 || self.next_id.checked_add(1).is_none() {
            return Err(Invalid("project id space exhausted"));
        }
        Ok(AssetId(self.next_id))
    }

    pub(crate) fn allocate_id(&mut self) -> Result<u64, Invalid> {
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or(Invalid("project id space exhausted"))?;
        Ok(id)
    }
    pub(crate) fn allocate_id_range(&mut self, count: usize) -> Result<(u64, u64), Invalid> {
        let count = u64::try_from(count).map_err(|_| Invalid("project id space exhausted"))?;
        if count == 0 {
            return Err(Invalid("project id range must not be empty"));
        }
        let first = self.next_id;
        let next = first
            .checked_add(count)
            .ok_or(Invalid("project id space exhausted"))?;
        let last = next - 1;
        self.next_id = next;
        Ok((first, last))
    }
    pub(crate) fn track_mut(&mut self, id: TrackId) -> Result<&mut Track, Invalid> {
        self.tracks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or(Invalid("track no longer exists"))
    }
    /// Mutate authored device state at its canonical owner; a retained source
    /// update replaces every immutable binding only after the edit succeeds.
    pub(crate) fn edit_device(
        &mut self,
        id: DeviceId,
        edit: impl FnOnce(&mut Device) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        if let Some(source) = self
            .native_sources
            .iter()
            .find(|s| s.devices().any(|d| d.id() == id))
            .map(NativeSource::id)
        {
            return self.edit_source_device(source, id, edit);
        }
        if let Some(track_index) = self
            .tracks
            .iter()
            .position(|track| track.owned_devices().any(|device| device.id == id))
        {
            let device = self.tracks[track_index]
                .owned_devices_mut()
                .find(|device| device.id == id)
                .ok_or(Invalid("device no longer exists"))?;
            return edit(device);
        }
        if let Some(return_index) = self
            .returns
            .iter()
            .position(|bus| bus.devices.iter().any(|device| device.id == id))
        {
            let device = self.returns[return_index]
                .devices
                .iter_mut()
                .find(|device| device.id == id)
                .ok_or(Invalid("device no longer exists"))?;
            return edit(device);
        }
        if let Some(main_index) = self.main_devices.iter().position(|device| device.id == id) {
            return edit(&mut self.main_devices[main_index]);
        }
        Err(Invalid("device no longer exists"))
    }
    pub(crate) fn clip_mut(&mut self, id: ClipId) -> Result<&mut Clip, Invalid> {
        self.tracks
            .iter_mut()
            .find_map(|track| track.audio_clip_mut(id))
            .ok_or(Invalid("clip no longer exists"))
    }
    pub(crate) fn audio_clips_mut(&mut self, id: TrackId) -> Result<&mut Vec<Clip>, Invalid> {
        Ok(&mut self.track_mut(id)?.content.audio_clips)
    }
    pub(crate) fn midi_clips_mut(&mut self, clip: ClipId) -> Result<&mut Vec<MidiClip>, Invalid> {
        let index = self
            .tracks
            .iter()
            .position(|track| track.midi_clips().iter().any(|item| item.id == clip))
            .ok_or(Invalid("midi clip no longer exists"))?;
        Ok(&mut self.tracks[index].content.midi_clips)
    }
    pub(crate) fn midi_source_mut(&mut self, id: ClipId) -> Result<&mut MidiSource, Invalid> {
        if let Some(clip) = self
            .tracks
            .iter_mut()
            .find_map(|track| track.midi_clip_mut(id))
        {
            return Ok(Arc::make_mut(&mut clip.source));
        }
        self.session
            .cells
            .iter_mut()
            .find_map(|cell| match &mut cell.content {
                SessionCellContent::Midi(clip) if clip.id == id => {
                    Some(std::sync::Arc::make_mut(&mut clip.source))
                }
                _ => None,
            })
            .ok_or(Invalid("midi source no longer exists"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_toggle_equality_keeps_other_edits_and_tuning_publications_separate() {
        let mut a = Project::new(48000).unwrap();
        a.loop_region = Some(LoopRegion::new(20, 40, false).unwrap());
        let mut b = a.clone();
        assert!(!a.differs_only_by_loop_toggle(&b));
        b.loop_region = Some(LoopRegion::new(20, 40, true).unwrap());
        assert!(a.differs_only_by_loop_toggle(&b));
        assert!(!a.same_except_tuning(&b));
        b.master_gain = 0.25;
        assert!(!a.differs_only_by_loop_toggle(&b));
        b.master_gain = a.master_gain;
        b.loop_region = Some(LoopRegion::new(21, 40, true).unwrap());
        assert!(!a.differs_only_by_loop_toggle(&b));
    }

    #[test]
    fn target_gain_validates_bounds_and_normalizes_negative_zero() {
        assert_eq!(validate_target_gain_db(DEFAULT_TARGET_GAIN_DB), Ok(-6.0));
        assert_eq!(validate_target_gain_db(MIN_TARGET_GAIN_DB), Ok(-60.0));
        assert_eq!(
            validate_target_gain_db(-0.0).map(f32::to_bits),
            Ok(0.0_f32.to_bits())
        );
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -60.1, 0.1, 6.0] {
            assert!(validate_target_gain_db(invalid).is_err());
        }
    }

    #[test]
    fn target_gain_command_round_trips_history_and_snapshot() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        assert_eq!(editor.project().target_gain_db(), None);

        // No-op when already unset leaves history untouched.
        editor
            .execute(Command::from(TrackCommand::SetTargetGain {
                target_db: None,
            }))
            .unwrap();
        assert!(!editor.can_undo());

        // Setting -6.0 dB creates a single undoable step.
        editor
            .execute(Command::from(TrackCommand::SetTargetGain {
                target_db: Some(-6.0),
            }))
            .unwrap();
        assert_eq!(editor.project().target_gain_db(), Some(-6.0));
        assert!(editor.can_undo());

        // Setting the exact same value is a no-op.
        let before = editor.project().clone();
        editor
            .execute(Command::from(TrackCommand::SetTargetGain {
                target_db: Some(-6.0),
            }))
            .unwrap();
        assert_eq!(editor.project(), &before);

        // Snapshot round-trip preserves target gain and rejects invalid values.
        let mut snap = editor.project().snapshot();
        assert_eq!(snap.target_gain_db, Some(-6.0));
        let restored = Project::from_snapshot(snap.clone()).unwrap();
        assert_eq!(restored.target_gain_db(), Some(-6.0));
        snap.target_gain_db = Some(3.0);
        assert!(Project::from_snapshot(snap).is_err());

        // Invalid command refuses without mutating canonical state.
        assert!(
            editor
                .execute(Command::from(TrackCommand::SetTargetGain {
                    target_db: Some(f32::NAN),
                }))
                .is_err()
        );
        assert_eq!(editor.project().target_gain_db(), Some(-6.0));

        // Undo and redo restore prior target gain values.
        editor.undo();
        assert_eq!(editor.project().target_gain_db(), None);
        editor.redo();
        assert_eq!(editor.project().target_gain_db(), Some(-6.0));

        // Clearing back to None is undoable.
        editor
            .execute(Command::from(TrackCommand::SetTargetGain {
                target_db: None,
            }))
            .unwrap();
        assert_eq!(editor.project().target_gain_db(), None);
        editor.undo();
        assert_eq!(editor.project().target_gain_db(), Some(-6.0));
    }
}
