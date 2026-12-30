//! Arrangement section and locator commands.
use crate::TrimEdge;

#[derive(Debug, Clone)]
pub enum SectionCommand {
    /// Paint a structural Main-lane marker; no musical content is created.
    AddArrangementSection {
        name: String,
        color: crate::ElementColor,
        start: crate::BeatTime,
        end: crate::BeatTime,
    },
    /// Copy the scene and all its clips independently to the Arrangement.
    CopyConsoleSceneToArrangement {
        scene: crate::SceneId,
        start: crate::BeatTime,
        color: crate::ElementColor,
    },
    /// Place a linked Arrangement section referencing a canonical Console scene.
    PlaceLinkedScene {
        scene: crate::SceneId,
        start: crate::BeatTime,
        end: crate::BeatTime,
        color: crate::ElementColor,
    },
    /// Clear the Console scene link on one Arrangement section without altering its range or content.
    UnlinkSectionScene(crate::SectionId),
    /// Isolated marker range edit; overlaps are refused and music stays fixed.
    SetArrangementSectionRange {
        section: crate::SectionId,
        start: crate::BeatTime,
        end: crate::BeatTime,
    },
    /// Move one marker without changing its length or any musical content.
    /// Destination overlap trims/removes other markers; an interior cut retains
    /// their left identity and allocates a fresh right identity/name/color copy.
    MoveArrangementSectionMarker {
        section: crate::SectionId,
        start: crate::BeatTime,
    },
    /// Resize one marker edge, carving overlapping markers without editing music.
    /// Surviving fragments follow the same identity law as marker movement.
    ResizeArrangementSectionMarker {
        section: crate::SectionId,
        edge: TrimEdge,
        boundary: crate::BeatTime,
    },
    RenameArrangementSection {
        section: crate::SectionId,
        name: String,
    },
    SetArrangementSectionColor {
        section: crate::SectionId,
        color: crate::ElementColor,
    },
    /// Remove the marker only, preserving all musical content and song time.
    RemoveArrangementSection(crate::SectionId),
    /// Insert empty time or remove edge time song-wide, keeping marker start fixed.
    /// Left edits its prefix; Right edits its suffix. No time stretching occurs.
    ResizeArrangementSection {
        section: crate::SectionId,
        edge: TrimEdge,
        length: crate::BeatTime,
    },
    /// Resize one edge in place. Crossed time becomes empty; other section
    /// positions and the remaining song timeline stay fixed. No stretching.
    ResizeArrangementSectionEdge {
        section: crate::SectionId,
        edge: TrimEdge,
        boundary: crate::BeatTime,
    },
    /// Move the seam of two touching sections, preserving their outer span.
    /// Content mode removes time from the shrinking edge and inserts empty time
    /// at the growing edge in one history/publication operation. Marker-only mode
    /// preserves all musical data. Both sections must retain positive lengths.
    ResizeArrangementSectionBoundary {
        left: crate::SectionId,
        right: crate::SectionId,
        boundary: crate::BeatTime,
        marker_only: bool,
    },
    /// Remove the section's entire half-open time interval, including device
    /// automation, and close the gap while preserving both sides of the splice.
    DeleteArrangementSection(crate::SectionId),
    /// Remove an arbitrary half-open beat interval `[start, end)` song-wide
    /// (all tracks, tempo, meter, gain, locators and device automation), closing
    /// the gap and trimming/shifting any overlapping sections.
    DeleteArrangementTime {
        start: crate::BeatTime,
        end: crate::BeatTime,
    },
    /// Insert a song-wide copy, including device envelopes and touch spans,
    /// immediately after the source, allocating new IDs.
    DuplicateArrangementSection(crate::SectionId),
    /// Duplicate an arbitrary half-open beat interval `[start, end)` song-wide
    /// immediately after `end`, rippling later music right. Every section in the
    /// interval is repeated with it; the first copy is the created section.
    /// Only an interval without sections becomes a new section `(name, color)`
    /// (and a gap section if `end` lies past the final existing section).
    DuplicateArrangementTime {
        start: crate::BeatTime,
        end: crate::BeatTime,
        name: String,
        color: crate::ElementColor,
        gap_name: String,
        gap_color: crate::ElementColor,
    },
    /// Insert `length` beats of empty time song-wide at `start`, rippling later
    /// music, tempo, meter, gain, locators and device automation right, and
    /// creating a new section `(name, color)` for the inserted chunk (and a gap
    /// section if `start` lies past the final existing section).
    InsertArrangementTime {
        start: crate::BeatTime,
        length: crate::BeatTime,
        name: String,
        color: crate::ElementColor,
        gap_name: String,
        gap_color: crate::ElementColor,
    },
    /// Copy a section's complete song interval before/after a stable target.
    /// The source remains; one private candidate owns both copy and insertion,
    /// fresh identities, publication and Undo/Redo. The target may be the source.
    DuplicateArrangementSectionAt {
        section: crate::SectionId,
        target: crate::SectionId,
        after: bool,
    },
    /// Copy a complete song section at an absolute beat at/after the final marker.
    /// A nonempty gap receives the supplied validated marker name/color. The
    /// original song remains; copy and gap share one preparation/history edge.
    AppendArrangementSectionCopy {
        section: crate::SectionId,
        start: crate::BeatTime,
        gap_name: String,
        gap_color: crate::ElementColor,
    },
    /// Cut a complete song section and place it at an absolute final beat
    /// strictly beyond the current last marker, preserving its identity.
    /// Close the old interval, then mark the gap after the remaining markers
    /// (or zero for a sole section). Unmarked music is retained. Move and gap
    /// share one preparation/history edge; equal-end placement uses reorder.
    MoveArrangementSectionBeyondEnd {
        section: crate::SectionId,
        start: crate::BeatTime,
        gap_name: String,
        gap_color: crate::ElementColor,
    },
    /// Replace a target's complete song interval with source content. Moves
    /// close the old source interval and retain its ID; copies preserve it and
    /// allocate a new result ID. Both carry source name/color and retire target.
    /// All non-replaced music ripples intact. Self replacement is a no-op;
    /// one private candidate owns preparation, refusal and Undo/Redo.
    /// Move or copy a complete song section to replace a target section.
    /// Moves retain source identity; copies receive a fresh ID.
    ReplaceArrangementSection {
        source: crate::SectionId,
        target: crate::SectionId,
        copy: bool,
    },
    /// Insert a captured song section at `at`, rippling later music, markers,
    /// tempo, meter, locators and device automation right. Splits an enclosing
    /// section at `at`, or marks an intervening gap past the final section.
    PasteArrangementSection {
        clipboard: std::sync::Arc<crate::SectionClipboard>,
        at: crate::BeatTime,
        gap_name: String,
        gap_color: crate::ElementColor,
    },
    /// Split marker metadata at a strict interior beat, preserving all music.
    /// The left marker retains its ID; the right gets a fresh ID and the same
    /// name/color. One validated command owns both adjoining positive ranges.
    SplitArrangementSection {
        section: crate::SectionId,
        at: crate::BeatTime,
    },
    /// Merge the earliest-to-latest selected marker span, including intervening
    /// markers/gaps, retaining earliest identity/name/color and all music.
    MergeArrangementSections(Vec<crate::SectionId>),
    /// Edit a span of Main like clips, leaving tracks, tempo and song length.
    EditSceneTime(crate::SceneTimeEdit),
    /// One song-wide cut-and-insert permutation, resolved against stable IDs.
    ReorderSectionBefore {
        section: crate::SectionId,
        before: crate::SectionId,
    },
    /// One song-wide cut-and-insert permutation after a stable target ID.
    ReorderSectionAfter {
        section: crate::SectionId,
        after: crate::SectionId,
    },
    /// Attach to the exact locator at frame, or create one when expected is absent.
    /// Clearing a review retains its locator and any independent name.
    SetLocatorReview {
        frame: u64,
        expected: Option<crate::LocatorId>,
        review: Option<crate::LocatorReview>,
    },
    /// Replace the independent, sorted set of frame-anchored L markers.
    SetReviewMarkers(Vec<u64>),
    AddArrangementLocator {
        frame: u64,
    },
    MoveArrangementLocator {
        locator: crate::LocatorId,
        frame: u64,
    },
    RenameArrangementLocator {
        locator: crate::LocatorId,
        name: Option<String>,
    },
    RemoveArrangementLocator(crate::LocatorId),
}
