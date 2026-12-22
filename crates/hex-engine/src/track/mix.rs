//! Solo selection and per-track stereo mix projection.

use crate::{Frame, Invalid};

/// Bounded solo projection for one immutable canonical track inventory.
///
/// Locked solo acts as a persistent solo base per group/track: regular solo on
/// a descendant narrows that locked ancestor so its children can be audited,
/// while locked groups without a regular-soloed descendant stay fully active
/// alongside regular solos in other groups. Group ancestors of any effectively
/// soloed track remain audible — overriding explicit mute on those ancestor
/// group heads so soloed children still play through the group's processing
/// chain — and a soloed group includes its unmuted descendants. Soloed buses
/// also include unmuted tracks routed exclusively into them. Downstream buses pass
/// the selected signal without adding local clips or overriding bus mute. Shared-source
/// receiver ancestors are admitted without enabling receiver-local content.
/// Un-soloed, non-muted tracks that feed an active sidechain key (directly or
/// through a solo-silenced upstream bus) are marked `sidechain_key_only` so
/// their post-fader signal still drives downstream sidechain detectors while
/// staying silent on audible outputs. No authored mute or solo flags are
/// changed.
pub(crate) struct TrackSoloSelection {
    pub(crate) any: bool,
    effective_solo: [bool; hex_project::MAX_TRACKS],
    overrides_mute: [bool; hex_project::MAX_TRACKS],
    route_only: [bool; hex_project::MAX_TRACKS],
    pub(crate) selected: [bool; hex_project::MAX_TRACKS],
    pub(crate) sidechain_key_only: [bool; hex_project::MAX_TRACKS],
}
impl TrackSoloSelection {
    pub(crate) fn effectively_soloed(&self, index: usize) -> Result<bool, Invalid> {
        self.effective_solo
            .get(index)
            .copied()
            .ok_or(Invalid("solo projection track is missing"))
    }

    pub(crate) fn overrides_mute(&self, index: usize) -> Result<bool, Invalid> {
        self.overrides_mute
            .get(index)
            .copied()
            .ok_or(Invalid("solo projection track is missing"))
    }

    pub(crate) fn prepare(project: &hex_project::Project) -> Self {
        let tracks = project.tracks();
        let any = tracks
            .iter()
            .any(|track| track.soloed() || track.solo_locked());
        let mut effective_solo = [false; hex_project::MAX_TRACKS];
        let mut overrides_mute = [false; hex_project::MAX_TRACKS];
        let mut route_only = [false; hex_project::MAX_TRACKS];
        let mut selected = [false; hex_project::MAX_TRACKS];
        let mut sidechain_key_only = [false; hex_project::MAX_TRACKS];
        if !any {
            return Self {
                any,
                effective_solo,
                overrides_mute,
                route_only,
                selected,
                sidechain_key_only,
            };
        }
        // Canonical tracks are bounded and their parent IDs have already been
        // validated. Resolve indices once before walking at most the inventory.
        let mut parents = [None; hex_project::MAX_TRACKS];
        for (index, track) in tracks.iter().enumerate() {
            parents[index] = track
                .parent_group()
                .and_then(|id| tracks.iter().position(|candidate| candidate.id() == id));
        }
        // Regular solo inside a locked-soloed group narrows that ancestor group
        // so its children can be audited individually, while unrelated locked
        // groups remain active alongside the regular solo.
        let mut has_regular_solo_descendant = [false; hex_project::MAX_TRACKS];
        for (index, track) in tracks.iter().enumerate() {
            if !track.soloed() {
                continue;
            }
            let mut cursor = parents[index];
            for _ in 0..tracks.len() {
                let Some(current) = cursor else {
                    break;
                };
                has_regular_solo_descendant[current] = true;
                cursor = parents[current];
            }
        }
        for (index, track) in tracks.iter().enumerate() {
            effective_solo[index] =
                track.soloed() || (track.solo_locked() && !has_regular_solo_descendant[index]);
        }
        for index in 0..tracks.len() {
            let mut cursor = Some(index);
            for _ in 0..tracks.len() {
                let Some(current) = cursor else {
                    break;
                };
                if effective_solo[current] {
                    selected[index] = true;
                }
                if effective_solo[index] {
                    selected[current] = true;
                    overrides_mute[current] = true;
                }
                cursor = parents[current];
            }
        }
        // A group opened only to pass a soloed child must not admit siblings.
        // Follow dry outputs to an actual solo, keeping input mutes intact.
        let track_index =
            |id: hex_project::TrackId| tracks.iter().position(|candidate| candidate.id() == id);
        let mut effective_target = parents;
        let mut has_track_output = false;
        for (index, track) in tracks.iter().enumerate() {
            use hex_project::TrackOutputDestination;
            effective_target[index] = match track.output_destination() {
                TrackOutputDestination::Default => parents[index],
                TrackOutputDestination::Track(id) => {
                    has_track_output = true;
                    track_index(id)
                }
                _ => None,
            };
        }
        if has_track_output {
            for (index, included) in selected[..tracks.len()].iter_mut().enumerate() {
                let mut cursor = effective_target[index];
                for _ in 0..tracks.len() {
                    let Some(target) = cursor else { break };
                    if effective_solo[target] {
                        *included = true;
                        break;
                    }
                    cursor = effective_target[target];
                }
            }
        }
        // Source contributors are ordinary tracks. Their own selected flags
        // remain unchanged when admitting the receiver's group path.
        for (index, track) in tracks.iter().enumerate() {
            if !selected[index] {
                continue;
            }
            let Some(source) = track.source_id() else {
                continue;
            };
            let Some(receiver) = project
                .native_source(source)
                .and_then(|source| source.receiver())
            else {
                continue;
            };
            let Some(receiver_index) = tracks
                .iter()
                .position(|candidate| candidate.id() == receiver)
            else {
                continue;
            };
            let mut cursor = parents[receiver_index];
            for _ in 0..tracks.len() {
                let Some(current) = cursor else {
                    break;
                };
                selected[current] = true;
                cursor = parents[current];
            }
        }
        // A downstream bus is a signal path, not another solo selection.
        // Stop at an already traced path or a selected bus (its own walk
        // covers the rest), so each unselected destination is visited once.
        if has_track_output {
            for (index, &target) in effective_target[..tracks.len()].iter().enumerate() {
                if !selected[index] {
                    continue;
                }
                let mut cursor = target;
                while let Some(bus) = cursor {
                    if selected[bus] || route_only[bus] {
                        break;
                    }
                    route_only[bus] = true;
                    cursor = effective_target[bus];
                }
            }
        }
        if !project.sidechains().is_empty() {
            let mut audible_selected = [false; hex_project::MAX_TRACKS];
            let mut key_eligible = [false; hex_project::MAX_TRACKS];
            for (index, track) in tracks.iter().enumerate() {
                let shared_source = track.source_id().filter(|source| {
                    project.source_contributors(*source).count() > 1
                        || project
                            .native_source(*source)
                            .and_then(|definition| definition.receiver())
                            .and_then(|receiver| project.track(receiver))
                            .is_some_and(hex_project::Track::retained_source_path)
                });
                let is_selected = if track.receives_source_audio()
                    && let Some(source) = shared_source
                {
                    tracks
                        .iter()
                        .enumerate()
                        .any(|(i, c)| c.source_id() == Some(source) && selected[i])
                } else {
                    selected[index]
                };
                let is_selected = is_selected || route_only[index];
                audible_selected[index] = is_selected;
                let explicitly_muted = !overrides_mute[index] && track.muted();
                key_eligible[index] = !is_selected && !explicitly_muted;
            }
            // Seed from every active sidechain whose destination is audible.
            for route in project.sidechains() {
                let Ok(dest) = project.sidechain_destination(route.device) else {
                    continue;
                };
                let dest_audible = match dest {
                    hex_project::RoutingOwner::Main | hex_project::RoutingOwner::Return(_) => true,
                    hex_project::RoutingOwner::Track(dest_id) => {
                        track_index(dest_id).is_some_and(|dest_idx| {
                            !tracks[dest_idx].is_frozen() && audible_selected[dest_idx]
                        })
                    }
                };
                if dest_audible
                    && let Some(src_idx) = track_index(route.source)
                    && key_eligible[src_idx]
                {
                    sidechain_key_only[src_idx] = true;
                }
            }
            // Propagate backwards across solo-silenced upstream routing edges
            // (groups, exclusive track outputs, audio feeds, chained sidechains,
            // and shared-source peers) without ever unmuting into an audible bus.
            if sidechain_key_only[..tracks.len()].iter().any(|&v| v) {
                for _ in 0..tracks.len() {
                    let mut changed = false;
                    for index in 0..tracks.len() {
                        if !sidechain_key_only[index]
                            && key_eligible[index]
                            && effective_target[index].is_some_and(|t| sidechain_key_only[t])
                        {
                            sidechain_key_only[index] = true;
                            changed = true;
                        }
                    }
                    for feed in project.audio_feeds() {
                        if let hex_project::RoutingOwner::Track(src_id) = feed.source()
                            && let Some(dest_idx) = track_index(feed.destination())
                            && sidechain_key_only[dest_idx]
                            && let Some(src_idx) = track_index(src_id)
                            && !sidechain_key_only[src_idx]
                            && key_eligible[src_idx]
                        {
                            sidechain_key_only[src_idx] = true;
                            changed = true;
                        }
                    }
                    for route in project.sidechains() {
                        if let Ok(hex_project::RoutingOwner::Track(dest_id)) =
                            project.sidechain_destination(route.device)
                            && let Some(dest_idx) = track_index(dest_id)
                            && !tracks[dest_idx].is_frozen()
                            && sidechain_key_only[dest_idx]
                            && let Some(src_idx) = track_index(route.source)
                            && !sidechain_key_only[src_idx]
                            && key_eligible[src_idx]
                        {
                            sidechain_key_only[src_idx] = true;
                            changed = true;
                        }
                    }
                    for (t_idx, track) in tracks.iter().enumerate() {
                        if sidechain_key_only[t_idx]
                            && let Some(source_id) = track.source_id()
                        {
                            for (u_idx, peer) in tracks.iter().enumerate() {
                                if peer.source_id() == Some(source_id)
                                    && !sidechain_key_only[u_idx]
                                    && key_eligible[u_idx]
                                {
                                    sidechain_key_only[u_idx] = true;
                                    changed = true;
                                }
                            }
                        }
                    }
                    if !changed {
                        break;
                    }
                }
            }
        }
        Self {
            any,
            effective_solo,
            overrides_mute,
            route_only,
            selected,
            sidechain_key_only,
        }
    }
    pub(crate) fn selected(&self, index: usize) -> Result<bool, Invalid> {
        self.selected
            .get(index)
            .copied()
            .ok_or(Invalid("solo projection track is missing"))
    }
    pub(crate) fn sidechain_key_only(&self, index: usize) -> Result<bool, Invalid> {
        self.sidechain_key_only
            .get(index)
            .copied()
            .ok_or(Invalid("solo projection track is missing"))
    }
    pub(crate) fn muted(&self, index: usize, track: &hex_project::Track) -> Result<bool, Invalid> {
        let selected = self.selected(index)?;
        let overrides_mute = self.overrides_mute(index)?;
        Ok(!overrides_mute && (track.muted() || (self.any && !selected)))
    }
    pub(crate) fn gates(
        &self,
        project: &hex_project::Project,
        index: usize,
        track: &hex_project::Track,
    ) -> Result<TrackGates, Invalid> {
        let input_muted = self.muted(index, track)?;
        let shared_source = track.source_id().filter(|source| {
            project.source_contributors(*source).count() > 1
                || project
                    .native_source(*source)
                    .and_then(|s| s.receiver())
                    .and_then(|id| project.track(id))
                    .is_some_and(hex_project::Track::retained_source_path)
        });
        let excluded_by_solo = if self.route_only[index] {
            false
        } else if track.receives_source_audio()
            && let Some(source) = shared_source
        {
            self.any && !self.source_selected(project, source)?
        } else {
            self.any && !self.selected(index)? && !self.overrides_mute(index)?
        };
        let explicit_mute = track.muted() && !self.overrides_mute(index)?;
        let key_only = (explicit_mute || excluded_by_solo) && self.sidechain_key_only(index)?;
        let plays_clips = crate::monitoring_plays_clips(track.input_monitoring());
        Ok(TrackGates {
            explicit_mute,
            excluded_by_solo,
            key_only,
            plays_clips,
            local_content_enabled: !self.route_only[index]
                && (shared_source.is_none() || !input_muted || key_only)
                && plays_clips,
        })
    }
    pub(crate) fn source_selected(
        &self,
        project: &hex_project::Project,
        source: hex_project::SourceId,
    ) -> Result<bool, Invalid> {
        for (index, contributor) in project.tracks().iter().enumerate() {
            if contributor.source_id() == Some(source) && self.selected(index)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Static gates shared by full compilation, mixer-only revisions and inspection.
pub(crate) struct TrackGates {
    explicit_mute: bool,
    excluded_by_solo: bool,
    pub(crate) key_only: bool,
    pub(crate) plays_clips: bool,
    pub(crate) local_content_enabled: bool,
}
impl TrackGates {
    pub(crate) fn muted(&self) -> bool {
        self.explicit_mute || self.excluded_by_solo
    }
}

/// Control-side inspection of a single immutable project's authored mixer.
/// Build once per query and reuse along a route. Does not read live meters,
/// transient overrides or hosted device state. Never run on the audio thread.
pub struct MixInspection<'a> {
    project: &'a hex_project::Project,
    solo: TrackSoloSelection,
}

/// Independent causes can be active together. A soloed shared instrument can
/// reach the receiver even when that receiver's own clips are suppressed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackMixFacts {
    pub explicit_mute: bool,
    pub excluded_by_solo: bool,
    pub key_only: bool,
    pub monitoring_suppresses_clips: bool,
    pub receiver_content_suppressed: bool,
    pub automated_mute: Option<bool>,
    pub automated_gain: Option<f32>,
}
impl<'a> MixInspection<'a> {
    pub fn new(project: &'a hex_project::Project) -> Self {
        Self {
            project,
            solo: TrackSoloSelection::prepare(project),
        }
    }
    /// Evaluate only this track's prepared envelopes at the requested
    /// arrangement frame. Absence of a lane means its static control applies.
    pub fn at(&self, id: hex_project::TrackId, frame: u64) -> Result<TrackMixFacts, Invalid> {
        let (index, track) = self
            .project
            .tracks()
            .iter()
            .enumerate()
            .find(|(_, t)| t.id() == id)
            .ok_or(Invalid("mixer track is missing"))?;
        let gates = self.solo.gates(self.project, index, track)?;
        let tempo = self.project.tempo_map();
        let reads_auto = track.automation_mode().reads_automation();
        let automated_mute = if reads_auto {
            crate::mixer_envelope::PreparedMixerLane::prepare(track.mute_lane(), tempo)?
                .map(|e| e.value_at(frame) >= 0.5)
        } else {
            None
        };
        let automated_gain = if reads_auto {
            crate::gain_envelope::PreparedGainEnvelope::prepare(
                track.gain_lane(),
                tempo,
                PreparedTrackMix::new(1.0, 0.0, false)?,
                track.gain(),
            )?
            .map(|e| e.value_at(frame))
        } else {
            None
        };
        Ok(TrackMixFacts {
            explicit_mute: gates.explicit_mute,
            excluded_by_solo: gates.excluded_by_solo,
            key_only: gates.key_only,
            monitoring_suppresses_clips: !gates.plays_clips,
            receiver_content_suppressed: gates.plays_clips
                && !gates.local_content_enabled
                && !gates.muted(),
            automated_mute,
            automated_gain,
        })
    }
}

/// Validated per-track stereo coefficients shared by independent source paths.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedTrackMix {
    pub(crate) channel_gain: Frame,
    pub(crate) effects: Option<hex_lattice::StereoMatrix>,
    pub(crate) muted: bool,
}
impl PreparedTrackMix {
    pub(crate) const fn identity() -> Self {
        Self {
            channel_gain: [1.0, 1.0],
            effects: None,
            muted: false,
        }
    }
    pub fn new(gain: f32, balance: f32, muted: bool) -> Result<Self, Invalid> {
        Self::with_effects(gain, balance, muted, None)
    }

    pub(crate) fn with_effects(
        gain: f32,
        balance: f32,
        muted: bool,
        effects: Option<hex_lattice::StereoMatrix>,
    ) -> Result<Self, Invalid> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(Invalid("gain must be finite and nonnegative"));
        }
        if !balance.is_finite() || !(-1.0..=1.0).contains(&balance) {
            return Err(Invalid("balance must be finite and within -1..1"));
        }
        Ok(Self {
            channel_gain: [
                gain * (1.0 - balance.max(0.0)),
                gain * (1.0 + balance.min(0.0)),
            ],
            effects: effects.filter(|matrix| matrix.coefficients() != [[1.0, 0.0], [0.0, 1.0]]),
            muted,
        })
    }

    pub fn channel_gain(self) -> Frame {
        self.channel_gain
    }

    pub(crate) fn with_channel_gain(mut self, gain: Frame) -> Self {
        self.channel_gain = gain;
        self
    }

    pub(crate) fn with_muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    pub fn muted(self) -> bool {
        self.muted
    }

    /// Add one source frame with the prepared per-channel coefficients.
    #[inline]
    pub fn add_frame(self, destination: &mut Frame, source: Frame) {
        let processed = self.apply_frame(source);
        destination[0] += processed[0];
        destination[1] += processed[1];
    }

    #[inline]
    pub(crate) fn direct_channel_gains(self) -> Option<[f32; 2]> {
        (!self.muted && self.effects.is_none()).then_some(self.channel_gain)
    }

    /// Return this track's post-fader contribution for routing to sends.
    #[inline]
    pub(crate) fn apply_frame(self, source: Frame) -> Frame {
        if self.muted {
            return [0.0; 2];
        }
        let source = self.effects.map_or(source, |matrix| matrix.apply(source));
        [
            source[0] * self.channel_gain[0],
            source[1] * self.channel_gain[1],
        ]
    }

    pub(crate) fn apply_block(self, frames: &mut [Frame]) {
        if self.muted {
            frames.fill([0.0; 2]);
            return;
        }
        if let Some(matrix) = self.effects {
            matrix.apply_block(frames);
        }
        let [gl, gr] = self.channel_gain;
        if gl != 1.0 || gr != 1.0 {
            for frame in frames.iter_mut() {
                frame[0] *= gl;
                frame[1] *= gr;
            }
        }
    }

    pub(crate) fn with_absolute_gain(mut self, gain: f32) -> Self {
        self.channel_gain[0] *= gain;
        self.channel_gain[1] *= gain;
        self
    }

    pub(crate) fn add_captured(
        self,
        destination: &mut Frame,
        source: Frame,
        capture: Option<&mut Frame>,
    ) {
        let source = self.apply_frame(source);
        destination[0] += source[0];
        destination[1] += source[1];
        if let Some(capture) = capture {
            capture[0] += source[0];
            capture[1] += source[1];
        }
    }

    pub(crate) fn without_effects(self) -> Self {
        Self {
            effects: None,
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Audio, Clip, Track};

    #[test]
    fn prepared_track_mix_validates_gain_pan_and_mute() {
        assert!(PreparedTrackMix::new(f32::NAN, 0.0, false).is_err());
        assert!(PreparedTrackMix::new(1.0, 2.0, false).is_err());
        let muted = PreparedTrackMix::new(1.0, 0.0, true).unwrap();
        let mut frame = [0.0, 0.0];
        muted.add_frame(&mut frame, [1.0, -1.0]);
        assert_eq!(frame, [0.0, 0.0]);

        let audio = Audio::new(48_000, vec![[0.5, -0.5]]).unwrap();
        let clip = Clip::new(audio, 0, 1, false).unwrap();
        let track = Track::new(vec![clip], 0.5, false).unwrap();
        assert_eq!(track.clips.len(), 1);
        assert_eq!(track.mix.channel_gain(), [0.5, 0.5]);
    }

    #[test]
    fn prepared_track_mix_balance_block_and_solo_selection_behave_deterministically() {
        let hard_left = PreparedTrackMix::new(0.8, -1.0, false).unwrap();
        let mut block = [[1.0, 1.0], [0.5, -0.5]];
        hard_left.apply_block(&mut block);
        assert_eq!(block[0][0], 0.8);
        assert_eq!(block[0][1], 0.0);
        assert_eq!(block[1][0], 0.4);
        assert_eq!(block[1][1], 0.0);

        let project = hex_project::Project::new(48_000).unwrap();
        let solo = TrackSoloSelection::prepare(&project);
        assert!(!solo.any);
        assert!(solo.selected(hex_project::MAX_TRACKS).is_err());
        assert!(solo.sidechain_key_only(hex_project::MAX_TRACKS).is_err());
    }

    #[test]
    fn solo_selection_marks_sidechain_sources_and_solo_silenced_upstream_buses() {
        use hex_project::{Command, Created, DeviceCommand, Editor, RoutingCommand, TrackCommand};

        let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 32).unwrap();
        let add_track = |editor: &mut Editor, name: &str| {
            let Created::Track(id) = editor
                .execute(Command::from(TrackCommand::AddTrack { name: name.into() }))
                .unwrap()
            else {
                panic!("track")
            };
            id
        };
        let kick = add_track(&mut editor, "kick");
        let snare = add_track(&mut editor, "snare");
        let bass = add_track(&mut editor, "bass");
        let pad = add_track(&mut editor, "pad");

        // Group kick + snare under drums.
        let Created::Track(drums) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[kick, snare]).unwrap(),
                name: "drums".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };

        let comp_state = hex_lattice_contract::NativeDeviceState::new(
            hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
            1,
            vec![1],
        )
        .unwrap();
        let Created::Device(comp) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track: bass,
                before: None,
                state: comp_state,
            }))
            .unwrap()
        else {
            panic!("compressor")
        };
        editor
            .execute(Command::from(RoutingCommand::SetSidechain {
                device: comp,
                source: Some(drums),
            }))
            .unwrap();

        let idx = |editor: &Editor, id| {
            editor
                .project()
                .tracks()
                .iter()
                .position(|t| t.id() == id)
                .unwrap()
        };

        // Without solo, nothing is sidechain_key_only.
        let none = TrackSoloSelection::prepare(editor.project());
        assert!(!none.any);
        for i in 0..editor.project().tracks().len() {
            assert!(!none.sidechain_key_only(i).unwrap());
        }

        // Solo bass -> drums, kick, and snare become sidechain_key_only; pad does not.
        editor
            .execute(Command::from(TrackCommand::ToggleSolo {
                track: bass,
                exclusive: false,
            }))
            .unwrap();
        let solo_bass = TrackSoloSelection::prepare(editor.project());
        assert!(solo_bass.selected(idx(&editor, bass)).unwrap());
        assert!(solo_bass.sidechain_key_only(idx(&editor, drums)).unwrap());
        assert!(solo_bass.sidechain_key_only(idx(&editor, kick)).unwrap());
        assert!(solo_bass.sidechain_key_only(idx(&editor, snare)).unwrap());
        assert!(!solo_bass.sidechain_key_only(idx(&editor, pad)).unwrap());
        assert!(!solo_bass.sidechain_key_only(idx(&editor, bass)).unwrap());

        // Explicitly muting snare excludes snare while keeping drums + kick active.
        editor
            .execute(Command::from(TrackCommand::Mute {
                track: snare,
                muted: true,
            }))
            .unwrap();
        let solo_bass_snare_muted = TrackSoloSelection::prepare(editor.project());
        assert!(
            solo_bass_snare_muted
                .sidechain_key_only(idx(&editor, drums))
                .unwrap()
        );
        assert!(
            solo_bass_snare_muted
                .sidechain_key_only(idx(&editor, kick))
                .unwrap()
        );
        assert!(
            !solo_bass_snare_muted
                .sidechain_key_only(idx(&editor, snare))
                .unwrap()
        );

        // Explicitly muting drums disables drums and its children as sidechain key sources.
        editor
            .execute(Command::from(TrackCommand::Mute {
                track: drums,
                muted: true,
            }))
            .unwrap();
        let solo_bass_drums_muted = TrackSoloSelection::prepare(editor.project());
        assert!(
            !solo_bass_drums_muted
                .sidechain_key_only(idx(&editor, drums))
                .unwrap()
        );
        assert!(
            !solo_bass_drums_muted
                .sidechain_key_only(idx(&editor, kick))
                .unwrap()
        );

        // Unmute drums and snare, then solo snare alongside bass: drums is now audible,
        // so kick must NOT be marked sidechain_key_only (would leak into audible drums).
        editor
            .execute(Command::from(TrackCommand::Mute {
                track: drums,
                muted: false,
            }))
            .unwrap();
        editor
            .execute(Command::from(TrackCommand::Mute {
                track: snare,
                muted: false,
            }))
            .unwrap();
        editor
            .execute(Command::from(TrackCommand::ToggleSolo {
                track: snare,
                exclusive: false,
            }))
            .unwrap();
        let solo_bass_and_snare = TrackSoloSelection::prepare(editor.project());
        assert!(solo_bass_and_snare.selected(idx(&editor, drums)).unwrap());
        assert!(
            !solo_bass_and_snare
                .sidechain_key_only(idx(&editor, drums))
                .unwrap()
        );
        assert!(
            !solo_bass_and_snare
                .sidechain_key_only(idx(&editor, kick))
                .unwrap()
        );

        // Retargeting bass's sidechain directly to kick while snare + bass are soloed
        // marks ONLY kick (which stays silent into audible drums, feeding only bass's key).
        editor
            .execute(Command::from(RoutingCommand::SetSidechain {
                device: comp,
                source: Some(kick),
            }))
            .unwrap();
        let solo_direct_kick = TrackSoloSelection::prepare(editor.project());
        assert!(
            solo_direct_kick
                .sidechain_key_only(idx(&editor, kick))
                .unwrap()
        );
        assert!(
            !solo_direct_kick
                .sidechain_key_only(idx(&editor, drums))
                .unwrap()
        );
    }

    #[test]
    fn locked_solo_on_group_allows_auditing_children_and_retains_group_on_unsolo() {
        use hex_project::{Command, Created, Editor, Project, TrackCommand, TrackSelectionIds};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let mut add = |name: &str| {
            let Created::Track(id) = editor
                .execute(Command::from(TrackCommand::AddTrack { name: name.into() }))
                .unwrap()
            else {
                panic!("expected track");
            };
            id
        };
        let sub = add("sub");
        let kick = add("kick");
        let bass = add("bass");
        let hats = add("hats");
        let pad = add("pad");
        let Created::Track(foundation) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[sub, kick, bass]).unwrap(),
                name: "foundation".into(),
            }))
            .unwrap()
        else {
            panic!("expected group");
        };
        let Created::Track(drums) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[hats]).unwrap(),
                name: "drums".into(),
            }))
            .unwrap()
        else {
            panic!("expected group");
        };
        let is_audible = |ed: &Editor, id: hex_project::TrackId| {
            let solo = TrackSoloSelection::prepare(ed.project());
            let idx = ed
                .project()
                .tracks()
                .iter()
                .position(|t| t.id() == id)
                .unwrap();
            !solo.muted(idx, &ed.project().tracks()[idx]).unwrap()
        };

        // Lock-solo foundation: all foundation members audible; drums/hats/pad muted.
        editor
            .execute(Command::from(TrackCommand::ToggleSoloLock {
                track: foundation,
            }))
            .unwrap();
        assert!(is_audible(&editor, foundation));
        assert!(is_audible(&editor, sub));
        assert!(is_audible(&editor, kick));
        assert!(is_audible(&editor, bass));
        assert!(!is_audible(&editor, drums));
        assert!(!is_audible(&editor, hats));
        assert!(!is_audible(&editor, pad));

        // Regular solo sub inside locked foundation: only sub + ancestor bus foundation audible.
        editor
            .execute(Command::from(TrackCommand::IsolateSoloTracks {
                tracks: TrackSelectionIds::new(&[sub]).unwrap(),
            }))
            .unwrap();
        assert!(is_audible(&editor, foundation));
        assert!(is_audible(&editor, sub));
        assert!(!is_audible(&editor, kick));
        assert!(!is_audible(&editor, bass));
        assert!(!is_audible(&editor, drums));
        assert!(!is_audible(&editor, hats));
        assert!(!is_audible(&editor, pad));

        // Switch regular solo to kick: only kick + ancestor bus foundation audible.
        editor
            .execute(Command::from(TrackCommand::IsolateSoloTracks {
                tracks: TrackSelectionIds::new(&[kick]).unwrap(),
            }))
            .unwrap();
        assert!(is_audible(&editor, foundation));
        assert!(!is_audible(&editor, sub));
        assert!(is_audible(&editor, kick));
        assert!(!is_audible(&editor, bass));
        assert!(!is_audible(&editor, hats));
        assert!(!is_audible(&editor, pad));

        // Clear all regular solos: falls back to locked foundation (not full mix!).
        editor
            .execute(Command::from(TrackCommand::ClearAllSolos))
            .unwrap();
        assert!(is_audible(&editor, foundation));
        assert!(is_audible(&editor, sub));
        assert!(is_audible(&editor, kick));
        assert!(is_audible(&editor, bass));
        assert!(!is_audible(&editor, drums));
        assert!(!is_audible(&editor, hats));
        assert!(!is_audible(&editor, pad));

        // Unlock foundation: returns to full mix.
        editor
            .execute(Command::from(TrackCommand::ToggleSoloLock {
                track: foundation,
            }))
            .unwrap();
        for id in [foundation, sub, kick, bass, drums, hats, pad] {
            assert!(is_audible(&editor, id));
        }
    }

    #[test]
    fn locked_solo_group_combines_with_regular_solo_in_muted_other_group() {
        use hex_project::{Command, Created, Editor, Project, TrackCommand, TrackSelectionIds};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let mut add = |name: &str| {
            let Created::Track(id) = editor
                .execute(Command::from(TrackCommand::AddTrack { name: name.into() }))
                .unwrap()
            else {
                panic!("expected track");
            };
            id
        };
        let sub = add("sub");
        let kick = add("kick");
        let muted_bass = add("muted bass");
        let motion_a = add("motion a");
        let motion_b = add("motion b");
        let nested_a = add("nested a");
        let nested_b = add("nested b");
        let pad = add("pad");

        let Created::Track(foundation) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[sub, kick, muted_bass]).unwrap(),
                name: "foundation".into(),
            }))
            .unwrap()
        else {
            panic!("foundation");
        };
        let Created::Track(motion) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[motion_a, motion_b]).unwrap(),
                name: "motion".into(),
            }))
            .unwrap()
        else {
            panic!("motion");
        };
        let Created::Track(inner) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[nested_a, nested_b]).unwrap(),
                name: "inner".into(),
            }))
            .unwrap()
        else {
            panic!("inner");
        };
        let Created::Track(outer) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[inner]).unwrap(),
                name: "outer".into(),
            }))
            .unwrap()
        else {
            panic!("outer");
        };

        // Mute one child inside foundation, mute the motion group head, and mute both nested groups.
        for track in [muted_bass, motion, inner, outer] {
            editor
                .execute(Command::from(TrackCommand::Mute { track, muted: true }))
                .unwrap();
        }
        // Lock-solo foundation.
        editor
            .execute(Command::from(TrackCommand::ToggleSoloLock {
                track: foundation,
            }))
            .unwrap();

        let is_audible = |ed: &Editor, id: hex_project::TrackId| {
            let solo = TrackSoloSelection::prepare(ed.project());
            let idx = ed
                .project()
                .tracks()
                .iter()
                .position(|t| t.id() == id)
                .unwrap();
            !solo.muted(idx, &ed.project().tracks()[idx]).unwrap()
        };

        // Regular-solo motion_a inside muted motion while foundation is locked-soloed:
        // entire unmuted foundation + motion head + motion_a are audible; motion_b, muted_bass,
        // pad, and outer/inner remain silent.
        editor
            .execute(Command::from(TrackCommand::ToggleSolo {
                track: motion_a,
                exclusive: false,
            }))
            .unwrap();
        assert!(is_audible(&editor, foundation));
        assert!(is_audible(&editor, sub));
        assert!(is_audible(&editor, kick));
        assert!(!is_audible(&editor, muted_bass));
        let inspection = MixInspection::new(editor.project());
        assert!(!inspection.at(motion, 0).unwrap().explicit_mute);
        assert!(inspection.at(motion_b, 0).unwrap().excluded_by_solo);
        assert!(inspection.at(muted_bass, 0).unwrap().explicit_mute);
        assert!(is_audible(&editor, motion));
        assert!(is_audible(&editor, motion_a));
        assert!(!is_audible(&editor, motion_b));
        assert!(!is_audible(&editor, outer));
        assert!(!is_audible(&editor, inner));
        assert!(!is_audible(&editor, nested_a));
        assert!(!is_audible(&editor, pad));

        // Also regular-solo sub inside locked foundation: foundation narrows to sub,
        // while motion + motion_a remain audible.
        editor
            .execute(Command::from(TrackCommand::ToggleSolo {
                track: sub,
                exclusive: false,
            }))
            .unwrap();
        assert!(is_audible(&editor, foundation));
        assert!(is_audible(&editor, sub));
        assert!(!is_audible(&editor, kick));
        assert!(is_audible(&editor, motion));
        assert!(is_audible(&editor, motion_a));
        assert!(!is_audible(&editor, motion_b));

        // Clear regular solos: falls back to locked foundation (motion returns to muted).
        editor
            .execute(Command::from(TrackCommand::ClearAllSolos))
            .unwrap();
        assert!(is_audible(&editor, foundation));
        assert!(is_audible(&editor, sub));
        assert!(is_audible(&editor, kick));
        assert!(!is_audible(&editor, motion));
        assert!(!is_audible(&editor, motion_a));

        // Regular-solo nested_a inside double-muted nested groups (outer -> inner -> nested_a):
        // both muted ancestors open while locked foundation stays fully audible.
        editor
            .execute(Command::from(TrackCommand::ToggleSolo {
                track: nested_a,
                exclusive: false,
            }))
            .unwrap();
        assert!(is_audible(&editor, foundation));
        assert!(is_audible(&editor, sub));
        assert!(is_audible(&editor, kick));
        assert!(is_audible(&editor, outer));
        assert!(is_audible(&editor, inner));
        assert!(is_audible(&editor, nested_a));
        assert!(!is_audible(&editor, nested_b));

        // Unlock foundation while nested_a stays regular-soloed: only outer/inner/nested_a audible.
        editor
            .execute(Command::from(TrackCommand::ToggleSoloLock {
                track: foundation,
            }))
            .unwrap();
        assert!(!is_audible(&editor, foundation));
        assert!(!is_audible(&editor, sub));
        assert!(!is_audible(&editor, kick));
        assert!(is_audible(&editor, outer));
        assert!(is_audible(&editor, inner));
        assert!(is_audible(&editor, nested_a));
        assert!(!is_audible(&editor, nested_b));
    }
}
