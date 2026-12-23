//! Summarize the stereo signal after host transport and any cancellation
//! silencing. Device conversion and physical playback are outside this probe.
use crate::prepared::*;

impl Callback {
    pub(crate) fn trace_publication_output(
        &mut self,
        frames: &[Frame],
        delivered: bool,
        playback: cpal::StreamInstant,
        offset_frames: usize,
    ) {
        if !self.transport.take_output_trace_slot() {
            return;
        }
        let status = self.transport.status();
        let active = self.custody.active();
        let ordinary = active.and_then(ActivePublication::ordinary);
        let mut peak = 0.0_f32;
        let mut silent_frames = 0;
        let mut fingerprint = 0_u64;
        for &[left, right] in frames {
            peak = peak.max(left.abs()).max(right.abs());
            silent_frames += usize::from(left == 0.0 && right == 0.0);
            let pair = u64::from(left.to_bits()) << 32 | u64::from(right.to_bits());
            fingerprint = (fingerprint ^ pair).wrapping_mul(0x100000001b3);
        }
        let level = |amp: f32| (amp * 1_000_000.0) as u32;
        let previous = f32::from_bits(status.peak_left.load(Relaxed))
            .max(f32::from_bits(status.peak_right.load(Relaxed)));
        self.trace_audio(
            AudioDiagnosticKind::PublicationOutput {
                audible_frame: status.audible_position.load(Relaxed),
                latency_frames: active
                    .and_then(ActivePublication::current)
                    .and_then(|current| current.playback.main_output_latency_frames()),
                restart: ordinary.and_then(|graph| graph.playback.restart_diagnostic()),
                playing: status.playing.load(Relaxed),
                delivered,
                output_xruns: status.output_xruns.load(Relaxed),
                host_playback_ns: u64::try_from(playback.as_nanos()).unwrap_or(u64::MAX),
                offset_frames,
                previous_peak: level(previous),
                peak: level(peak),
                silent_frames,
                fingerprint,
            },
            status.applied_revision.load(Relaxed),
            ordinary.and_then(|graph| graph.source_context),
            frames.len(),
        );
    }
}
