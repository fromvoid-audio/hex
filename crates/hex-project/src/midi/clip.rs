//! MIDI source, copy-on-write identity, Arrangement clip placement, trim, and note types.

use super::{
    MidiExpressionLane, MidiLaneKind, MidiLanePoint, MidiOneShotBoundary, NoteExpression,
    NoteExpressionPoint, validate_clip, validate_source_boundary,
};
use crate::{BeatTime, ClipId, Invalid, MidiSourcePlayback, NoteId};
use std::sync::Arc;

/// Authored notes, expression lanes, and their finite source extent. Playback
/// windows belong to `MidiSource`, so changing a window can retain this
/// immutable content backing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiContent {
    pub(crate) source_length: BeatTime,
    pub(crate) notes: Vec<MidiNote>,
    pub(crate) expression_lanes: Vec<MidiExpressionLane>,
}
impl MidiContent {
    pub fn source_length(&self) -> BeatTime {
        self.source_length
    }
    pub fn notes(&self) -> &[MidiNote] {
        &self.notes
    }
    pub fn expression_lanes(&self) -> &[MidiExpressionLane] {
        &self.expression_lanes
    }
    pub fn expression_lane(&self, kind: MidiLaneKind) -> Option<&MidiExpressionLane> {
        self.expression_lanes.iter().find(|lane| lane.kind == kind)
    }
}

/// Effective MIDI source: immutable content with independent playback markers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiSource {
    pub(crate) content: Arc<MidiContent>,
    pub(crate) source_start: BeatTime,
    pub(crate) loop_start: BeatTime,
    pub(crate) loop_end: BeatTime,
    pub(crate) looping: bool,
    pub(crate) one_shot_boundary: MidiOneShotBoundary,
    pub(crate) pattern_mode: bool,
    pub(crate) generator: Option<Arc<crate::generator::Generator>>,
    pub(crate) pattern_lengths: Vec<(u8, u16)>,
}

impl std::ops::Deref for MidiSource {
    type Target = MidiContent;
    fn deref(&self) -> &Self::Target {
        &self.content
    }
}
impl std::ops::DerefMut for MidiSource {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.content)
    }
}

/// Stable owning key for detecting an unchanged copy-on-write source.
/// Holding the token prevents source-address reuse while cached artifacts use it.
#[derive(Debug, Clone)]
pub struct MidiSourceIdentity(pub(super) Arc<MidiSource>);
impl MidiSourceIdentity {
    pub(crate) fn of(source: &Arc<MidiSource>) -> Self {
        Self(Arc::clone(source))
    }
    /// Conservative retained control-metadata backing, including the actual source's note
    /// capacity and Arc header/alignment. Shared clones may be charged repeatedly. This is not
    /// PCM, allocation identity, exclusive ownership, or a closed-storage proof.
    pub fn retained_control_metadata_bytes(&self) -> Option<usize> {
        let note_expr_bytes = self.0.notes.iter().try_fold(0usize, |acc, note| {
            acc.checked_add(
                note.expression_points
                    .capacity()
                    .checked_mul(std::mem::size_of::<NoteExpressionPoint>())?,
            )
        })?;
        let lane_bytes = self
            .0
            .expression_lanes
            .capacity()
            .checked_mul(std::mem::size_of::<MidiExpressionLane>())?
            .checked_add(
                self.0
                    .expression_lanes
                    .iter()
                    .try_fold(0usize, |acc, lane| {
                        acc.checked_add(
                            lane.points
                                .capacity()
                                .checked_mul(std::mem::size_of::<MidiLanePoint>())?,
                        )
                    })?,
            )?;
        std::mem::size_of::<MidiSource>()
            .checked_add(std::mem::size_of::<MidiContent>())?
            .checked_add(
                self.0
                    .notes
                    .capacity()
                    .checked_mul(std::mem::size_of::<MidiNote>())?,
            )?
            .checked_add(
                self.0
                    .pattern_lengths
                    .capacity()
                    .checked_mul(std::mem::size_of::<(u8, u16)>())?,
            )?
            .checked_add(match self.0.generator() {
                Some(g) => std::mem::size_of::<crate::generator::Generator>()
                    .checked_add(3 * std::mem::size_of::<usize>())?
                    .checked_add(g.moves.capacity().checked_mul(std::mem::size_of::<(
                        BeatTime,
                        crate::generator::Control,
                        u8,
                    )>())?)?,
                None => 0,
            })?
            .checked_add(note_expr_bytes)?
            .checked_add(lane_bytes)?
            .checked_add(4usize.checked_mul(std::mem::size_of::<usize>())?)?
            .checked_add(
                std::mem::align_of::<usize>()
                    .max(std::mem::align_of::<MidiSource>())
                    .checked_sub(1)?,
            )
            .and_then(|bytes| {
                bytes.checked_add(
                    std::mem::align_of::<usize>()
                        .max(std::mem::align_of::<MidiContent>())
                        .checked_sub(1)?,
                )
            })
    }
}
impl PartialEq for MidiSourceIdentity {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for MidiSourceIdentity {}
impl std::hash::Hash for MidiSourceIdentity {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&Arc::as_ptr(&self.0), state);
    }
}

impl MidiSource {
    pub fn generator(&self) -> Option<&crate::generator::Generator> {
        self.generator.as_deref()
    }

    /// The editable note list never contains the generator's projection.
    pub fn generated_notes(&self) -> Result<Vec<crate::MidiNoteInsert>, Invalid> {
        match self.generator() {
            Some(g) => g.notes(self.source_length(), self.notes()),
            None => Ok(Vec::new()),
        }
    }

    pub(crate) fn require_baked(&self) -> Result<(), Invalid> {
        if self.generator.is_some() {
            return Err(Invalid(
                "bake midi or remove the generator before transforming this source",
            ));
        }
        Ok(())
    }

    /// Largest supported per-pad cycle, measured in sixteenth-note trigs.
    pub const MAX_PATTERN_TRIGS: u16 = 4096;

    /// The clip's saved editor choice, even when its track has no playable pads.
    pub fn pattern_mode(&self) -> bool {
        self.pattern_mode
    }

    /// Sorted by receive pitch. These are clip-local editing settings, independent
    /// of shared note content. Missing pitches use the editor's default cycle.
    pub fn pattern_lengths(&self) -> &[(u8, u16)] {
        &self.pattern_lengths
    }

    pub fn pattern_length(&self, pitch: u8) -> Option<u16> {
        self.pattern_lengths
            .binary_search_by_key(&pitch, |row| row.0)
            .ok()
            .map(|index| self.pattern_lengths[index].1)
    }

    pub(crate) fn validated_pattern_lengths(
        lengths: Vec<(u8, u16)>,
    ) -> Result<Vec<(u8, u16)>, Invalid> {
        if lengths.len() > 128 || lengths.windows(2).any(|p| p[0].0 >= p[1].0) {
            return Err(Invalid("pattern pitches must be unique and ascending"));
        }
        for &(pitch, trigs) in &lengths {
            Self::validate_pattern_length(pitch, trigs)?;
        }
        Ok(lengths)
    }

    pub(super) fn validate_pattern_length(pitch: u8, trigs: u16) -> Result<(), Invalid> {
        if pitch > 127 || !(1..=Self::MAX_PATTERN_TRIGS).contains(&trigs) {
            return Err(Invalid("invalid pattern pitch or trig count"));
        }
        Ok(())
    }

    /// Translate authored source coordinates together. The clip owner shifts
    /// its placement-local gain and can override play start for a left trim.
    pub(crate) fn prepend(&mut self, prefix: BeatTime) -> Result<(), Invalid> {
        let shifted = |beat: BeatTime| {
            beat.raw()
                .checked_add(prefix.raw())
                .map(BeatTime::from_raw)
                .ok_or(Invalid("midi source prefix overflow"))
        };
        self.require_baked()?;
        let length = shifted(self.source_length)?;
        self.source_start = shifted(self.source_start)?;
        self.loop_start = shifted(self.loop_start)?;
        self.loop_end = shifted(self.loop_end)?;
        let content = Arc::make_mut(&mut self.content);
        content.source_length = length;
        for note in &mut content.notes {
            note.start = shifted(note.start)?;
        }
        for lane in &mut content.expression_lanes {
            for point in &mut lane.points {
                point.beat = shifted(point.beat)?;
            }
        }
        super::validate_expression_lanes(&content.expression_lanes, length)
    }
    pub fn source_length(&self) -> BeatTime {
        self.source_length
    }
    pub fn source_start(&self) -> BeatTime {
        self.source_start
    }
    pub fn loop_start(&self) -> BeatTime {
        self.loop_start
    }
    pub fn loop_end(&self) -> BeatTime {
        self.loop_end
    }
    pub fn looping(&self) -> bool {
        self.looping
    }
    pub fn notes(&self) -> &[MidiNote] {
        &self.notes
    }
    pub fn expression_lanes(&self) -> &[MidiExpressionLane] {
        &self.expression_lanes
    }
    pub fn expression_lane(&self, kind: MidiLaneKind) -> Option<&MidiExpressionLane> {
        self.content.expression_lane(kind)
    }
    pub fn one_shot_boundary(&self) -> MidiOneShotBoundary {
        self.one_shot_boundary
    }
    /// Exclusive end of the initial pass. Notes outside it stay in the authored source.
    pub fn effective_end(&self) -> BeatTime {
        if self.looping || self.one_shot_boundary == MidiOneShotBoundary::LoopEnd {
            self.loop_end
        } else {
            self.source_length
        }
    }
    /// Shared finite projection for Arrangement and Session preparation.
    pub fn playback_for_duration(&self, duration: BeatTime) -> Result<MidiSourcePlayback, Invalid> {
        if let Some(g) = self.generator() {
            g.validate(self.source_length)?;
        }
        validate_source_boundary(
            self.source_length,
            self.source_start,
            self.loop_start,
            self.loop_end,
            self.looping,
            self.one_shot_boundary,
        )?;
        MidiSourcePlayback::new_with_initial_end(
            self.source_length,
            self.source_start,
            self.looping.then_some((self.loop_start, self.loop_end)),
            duration,
            self.effective_end(),
        )
    }
    pub(crate) fn defaults(length: BeatTime) -> Self {
        Self::with_window(length, BeatTime::ZERO)
    }
    pub(crate) fn with_window(source_length: BeatTime, source_start: BeatTime) -> Self {
        Self {
            content: Arc::new(MidiContent {
                source_length,
                notes: Vec::new(),
                expression_lanes: Vec::new(),
            }),
            source_start,
            loop_start: source_start,
            loop_end: source_length,
            looping: false,
            one_shot_boundary: MidiOneShotBoundary::SourceEnd,
            pattern_mode: false,
            generator: None,
            pattern_lengths: Vec::new(),
        }
    }
}

/// A MIDI Arrangement clip has finite timeline placement, independent note/source
/// identity, and a separately shared clip-owned source-beat volume curve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiClip {
    pub(crate) content_view: Option<crate::ContentWindow>,
    pub(crate) active: bool,
    pub(crate) playback_offset: BeatTime,
    pub(crate) name: Arc<str>,
    pub(crate) flavor: crate::ClipFlavor,
    pub(crate) id: ClipId,
    pub(crate) start: BeatTime,
    pub(crate) length: BeatTime,
    pub(crate) volume: crate::MidiClipVolume,
    pub(crate) source: Arc<MidiSource>,
}
/// Metadata-only edge candidate. A silent source prefix is materialized only on commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiClipTrim {
    pub(crate) content_view: Option<crate::ContentWindow>,
    pub(super) playback_offset: BeatTime,
    pub(super) start: BeatTime,
    pub(super) length: BeatTime,
    pub(super) source_start: BeatTime,
    pub(super) source_prefix: BeatTime,
}
impl MidiClipTrim {
    pub fn playback_offset(self) -> BeatTime {
        self.playback_offset
    }
    pub fn start(self) -> BeatTime {
        self.start
    }
    pub fn length(self) -> BeatTime {
        self.length
    }
    pub fn source_start(self) -> BeatTime {
        self.source_start
    }
    /// Silent time prepended to a one-shot source; authored source coordinates
    /// move by this amount while their absolute musical placement stays fixed.
    pub fn source_prefix(self) -> BeatTime {
        self.source_prefix
    }
}

impl MidiClip {
    /// Authored clip activation, independent of track mute or selection.
    pub fn active(&self) -> bool {
        self.active
    }
    /// Elapsed source-playback window origin in quarter-note beats.
    pub fn playback_offset(&self) -> BeatTime {
        self.playback_offset
    }
    pub fn volume(&self) -> &crate::MidiClipVolume {
        &self.volume
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn flavor(&self) -> crate::ClipFlavor {
        self.flavor
    }
    /// Preview an edge edit in O(1) metadata work without copying authored notes.
    /// Right extension may expose silence for a one-shot. Left edits preserve the
    /// exclusive end. Inward left trims advance an elapsed playback window,
    /// retaining authored markers/notes and chasing a crossing gate for its
    /// remaining duration. Left extension consumes that window first, then uses
    /// the source-marker/blank-prefix rewind law. Silent one-shot tails remain
    /// valid windows; loop phase is projected from the retained source law.
    pub fn preview_edge_trim(
        &self,
        edge: crate::TrimEdge,
        beat: BeatTime,
    ) -> Result<MidiClipTrim, Invalid> {
        validate_clip(self.start, self.length)?;
        self.source_playback()?;
        let start = self.start.raw();
        if let Some(view) = self.content_view {
            let end = start
                .checked_add(self.length.raw())
                .ok_or(Invalid("midi end overflow"))?;
            let (new_start, new_end) = match edge {
                crate::TrimEdge::Left => (beat.raw(), end),
                crate::TrimEdge::Right => (start, beat.raw()),
            };
            let length = new_end
                .checked_sub(new_start)
                .filter(|n| *n > 0)
                .ok_or(Invalid("midi trim must retain positive length"))?;
            let delta = i128::from(new_start) - i128::from(start);
            let raw_end = if view.reversed {
                i128::from(view.end) - delta
            } else {
                i128::from(view.start) + delta + i128::from(length)
            };
            let raw_start = raw_end - i128::from(length);
            let rewind = u64::try_from((-raw_start).max(0))
                .map_err(|_| Invalid("midi directed trim overflow"))?;
            let source_start=self.source_start().raw().checked_sub(rewind).ok_or(Invalid("midi extension precedes retained source; a forward clip can add a blank prefix"))?;
            let window = crate::ContentWindow::new(
                u64::try_from(raw_start + i128::from(rewind))
                    .map_err(|_| Invalid("midi directed trim overflow"))?,
                u64::try_from(raw_end + i128::from(rewind))
                    .map_err(|_| Invalid("midi directed trim overflow"))?,
                view.reversed,
            )?;
            let offset = self
                .playback_offset
                .raw()
                .checked_add(rewind)
                .ok_or(Invalid("midi directed trim offset overflow"))?;
            return Ok(MidiClipTrim {
                content_view: Some(window),
                playback_offset: BeatTime::from_raw(offset),
                start: BeatTime::from_raw(new_start),
                length: BeatTime::from_raw(length),
                source_start: BeatTime::from_raw(source_start),
                source_prefix: BeatTime::ZERO,
            });
        }
        let end = start
            .checked_add(self.length.raw())
            .ok_or(Invalid("midi timeline end overflow"))?;
        if self.playback_offset != BeatTime::ZERO
            || matches!(edge, crate::TrimEdge::Left) && beat.raw() >= start
        {
            let offset = self.playback_offset.raw();
            if matches!(edge, crate::TrimEdge::Left)
                && offset <= start
                && beat.raw() < start - offset
            {
                // Consume the elapsed window first, then apply the established
                // source-prefix/loop rewind law before the original origin.
                let mut origin = self.clone();
                origin.start = BeatTime::from_raw(start - offset);
                origin.length = BeatTime::from_raw(
                    self.length
                        .raw()
                        .checked_add(offset)
                        .ok_or(Invalid("midi trim origin overflow"))?,
                );
                origin.playback_offset = BeatTime::ZERO;
                return origin.preview_edge_trim(edge, beat);
            }
            let new_start = match edge {
                crate::TrimEdge::Left => beat.raw().clamp(start.saturating_sub(offset), end - 1),
                crate::TrimEdge::Right => start,
            };
            let new_end = match edge {
                crate::TrimEdge::Right => beat.raw().max(start + 1),
                crate::TrimEdge::Left => end,
            };
            let new_offset =
                u64::try_from(i128::from(offset) + i128::from(new_start) - i128::from(start))
                    .map_err(|_| Invalid("midi playback trim offset overflow"))?;
            new_offset
                .checked_add(new_end - new_start)
                .ok_or(Invalid("midi playback window end overflow"))?;
            return Ok(MidiClipTrim {
                content_view: None,
                playback_offset: BeatTime::from_raw(new_offset),
                start: BeatTime::from_raw(new_start),
                length: BeatTime::from_raw(new_end - new_start),
                source_start: self.source_start(),
                source_prefix: BeatTime::ZERO,
            });
        }
        let source_start = self.source_start().raw();
        let (new_start, new_end, new_source, prefix) = match edge {
            crate::TrimEdge::Right => (
                start,
                beat.raw().clamp(start + 1, u64::MAX),
                source_start,
                0,
            ),
            crate::TrimEdge::Left => {
                let in_loop = self.looping() && source_start >= self.loop_start().raw();
                let min_start = if in_loop {
                    0
                } else if self.looping() {
                    start.saturating_sub(source_start)
                } else {
                    // Reserve room for the entire retained source, including
                    // notes currently outside the visible one-shot window.
                    start
                        .saturating_sub(source_start)
                        .saturating_sub(u64::MAX - self.source_length().raw())
                };
                let max_start = if self.looping() {
                    end - 1
                } else {
                    let remaining = self.source.effective_end().raw() - source_start - 1;
                    start
                        .checked_add(remaining.min(self.length.raw() - 1))
                        .ok_or(Invalid("midi timeline overflow"))?
                };
                let new_start = beat.raw().clamp(min_start, max_start);
                let source = if new_start == start {
                    source_start
                } else if in_loop {
                    let loop_start = self.loop_start().raw();
                    let period = self.loop_end().raw() - loop_start;
                    let phase = i128::from(source_start - loop_start) + i128::from(new_start)
                        - i128::from(start);
                    loop_start + phase.rem_euclid(i128::from(period)) as u64
                } else if new_start < start {
                    source_start.saturating_sub(start - new_start)
                } else {
                    let advanced = u128::from(source_start) + u128::from(new_start - start);
                    if self.looping() && advanced >= u128::from(self.loop_end().raw()) {
                        let period = self.loop_end().raw() - self.loop_start().raw();
                        self.loop_start().raw()
                            + ((advanced - u128::from(self.loop_end().raw())) % u128::from(period))
                                as u64
                    } else {
                        advanced as u64
                    }
                };
                let prefix = if self.looping() {
                    0
                } else {
                    start.saturating_sub(new_start).saturating_sub(source_start)
                };
                (new_start, end, source, prefix)
            }
        };
        let shifted = |value: BeatTime| {
            value
                .raw()
                .checked_add(prefix)
                .map(BeatTime::from_raw)
                .ok_or(Invalid("midi source prefix overflow"))
        };
        let preview = MidiClipTrim {
            content_view: None,
            playback_offset: BeatTime::ZERO,
            start: BeatTime::from_raw(new_start),
            length: BeatTime::from_raw(new_end - new_start),
            source_start: BeatTime::from_raw(new_source),
            source_prefix: BeatTime::from_raw(prefix),
        };
        validate_clip(preview.start, preview.length)?;
        validate_source_boundary(
            shifted(self.source_length())?,
            preview.source_start,
            shifted(self.loop_start())?,
            shifted(self.loop_end())?,
            self.looping(),
            self.source.one_shot_boundary,
        )?;
        Ok(preview)
    }
    pub fn id(&self) -> ClipId {
        self.id
    }
    pub fn start(&self) -> BeatTime {
        self.start
    }
    pub fn length(&self) -> BeatTime {
        self.length
    }
    /// Finite duration of this clip on the arrangement timeline.
    pub fn arrangement_length(&self) -> BeatTime {
        self.length
    }
    pub fn source(&self) -> &MidiSource {
        &self.source
    }
    pub fn source_identity(&self) -> MidiSourceIdentity {
        MidiSourceIdentity::of(&self.source)
    }
    pub fn source_length(&self) -> BeatTime {
        self.source.source_length
    }
    pub fn source_start(&self) -> BeatTime {
        self.source.source_start
    }
    pub fn loop_start(&self) -> BeatTime {
        self.source.loop_start
    }
    pub fn loop_end(&self) -> BeatTime {
        self.source.loop_end
    }
    pub fn looping(&self) -> bool {
        self.source.looping
    }
    pub fn notes(&self) -> &[MidiNote] {
        &self.source.notes
    }

    /// Apply a validated trim to a private editor or clipboard candidate.
    pub(crate) fn apply_edge_trim(&mut self, preview: MidiClipTrim) -> Result<(), Invalid> {
        if preview.source_prefix() != BeatTime::ZERO {
            let source = Arc::make_mut(&mut self.source);
            source.prepend(preview.source_prefix())?;
            self.volume = self
                .volume
                .shifted(preview.source_prefix(), source.source_length)?;
        }
        self.content_view = preview.content_view;
        self.start = preview.start();
        self.length = preview.length();
        self.playback_offset = preview.playback_offset();
        if self.source_start() != preview.source_start() {
            Arc::make_mut(&mut self.source).source_start = preview.source_start();
        }
        Ok(())
    }

    /// Retain the leading placement and its exact directed source window.
    pub(crate) fn retained_prefix(&self, length: BeatTime) -> Result<Self, Invalid> {
        if length == BeatTime::ZERO || length > self.length {
            return Err(Invalid("invalid midi prefix length"));
        }
        let mut prefix = self.clone();
        prefix.length = length;
        if let Some(window) = self.content_view {
            prefix.content_view = Some(window.cropped(0..length.raw())?);
        }
        Ok(prefix)
    }

    /// Return the validated finite source mapping used by playback compilers.
    pub fn content_view(&self) -> Option<crate::ContentWindow> {
        self.content_view
    }
    pub fn source_playback(&self) -> Result<MidiSourcePlayback, Invalid> {
        let playback = self
            .source
            .playback_for_duration(self.length)?
            .with_playback_offset(self.playback_offset)?;
        self.content_view
            .map_or(Ok(playback), |view| playback.with_content_window(view))
    }
}
impl std::ops::Deref for MidiClip {
    type Target = MidiSource;
    fn deref(&self) -> &Self::Target {
        &self.source
    }
}
impl std::ops::DerefMut for MidiClip {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.source)
    }
}

/// A note whose start is relative to its containing MIDI clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiNote {
    pub(crate) id: NoteId,
    pub(crate) active: bool,
    pub(crate) start: BeatTime,
    pub(crate) duration: BeatTime,
    pub(crate) pitch: u8,
    pub(crate) channel: u8,
    pub(crate) velocity: u8,
    pub(crate) expression: NoteExpression,
    pub(crate) expression_points: Vec<NoteExpressionPoint>,
}
impl MidiNote {
    pub fn id(&self) -> NoteId {
        self.id
    }
    pub fn active(&self) -> bool {
        self.active
    }
    pub fn start(&self) -> BeatTime {
        self.start
    }
    pub fn duration(&self) -> BeatTime {
        self.duration
    }
    pub fn pitch(&self) -> u8 {
        self.pitch
    }
    pub fn channel(&self) -> u8 {
        self.channel
    }
    pub fn velocity(&self) -> u8 {
        self.velocity
    }
    pub fn expression(&self) -> NoteExpression {
        self.expression
    }
    pub fn expression_points(&self) -> &[NoteExpressionPoint] {
        &self.expression_points
    }
}
