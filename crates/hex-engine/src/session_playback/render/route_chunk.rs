//! Resident route source/owner chunk rendering, release playback, loop cursor normalization,
//! and flat-track parallel/inline chunk orchestration.

mod inline_track;
mod mix;
mod parallel_wave;
mod source;

pub(in crate::session_playback) use source::normalize_loop_cursor;
pub(super) use source::{
    ReleaseRenderContext, RouteSourceContext, SessionAudioClipRender, SourceStage,
    next_pending_frame, render_release_captured, render_release_raw, render_resident_session_audio,
    render_route_source_chunk, render_session_audio_clip,
};

#[cfg(test)]
mod tests {
    use super::mix::advance_track_index_range;
    use super::*;

    #[test]
    fn next_pending_frame_returns_none_for_empty_routes_and_wraps_loop_cursor() {
        assert_eq!(next_pending_frame(&[]), None);
        let region = hex_project::LoopRegion::new(100, 200, true).unwrap();
        assert_eq!(normalize_loop_cursor(199, region, 0).unwrap(), (199, 0));
        assert_eq!(normalize_loop_cursor(250, region, 0).unwrap(), (150, 1));
        assert_eq!(normalize_loop_cursor(550, region, 2).unwrap(), (150, 6));
    }

    #[test]
    fn normalize_loop_cursor_rejects_pass_overflow() {
        let region = hex_project::LoopRegion::new(0, 10, true).unwrap();
        assert!(normalize_loop_cursor(10, region, u64::MAX).is_err());
    }

    #[test]
    fn source_stage_classifies_audio_and_instrument_variants() {
        assert!(!SourceStage::Whole.is_audio());
        assert!(SourceStage::Audio.is_audio());
        assert!(!SourceStage::Instrument.is_audio());
    }

    #[test]
    fn advance_track_index_range_partitions_sorted_tracks_monotonically() {
        let entries = [0_usize, 0, 2, 4, 4, 4];
        let mut cursor = 0;
        assert_eq!(
            advance_track_index_range(&entries, &mut cursor, 0, |&v| v),
            0..2
        );
        assert_eq!(cursor, 2);
        assert_eq!(
            advance_track_index_range(&entries, &mut cursor, 1, |&v| v),
            2..2
        );
        assert_eq!(cursor, 2);
        assert_eq!(
            advance_track_index_range(&entries, &mut cursor, 2, |&v| v),
            2..3
        );
        assert_eq!(cursor, 3);
        assert_eq!(
            advance_track_index_range(&entries, &mut cursor, 4, |&v| v),
            3..6
        );
        assert_eq!(cursor, 6);
        assert_eq!(
            advance_track_index_range(&entries, &mut cursor, 5, |&v| v),
            6..6
        );
    }
}
