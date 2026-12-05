//! Revision/viewport-keyed piano-roll geometry and deterministic overlap hits.
//!
//! Time zoom may reveal blank space beyond the source; that space never extends
//! the authored source or clips notes. The exact pitch viewport is part of cache
//! identity and shared by canonical, preview and hit geometry. Integer note-cell
//! coverage is derived only for bounded row indexing.

mod geometry;
mod scene;
mod viewport;

pub use geometry::{HitCycle, InsertGeometry, NoteGeometry, NoteHover, SceneKey};
pub use scene::{MidiScene, MidiSceneCache};
pub use viewport::{
    MIN_HIT_WIDTH_PX, clamp_start, fit_span, pixel_bounds, wheel_zoom, zoom_limit, zoom_span,
};
