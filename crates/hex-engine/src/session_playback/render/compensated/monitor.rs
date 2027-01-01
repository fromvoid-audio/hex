//! An Auto input stops contributing while a Console audio clip owns the
//! destination. The source tap and the feed's delay line must keep advancing.
use super::*;
use std::ops::Range;

pub(super) fn muted_input(
    track: &crate::Track,
    route: &TrackRoute,
    capture: Option<&dyn CaptureSink>,
    first: u64,
    delay: u32,
    count: usize,
) -> Range<usize> {
    if track.input_monitoring() != hex_project::InputMonitoring::Auto {
        return 0..0;
    }
    let span = match route.owner {
        RouteOwner::SessionAudio { launch_frame, .. } => {
            // A replacement may still be playing its outgoing audio.
            let start = if route.audio_release.is_some() {
                0
            } else {
                launch_frame
            };
            start..u64::MAX
        }
        RouteOwner::Silence => {
            let Some(span) =
                recorded_source(capture, route).and_then(|take| take.audio_playback_window())
            else {
                return 0..0;
            };
            span
        }
        RouteOwner::Arrangement | RouteOwner::Session { .. } => return 0..0,
    };
    let offset = |frame: u64| {
        frame
            .saturating_add(u64::from(delay))
            .saturating_sub(first)
            .min(count as u64) as usize
    };
    offset(span.start)..offset(span.end)
}

// Select at the destination, after delay compensation. In particular, a
// delayed feed cannot replay a stale sample when monitoring resumes.
pub(super) fn mix_feed(
    runtime: &mut crate::signal_graph::SignalRuntime,
    edge: usize,
    source: &[Frame],
    gain: f32,
    destination: &mut [Frame],
    muted: Range<usize>,
) -> Result<(), crate::Invalid> {
    if muted.is_empty() {
        return runtime.edge_scaled_add_block(edge, source, gain, destination);
    }
    let mut delayed = [[0.; 2]; 256];
    let span = delayed
        .get_mut(..source.len())
        .ok_or(crate::Invalid("monitor feed exceeds the render quantum"))?;
    runtime.edge_scaled_write_block(edge, source, gain, span)?;
    add_main_track(&mut destination[..muted.start], &span[..muted.start]);
    add_main_track(&mut destination[muted.end..], &span[muted.end..]);
    Ok(())
}
