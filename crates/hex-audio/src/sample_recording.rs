//! Project sample capture is independent of transport record arm. Control
//! budgets the writer queue by rate and layer count. The callback stages one
//! packet per host chunk, publishes only confirmed PCM, and returns the entire
//! capture endpoint to control. Stop uses a take-local atomic, independent of
//! both command and PCM queue pressure. The reader belongs to a non-audio
//! consumer and must recycle packets or the take ends with its confirmed prefix.
//! Physical input recording binds timing only. Routed input binds the same
//! clock to post-fader PCM and sums the selected feeds on the reader thread.

use crate::prepared::{AppliedAudioSource, AppliedSourceStatus};
use hex_engine::{Frame, Invalid, ProjectSignal};
use rtrb::{Consumer, Producer, PushError, RingBuffer};
use std::sync::{
    Arc,
    atomic::{
        AtomicU8,
        Ordering::{Acquire, Release},
    },
};

pub use console::{AUDIO_LOOP_SECONDS, ConsoleCapacity, ConsoleCut, ConsoleFinish};
pub use hex_engine::OutputCaptureId;
use hex_engine::OutputCaptureId::{Return, Track};
pub use live_writer::ConsoleWriterStatus;
pub use takes::recovery;
pub use takes::{arrangement_file_frames, console_file_bytes};

pub(crate) mod console;
pub(crate) mod live_writer;
mod output_clock_index;
pub(crate) mod takes;
mod timing;
mod waveform;
pub use output_clock_index::{
    OutputClockIndex, OutputClockIndexError, OutputClockPacket, PacketTiming,
};
pub use takes::{
    Take, TakeWriteError, TakeWriteJob, Takes, spawn_scene_writer, spawn_take_writer,
    write_take_in_root, write_takes,
};
pub use timing::TimingSpan;
pub(crate) use waveform::LiveWaveform;
pub use waveform::TakeWaveform;

pub(crate) const FRAMES: usize = 256;
// Cover a quarter second at the smallest qualified processing quantum.
// Very wide multi-output captures keep their existing support with a shorter
// reported reserve. Include both queue slots and the per-packet timing array.
const WRITER_BYTES: usize = 128 * 1024 * 1024;
const MIN_QUANTUM: usize = 32;
fn packet_bytes(layers: usize) -> usize {
    let layers = layers.min(hex_engine::MAX_OUTPUT_CAPTURES + 1);
    2 * size_of::<Packet>() + FRAMES * (layers * size_of::<Frame>() + size_of::<TimingSpan>())
}

pub(crate) fn writer_packets(rate: u32, layers: usize) -> usize {
    let rate = rate.min(hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE) as usize;
    rate.div_ceil(4 * MIN_QUANTUM)
        .max(32)
        .min(WRITER_BYTES / packet_bytes(layers))
}
const PENDING: u8 = 0;
const RUNNING: u8 = 1;
const CAPTURING: u8 = 2;
const STOP: u8 = 3;
pub(crate) const TRACKS: usize = hex_engine::MAX_SESSION_ROUTE_TRACKS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum End {
    Stopped = 4,
    OutputFailed,
    SourceChanged,
    Backpressure,
    InvalidBlock,
    UnsupportedOutput,
    StorageFailed,
    TransportChanged,
}

/// Scalar acknowledgement for the control surface. Preparing lasts until the
/// callback publishes its first accepted PCM block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Preparing,
    Capturing,
    Finishing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Track(u64),
    Return(hex_engine::ReturnId),
    Main,
}

pub(crate) struct Layout {
    pub(crate) generation: u64,
    pub(crate) expected_source: Option<crate::prepared::AppliedAudioSource>,
    pub(crate) tracks: Box<[u64]>,
    // Kept as typed OutputCaptureIds on the control API; separated here for
    // the engine's borrowed Return tap.
    pub(crate) returns: Box<[hex_engine::ReturnId]>,
    main: bool,
    pub(crate) timing_only: bool,
}

impl Layout {
    fn layers(&self) -> usize {
        self.tracks.len() + self.returns.len() + usize::from(self.main)
    }
}

struct Packet {
    frames: usize,
    pcm: Box<[Frame]>,
    timing: Vec<TimingSpan>,
    output_clock: Option<OutputClock>,
}

/// Original CPAL output playback instant for the native callback, plus this
/// packet's frame offset in that callback. This is not a calibrated hardware
/// time or proof that another stream shares the same clock origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputClock {
    pub playback: cpal::StreamInstant,
    pub offset_frames: u32,
    /// Applied graph's declared Main delay, captured on the rendering callback.
    /// This excludes physical device and acoustic latency.
    pub graph_latency_frames: Option<u32>,
    pub(crate) origin: OutputClockOrigin,
}

mod native_clock;
pub(crate) use native_clock::OutputClockOrigin;

pub struct Control {
    console: console::Sender,
    incoming: Producer<Capture>,
    retired: Consumer<Capture>,
    active: Option<Arc<AtomicU8>>,
    active_wake: Option<Arc<crate::WakeSignal>>,
    rate: u32,
}

/// Read-only observation of one bound take. Can stay on control when the
/// reader is moved to the file writer. Only an installed loop switch advances it.
#[derive(Clone)]
pub struct BoundSource(Arc<AppliedSourceStatus>);

impl BoundSource {
    /// A concurrent switch may briefly leave no coherent observation.
    pub fn current(&self) -> Option<AppliedAudioSource> {
        self.0.read()
    }
}

pub struct Reader {
    pub(crate) console: Option<Arc<console::Take>>,
    scene_owner: Option<Arc<console::Take>>,
    pub(crate) scene_monitors: Vec<(u64, Box<crate::input_capture::MonitorStream>)>,
    pub(crate) scene_inputs: Box<[Arc<console::Take>]>,
    full: Consumer<Packet>,
    recycle: Producer<Packet>,
    state: Arc<AtomicU8>,
    wake: Arc<crate::WakeSignal>,
    sources: Box<[Source]>,
    // When present, one weight per captured layer in canonical tap order.
    // The writer sees just the destination, never separate source takes.
    input_gains: Box<[f32]>,
    // Keep the entire file. Only the live Arrangement preview and its eventual
    // left trim exclude the instrument's delay relative to the MIDI clock.
    input_offset: u64,
    rate: u32,
    binding: Option<BoundSource>,
    drain_count: u64,
    pub(crate) interface_count: Option<u64>,
    pub(crate) interface_destination: Option<u64>,
}

pub(crate) struct Callback {
    console: console::Receiver,
    incoming: Consumer<Capture>,
    retired: Producer<Capture>,
    active: Option<Capture>,
}

#[derive(Clone, Copy, Default)]
struct Interface {
    pair: Option<u64>,
    punch: Option<u64>,
}

struct Capture {
    interface: Interface,
    captured: u64,
    // Only the callback advances the paired print. Interface clocks still
    // own the untrimmed packet and their original grid window.
    print_skip: u64,
    print_delay: u64,
    print_main_latency: u32,
    layout: Layout,
    binding: Option<Arc<AppliedSourceStatus>>,
    state: Arc<AtomicU8>,
    free: Consumer<Packet>,
    full: Producer<Packet>,
    stage: Stage,
}

pub(crate) struct Stage {
    packet: Option<Packet>,
    skip: usize,
    seen_main: [bool; FRAMES],
    valid: bool,
}

pub(crate) fn storage_quote() -> Option<usize> {
    crate::native_callback_owner::ChannelStorage::ring_bytes::<Capture>(1)?
        .checked_mul(2)?
        .checked_add(console::quote()?)
}

pub(crate) fn channel(rate: u32) -> (Control, Callback) {
    let (console, receiver) = console::channel();
    let (incoming, commands) = RingBuffer::new(1);
    let (returns, retired) = RingBuffer::new(1);
    (
        Control {
            console,
            incoming,
            retired,
            active: None,
            active_wake: None,
            rate,
        },
        Callback {
            console: receiver,
            incoming: commands,
            retired: returns,
            active: None,
        },
    )
}

impl Control {
    /// Allocate a new capture on control. Track/Return owners are frozen until
    /// Stop and validated against the live project by the callback.
    pub fn start(
        &mut self,
        generation: u64,
        outputs: &[OutputCaptureId],
        main: bool,
    ) -> Result<Reader, Invalid> {
        self.start_inner(generation, outputs, main, None, None)
    }

    pub(crate) fn start_bound(
        &mut self,
        source: crate::prepared::AppliedAudioSource,
    ) -> Result<Reader, Invalid> {
        self.start_interface(source, None, None)
    }

    pub(crate) fn start_interface(
        &mut self,
        source: crate::prepared::AppliedAudioSource,
        pair: Option<u64>,
        punch: Option<u64>,
    ) -> Result<Reader, Invalid> {
        self.start_inner(
            source.context.project_generation,
            &[],
            false,
            Some(source),
            Some(Interface { pair, punch }),
        )
    }

    pub(crate) fn start_bound_input(
        &mut self,
        source: crate::prepared::AppliedAudioSource,
        destination: OutputCaptureId,
        inputs: &[(OutputCaptureId, f32)],
    ) -> Result<Reader, Invalid> {
        let Track(track) = destination else {
            return Err(Invalid("record onto an audio track"));
        };
        if inputs.is_empty()
            || inputs.len() > hex_engine::MAX_OUTPUT_CAPTURES
            || inputs.iter().any(|(id, gain)| {
                *id == destination || !gain.is_finite() || *gain <= 0.0 || *gain > 2.0
            })
        {
            return Err(Invalid("invalid routed recording input"));
        }
        let mut ordered = inputs.to_vec();
        ordered.sort_unstable_by_key(|&(id, _)| id);
        let (outputs, gains): (Vec<_>, Vec<_>) = ordered.into_iter().unzip();
        let mut reader = self.start_inner(
            source.context.project_generation,
            &outputs,
            false,
            Some(source),
            None,
        )?;
        reader.sources = Box::new([Source::Track(track.value())]);
        reader.input_gains = gains.into_boxed_slice();
        Ok(reader)
    }

    crate::include_vst3_sdk_tests! {
        /// Owning fixture access only. Arrangement recording never records Main.
        pub(crate) fn start_bound_main_for_test(
            &mut self,
            source: crate::prepared::AppliedAudioSource,
        ) -> Result<Reader, Invalid> {
            self.start_inner(
                source.context.project_generation,
                &[],
                true,
                Some(source),
                None,
            )
        }
    }

    fn start_inner(
        &mut self,
        generation: u64,
        outputs: &[OutputCaptureId],
        main: bool,
        expected_source: Option<crate::prepared::AppliedAudioSource>,
        interface: Option<Interface>,
    ) -> Result<Reader, Invalid> {
        let timing_only = interface.is_some();
        self.reclaim();
        if self.active.is_some() || self.incoming.is_abandoned() {
            return Err(Invalid("sample recording output is busy or unavailable"));
        }
        if outputs.len() > hex_engine::MAX_OUTPUT_CAPTURES
            || (outputs.is_empty() && !main && !timing_only)
        {
            return Err(Invalid(
                "select one or more sample sources within the capture limit",
            ));
        }
        let mut tracks = Vec::new();
        let mut returns = Vec::new();
        for output in outputs {
            match *output {
                Track(id) => tracks.push(id.value()),
                Return(id) => returns.push(id),
            }
        }
        tracks.sort_unstable();
        returns.sort_unstable();
        if tracks.len() > TRACKS
            || returns.len() > hex_engine::MAX_RETURN_TRACKS
            || tracks.windows(2).any(|p| p[0] == p[1])
            || returns.windows(2).any(|p| p[0] == p[1])
        {
            return Err(Invalid(
                "sample recording sources are duplicated or exceed capacity",
            ));
        }
        let sources = tracks
            .iter()
            .copied()
            .map(Source::Track)
            .chain(returns.iter().copied().map(Source::Return))
            .chain(main.then_some(Source::Main))
            .collect();
        let layout = Layout {
            generation,
            expected_source,
            tracks: tracks.into(),
            returns: returns.into(),
            main,
            timing_only,
        };
        let packets = writer_packets(self.rate, layout.layers());
        let (mut recycle, free) = RingBuffer::new(packets);
        let (full, captured) = RingBuffer::new(packets);
        for _ in 0..packets {
            let mut pcm = Vec::new();
            pcm.try_reserve_exact(layout.layers() * FRAMES)
                .map_err(|_| Invalid("could not reserve sample recording storage"))?;
            pcm.resize(layout.layers() * FRAMES, [0.0; 2]);
            let mut timing = Vec::new();
            timing
                .try_reserve_exact(FRAMES)
                .map_err(|_| Invalid("could not reserve sample timing storage"))?;
            recycle
                .push(Packet {
                    frames: 0,
                    pcm: pcm.into_boxed_slice(),
                    timing,
                    output_clock: None,
                })
                .map_err(|_| Invalid("sample recording reserve is full"))?;
        }
        let state = Arc::new(AtomicU8::new(PENDING));
        let wake = Arc::new(crate::WakeSignal::new());
        // The writer and clock index can move to other threads before the first
        // block. Only the callback may advance this binding after publication.
        let binding = expected_source.map(|source| {
            let status = Arc::new(AppliedSourceStatus::default());
            status.publish(Some(source));
            status
        });
        self.incoming
            .push(Capture {
                interface: interface.unwrap_or_default(),
                captured: 0,
                print_skip: 0,
                print_delay: 0,
                print_main_latency: 0,
                layout,
                binding: binding.clone(),
                state: state.clone(),
                free,
                full,
                stage: Stage {
                    packet: None,
                    skip: 0,
                    seen_main: [false; FRAMES],
                    valid: false,
                },
            })
            .map_err(|_| Invalid("sample recording start is already pending"))?;
        self.active = Some(state.clone());
        self.active_wake = Some(Arc::clone(&wake));
        Ok(Reader {
            console: None,
            scene_inputs: Box::default(),
            scene_monitors: Vec::new(),
            scene_owner: None,
            full: captured,
            recycle,
            state,
            wake,
            sources,
            input_gains: Box::default(),
            input_offset: 0,
            rate: self.rate,
            binding: binding.map(BoundSource),
            drain_count: 0,
            interface_count: interface.and_then(|i| i.punch),
            interface_destination: None,
        })
    }

    pub fn phase(&self) -> Option<Phase> {
        self.active.as_ref().map(|state| match state.load(Acquire) {
            PENDING | RUNNING => Phase::Preparing,
            CAPTURING => Phase::Capturing,
            _ => Phase::Finishing,
        })
    }

    pub fn stop(&self) {
        if let Some(state) = &self.active {
            request_stop(state);
        }
        if let Some(wake) = &self.active_wake {
            wake.notify();
        }
    }

    pub fn reclaim(&mut self) {
        self.console.reclaim();
        if self.retired.pop().is_ok() {
            self.active = None;
            if let Some(wake) = self.active_wake.take() {
                wake.notify();
            }
        }
    }

    pub(crate) fn callback_storage(
        callback: &Callback,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        use crate::native_callback_owner::ChannelStorage;
        ChannelStorage::ring(callback.incoming.buffer())?
            .plus(ChannelStorage::ring(callback.retired.buffer())?)?
            .plus(callback.console_storage()?)
    }
}

impl Reader {
    /// Keep the physical track identity with the clock until its writer opens.
    pub fn set_interface_destination(&mut self, track: u64) {
        self.interface_destination = Some(track);
    }

    /// Align a single live instrument tap with the notes recorded from its
    /// keyboard. The note clock subtracts the output latency. The samples reach
    /// the tap later, after the generator, effects and first compensated edge.
    pub fn align_live_instrument(
        &mut self,
        observation: &hex_engine::PreparedPlaybackObservation,
        input: OutputCaptureId,
    ) -> u64 {
        if self.input_gains.len() == 1
            && let Track(track) = input
            && let Some(source) = observation.track_latency(track)
            && let Some(main) = observation.main_latency()
        {
            self.input_offset = u64::from(main.arrival_frames)
                + u64::from(source.arrival_frames)
                + u64::from(source.default_route_delay_frames);
        }
        self.input_offset
    }

    /// Current source enforced by the callback, including confirmed loop switches.
    pub fn source_binding(&self) -> Option<AppliedAudioSource> {
        self.binding.as_ref()?.current()
    }
    pub fn bound_source(&self) -> Option<BoundSource> {
        self.binding.clone()
    }
    pub fn sources(&self) -> &[Source] {
        &self.sources
    }
    /// Reserved slots, one per output packet. Multiply by the observed
    /// quantum to get the frame budget at a steady callback size.
    pub fn writer_packet_capacity(&self) -> usize {
        self.full.buffer().capacity()
    }

    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn queued_packets(&mut self) -> usize {
        self.full.slots()
    }

    /// Minimum writer stall covered by this layout for 32–256 frame packets.
    pub fn writer_reserve_frames(&self) -> usize {
        self.writer_packet_capacity() * MIN_QUANTUM
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub(crate) fn clock_admitted(&self) -> bool {
        matches!(self.state.load(Acquire), RUNNING | CAPTURING)
    }

    /// Writer-side admission only. A Console reader also needs prepared PCM
    /// for every lane. Standalone input clocks have no loop storage.
    pub fn ready(&self) -> bool {
        if self.state.load(Acquire) != PENDING {
            return false;
        }
        if self.reserve_console_audio().is_err() {
            self.abort_scene();
            return false;
        }
        self.state
            .compare_exchange(PENDING, RUNNING, Release, Acquire)
            .is_ok()
    }

    pub fn stop(&self) {
        request_stop(&self.state);
        self.wake.notify();
    }

    pub(crate) fn scene_cancelled(&self) -> bool {
        self.scene_owner
            .as_ref()
            .is_some_and(|take| take.cancelled_before_seal())
    }

    pub(crate) fn abort_scene(&self) {
        if let Some(root) = &self.scene_owner {
            root.abort_scene();
        }
        self.stop();
    }

    pub(crate) fn wake_generation(&self) -> u64 {
        self.wake.snapshot()
    }

    pub(crate) fn wait_for_activity(&self, seen: u64, timeout: std::time::Duration) {
        if !self.full.is_empty() || self.full.is_abandoned() {
            return;
        }
        self.wake.wait_since(seen, timeout);
    }

    /// Drain up to one pool of committed blocks on the recording worker.
    /// The consumer receives every channel of every source in each block.
    /// A terminal is returned only after all earlier packets are drained.
    pub fn drain(&mut self, mut block: impl FnMut(usize, &[Source], &[Frame])) -> Option<End> {
        self.drain_with_timing(|frames, sources, pcm, _| block(frames, sources, pcm))
    }

    fn drain_with_timing(
        &mut self,
        mut block: impl FnMut(usize, &[Source], &[Frame], &[TimingSpan]),
    ) -> Option<End> {
        self.drain_with_output_clock(|frames, sources, pcm, timing, _| {
            block(frames, sources, pcm, timing)
        })
    }

    /// Drain confirmed blocks with the render timing spans and original native
    /// output timestamp, if one was supplied for that block. The timestamp's
    /// stream origin and physical latency are not inferred here.
    pub fn drain_with_output_clock(
        &mut self,
        mut block: impl FnMut(usize, &[Source], &[Frame], &[TimingSpan], Option<OutputClock>),
    ) -> Option<End> {
        self.drain_count = self.drain_count.saturating_add(1);
        // Read the terminal before observing the queue. A terminal release
        // publishes the tail of the producer's confirmed prefix.
        let state = self.state.load(Acquire);
        for _ in 0..self.writer_packet_capacity() {
            let Ok(mut packet) = self.full.pop() else {
                break;
            };
            let pcm = if let Some((&first_gain, remaining)) = self.input_gains.split_first() {
                // start_bound_input reserves one complete planar layer per gain.
                // Reuse the first layer as the worker's stereo mix buffer.
                let (mix, layers) = packet.pcm.split_at_mut(FRAMES);
                for sample in &mut mix[..packet.frames] {
                    sample[0] *= first_gain;
                    sample[1] *= first_gain;
                }
                for (layer, gain) in layers.chunks_exact(FRAMES).zip(remaining) {
                    for (dst, src) in mix[..packet.frames].iter_mut().zip(layer) {
                        dst[0] += src[0] * gain;
                        dst[1] += src[1] * gain;
                    }
                }
                if !hex_engine::all_finite_frames(&mix[..packet.frames]) {
                    self.stop();
                    let _ = self.recycle.push(packet);
                    return Some(End::InvalidBlock);
                }
                &mix[..]
            } else {
                &packet.pcm[..]
            };
            block(
                packet.frames,
                &self.sources,
                pcm,
                &packet.timing,
                packet.output_clock,
            );
            let _ = self.recycle.push(packet);
        }
        let disconnected = self.full.is_abandoned() && self.full.is_empty();
        let state = if disconnected {
            self.state.load(Acquire)
        } else {
            state
        };
        match state {
            x if x == End::Stopped as u8 => Some(End::Stopped),
            x if x == End::OutputFailed as u8 => Some(End::OutputFailed),
            x if x == End::SourceChanged as u8 => Some(End::SourceChanged),
            x if x == End::Backpressure as u8 => Some(End::Backpressure),
            x if x == End::InvalidBlock as u8 => Some(End::InvalidBlock),
            x if x == End::UnsupportedOutput as u8 => Some(End::UnsupportedOutput),
            x if x == End::TransportChanged as u8 => Some(End::TransportChanged),
            _ if disconnected => Some(End::OutputFailed),
            _ => None,
        }
    }

    /// Decode one source slice from the planar packet supplied to drain.
    pub fn source_frames(packet: &[Frame], frames: usize, layer: usize) -> Option<&[Frame]> {
        if frames > FRAMES {
            return None;
        }
        let start = layer.checked_mul(FRAMES)?;
        packet.get(start..start.checked_add(frames)?)
    }
}

fn request_stop(state: &AtomicU8) {
    let _ = state.fetch_update(Release, Acquire, |current| {
        (current <= CAPTURING).then_some(STOP)
    });
}

impl Drop for Control {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Callback {
    /// Include a take queued immediately before the graph. The old source
    /// stays authoritative until installation actually succeeds.
    pub(crate) fn bound_layout(&mut self) -> Option<(&Layout, bool)> {
        if self.active.is_none() {
            self.active = self.incoming.pop().ok();
        }
        let capture = self.active.as_ref()?;
        capture.binding.as_ref()?;
        Some((&capture.layout, capture.stage.packet.is_some()))
    }

    pub(crate) fn follow_recording_source(
        &mut self,
        previous: AppliedAudioSource,
        next: AppliedAudioSource,
    ) -> bool {
        if self.active.is_none() {
            self.active = self.incoming.pop().ok();
        }
        let Some(capture) = self.active.as_mut() else {
            return false;
        };
        let Some(binding) = capture.binding.as_ref() else {
            return false;
        };
        if capture.layout.expected_source != Some(previous)
            || capture.layout.generation != next.context.project_generation
            || capture.stage.packet.is_some()
        {
            return false;
        }
        capture.layout.expected_source = Some(next);
        binding.publish(Some(next));
        true
    }

    /// A transport discontinuity invalidates bound recording even when a seek
    /// lands at the next expected frame. Ordinary sample capture remains unbound.
    pub(crate) fn end_bound_for_transport_change(&mut self) {
        if self.active.is_none() {
            self.active = self.incoming.pop().ok();
        }
        if self
            .active
            .as_ref()
            .is_some_and(|capture| capture.layout.expected_source.is_some())
        {
            self.end(End::TransportChanged);
        }
    }

    /// The writer has returned a packet, or this block will not need one.
    #[cfg(feature = "worker-test-support")]
    pub(crate) fn has_packet_for_next_block(&self) -> bool {
        self.active.as_ref().is_none_or(|active| {
            matches!(active.state.load(Acquire), PENDING | STOP)
                || !active.free.is_empty()
                || active.free.is_abandoned()
        })
    }

    // Only the matching MIDI Arm can release this clock. Whichever command
    // arrives first remains pending across the callback separating the two.
    pub(crate) fn release_interface(&mut self, id: u64) -> bool {
        if self.active.is_none() {
            self.active = self.incoming.pop().ok();
        }
        let Some(active) = self.active.as_mut() else {
            return false;
        };
        if active.interface.pair != Some(id) || active.state.load(Acquire) != RUNNING {
            return false;
        }
        active.interface.pair = None;
        true
    }

    pub(crate) fn trim_interface_count(&mut self, performance: u64) {
        if let Some(active) = self.active.as_mut()
            && let Some(punch) = active.interface.punch
            && let Some(packet) = &active.stage.packet
        {
            active.stage.skip =
                punch.saturating_sub(performance).min(packet.frames as u64) as usize;
            if active.stage.skip < packet.frames {
                active.interface.punch = None;
            }
        }
    }

    pub(crate) fn begin(&mut self, frames: usize) {
        if self.active.is_none() {
            self.active = self.incoming.pop().ok();
        }
        let Some(active) = &mut self.active else {
            return;
        };
        let state = active.state.load(Acquire);
        if state == PENDING || (state == RUNNING && active.interface.pair.is_some()) {
            return;
        }
        if state == STOP {
            self.end(End::Stopped);
        } else if frames > FRAMES || active.stage.packet.as_ref().is_some_and(|p| p.frames != 0) {
            self.end(End::InvalidBlock);
        } else if frames != 0 {
            let Some(mut packet) = active
                .stage
                .packet
                .take()
                .or_else(|| active.free.pop().ok())
            else {
                self.end(End::Backpressure);
                return;
            };
            active.stage.skip = 0;
            packet.frames = frames;
            packet.timing.clear();
            packet.output_clock = None;
            for layer in packet.pcm.chunks_exact_mut(FRAMES) {
                layer[..frames].fill([0.0; 2]);
            }
            active.stage.seen_main[..frames].fill(false);
            active.stage.valid = true;
            active.stage.packet = Some(packet);
        }
    }

    pub(crate) fn selection(&self) -> Option<&Layout> {
        let active = self.active.as_ref()?;
        active.stage.packet.as_ref()?;
        Some(&active.layout)
    }

    pub(crate) fn observation(&mut self) -> Option<(&Layout, &mut Stage)> {
        let active = self.active.as_mut()?;
        active.stage.packet.as_ref()?;
        Some((&active.layout, &mut active.stage))
    }

    pub(crate) fn set_output_clock(&mut self, clock: Option<OutputClock>) {
        if let Some(packet) = self
            .active
            .as_mut()
            .and_then(|active| active.stage.packet.as_mut())
        {
            packet.output_clock = clock;
        }
    }

    /// The insert fade freezes the project clock and skips the taps for
    /// the silent suffix. Only free-running sample takes count that silence.
    /// Keep the recorded layers zeroed and leave a gap in musical time.
    pub(crate) fn observe_insert_hold(&mut self, rendered: usize, frames: usize) {
        static SILENCE: [Frame; FRAMES] = [[0.0; 2]; FRAMES];
        if let Some((layout, stage)) = self.observation()
            && layout.expected_source.is_none()
            && let Some(silence) = SILENCE.get(rendered..frames)
        {
            stage.observe(layout, ProjectSignal::Master, rendered, silence);
        }
    }

    pub(crate) fn finish(&mut self, valid_output: bool) {
        if valid_output
            && let Some(active) = self.active.as_mut()
            && active.print_skip != 0
            && let Some(packet) = &active.stage.packet
        {
            // The quantized punch may already have excluded an initial
            // prefix. Count only the part after that punch against latency.
            let count = active
                .print_skip
                .min(packet.frames.saturating_sub(active.stage.skip) as u64);
            active.stage.skip += count as usize;
            active.print_skip -= count;
        }
        // Interface alignment needs the uncut output timestamps, including
        // preroll and the final graph delay. Restrict only the print's PCM.
        let scene_clock = self.console_take().is_some_and(|take| {
            take.has_scene_inputs()
                && self
                    .active
                    .as_ref()
                    .is_some_and(|active| take.records(active))
        });
        if valid_output
            && !scene_clock
            && let Some(active) = self.active.as_mut()
            && active.stage.skip != 0
        {
            if let Err(end) = active.stage.trim_before_punch() {
                self.end(end);
                return;
            }
            if active.stage.packet.as_ref().is_some_and(|p| p.frames == 0) {
                // Reuse a pre-roll packet locally. No writer wakeup or queue
                // credit is needed while the preceding clip keeps playing.
                return;
            }
        }
        // The last routed packet can straddle the launch. Keep the timing
        // evidence and PCM at exactly the same half-open boundary.
        if valid_output
            && !scene_clock
            && let Some(take) = self.console.active.as_ref().map(|s| s.source.take.as_ref())
            && let Some(length) = take.length()
            && let Some(active) = self.active.as_mut()
            && take.records(active)
            && !active.layout.timing_only
            && let Some(packet) = active.stage.packet.as_mut()
        {
            let remaining = length.saturating_sub(active.captured);
            if remaining == 0 {
                self.end(End::Stopped);
                return;
            }
            if remaining <= packet.frames as u64 {
                packet.frames = remaining as usize;
                packet.timing.retain(|span| span.take_start < remaining);
                if let Some(span) = packet.timing.last_mut() {
                    span.take_end = span.take_end.min(remaining);
                }
                request_stop(&active.state);
            }
        }
        let Some(active) = &mut self.active else {
            return;
        };
        if !valid_output {
            self.end(End::OutputFailed);
            return;
        }
        if let Some(packet) = active.stage.packet.as_ref()
            && (!active.stage.valid
                || (!active.layout.timing_only
                    && !active.stage.seen_main[..packet.frames]
                        .iter()
                        .all(|seen| *seen))
                || packet
                    .pcm
                    .chunks_exact(FRAMES)
                    .any(|layer| !hex_engine::all_finite_frames(&layer[..packet.frames])))
        {
            self.end(End::InvalidBlock);
            return;
        }
        if let Some(mut packet) = active.stage.packet.take() {
            let mut captured = packet.frames;
            if let Some(take) = self
                .console
                .active
                .as_ref()
                .map(|s| s.source.take.as_ref())
                .filter(|t| !active.layout.timing_only && t.records(active))
                .and_then(console::Take::audio_lane)
            {
                let start = if scene_clock {
                    active.stage.skip.min(packet.frames)
                } else {
                    0
                };
                captured = packet.frames - start;
                if scene_clock {
                    if take.punch().is_none() {
                        captured = 0;
                    } else if let Some(length) = take.length() {
                        captured = captured.min(length.saturating_sub(active.captured) as usize);
                    }
                }
                if active.print_main_latency > 0
                    && let Some(length) = take.length()
                    && active.captured.saturating_add(captured as u64)
                        > length.saturating_sub(u64::from(active.print_main_latency))
                    && let Some(bundle) = self.console.active.as_ref()
                {
                    let end = length
                        .saturating_sub(bundle.source.print_overlap(active.print_main_latency));
                    let keep = end.saturating_sub(active.captured).min(captured as u64) as usize;
                    if keep < captured {
                        // Only the instrument's sole routed layer is paired.
                        packet.pcm[start + keep..start + captured].fill([0.; 2]);
                    }
                }
                take.write_routed(active.captured, &packet, start..start + captured);
            }
            active.captured = active.captured.saturating_add(captured as u64);
            if let Err(PushError::Full(packet)) = active.full.push(packet) {
                active.stage.packet = Some(packet);
                self.end(End::Backpressure);
                return;
            }
            let _ = active
                .state
                .compare_exchange(RUNNING, CAPTURING, Release, Acquire);
        }
        if active.state.load(Acquire) == STOP {
            self.end(End::Stopped);
        }
    }

    pub(crate) fn end(&mut self, reason: End) {
        if matches!(reason, End::OutputFailed) {
            self.revoke_console_output();
        }
        if self.active.is_none() {
            self.active = self.incoming.pop().ok();
        }
        if let Some(active) = self.active.take() {
            active.state.store(reason as u8, Release);
            if let Err(PushError::Full(active)) = self.retired.push(active) {
                // A new take is admitted only after the old capture is reaped.
                self.active = Some(active);
            }
        }
    }
}

impl Stage {
    fn trim_before_punch(&mut self) -> Result<(), End> {
        let packet = self.packet.as_mut().ok_or(End::InvalidBlock)?;
        let skip = self.skip;
        let before = packet.frames;
        packet.frames = before.checked_sub(skip).ok_or(End::InvalidBlock)?;
        if packet.frames == 0 {
            return Ok(());
        }
        self.seen_main.copy_within(skip..before, 0);
        for layer in packet.pcm.chunks_exact_mut(FRAMES) {
            layer.copy_within(skip..before, 0);
        }
        let cut = skip as u64;
        packet.timing.retain(|span| span.take_end > cut);
        for span in &mut packet.timing {
            span.timeline_start = span
                .timeline_start
                .checked_add(cut.saturating_sub(span.take_start))
                .ok_or(End::InvalidBlock)?;
            span.take_start = span.take_start.saturating_sub(cut);
            span.take_end -= cut;
        }
        if let Some(clock) = &mut packet.output_clock {
            clock.offset_frames = clock
                .offset_frames
                .checked_add(skip as u32)
                .ok_or(End::InvalidBlock)?;
        }
        Ok(())
    }

    pub(crate) fn observe_timing(
        &mut self,
        offset: usize,
        start: u64,
        frames: usize,
        map: &hex_engine::PreparedTempoMap,
    ) {
        let Some(packet) = &mut self.packet else {
            return;
        };
        let Some(end) = offset
            .checked_add(frames)
            .filter(|end| *end <= packet.frames)
        else {
            return;
        };
        let mut offset = offset;
        let mut start = start;
        while offset < end && packet.timing.len() < FRAMES {
            let Some((tempo, next)) = map.capture_tempo(start) else {
                break;
            };
            let count = next.map_or(end - offset, |next| {
                (end - offset)
                    .min(usize::try_from(next.saturating_sub(start)).unwrap_or(usize::MAX))
            });
            if count == 0 {
                break;
            }
            timing::append(
                &mut packet.timing,
                TimingSpan {
                    take_start: offset as u64,
                    take_end: (offset + count) as u64,
                    timeline_start: start,
                    tempo,
                },
                FRAMES,
            );
            offset += count;
            let Some(next_start) = start.checked_add(count as u64) else {
                break;
            };
            start = next_start;
        }
    }

    pub(crate) fn observe(
        &mut self,
        layout: &Layout,
        signal: ProjectSignal,
        offset: usize,
        frames: &[Frame],
    ) {
        let Some(packet) = &mut self.packet else {
            return;
        };
        if !self.valid {
            return;
        }
        let Some(end) = offset
            .checked_add(frames.len())
            .filter(|end| *end <= packet.frames)
        else {
            self.valid = false;
            return;
        };
        let layer = match signal {
            ProjectSignal::Track(id) => layout.tracks.binary_search(&id).ok(),
            ProjectSignal::Return(id) => layout
                .returns
                .binary_search(&id)
                .ok()
                .map(|index| layout.tracks.len() + index),
            ProjectSignal::Master => {
                if self.seen_main[offset..end].iter().any(|seen| *seen) {
                    self.valid = false;
                    return;
                }
                self.seen_main[offset..end].fill(true);
                layout.main.then(|| layout.layers() - 1)
            }
            ProjectSignal::PreMain { .. } => None,
            ProjectSignal::Unavailable => {
                self.valid = false;
                return;
            }
        };
        if let Some(layer) = layer {
            let base = layer * FRAMES;
            for (dst, src) in packet.pcm[base + offset..base + end].iter_mut().zip(frames) {
                dst[0] += src[0];
                dst[1] += src[1];
            }
        }
    }
}

pub(crate) fn merge_tracks<'a>(
    mut a: &'a [u64],
    mut b: &'a [u64],
    merged: &'a mut [u64; TRACKS],
) -> Option<&'a [u64]> {
    if a.is_empty() {
        return Some(b);
    }
    if b.is_empty() {
        return Some(a);
    }
    let mut count = 0;
    while let (Some(&first), Some(&second)) = (a.first(), b.first()) {
        *merged.get_mut(count)? = first.min(second);
        count += 1;
        if first <= second {
            a = &a[1..];
        }
        if second <= first {
            b = &b[1..];
        }
    }
    let tail = if a.is_empty() { b } else { a };
    let end = count + tail.len();
    merged.get_mut(count..end)?.copy_from_slice(tail);
    merged.get(..end)
}

#[cfg(test)]
mod tests;
