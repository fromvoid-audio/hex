//! Sample one Track/Return owner per render transaction, rotating in immutable
//! revision order. Only that owner reads the clock. Source preparation and its
//! local render/route processing are disjoint scopes; groups exclude children,
//! and shared instruments belong to their actual receiver. Main, detached old
//! tails, scheduling and other shared work remain in the global callback meter.
//! Foreign endpoint calls include their host cost, not asynchronous worker CPU.
//! Only the sampled track arms its mutable instrument and inline effect
//! counters. Finish consumes the counters on success or error. Timing covers
//! generator processing, excluding history copy, MIDI preparation and commit.
//! Inline scalar scratch has no independently movable or destructible resources.
use crate::{PreparedRevision, mutable_instrument::MutableInstrumentTrackRuntime};
use hex_lattice::NativeRuntimeChain;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Track(usize),
    Return(usize),
}

#[derive(Default)]
pub(super) struct Sampler {
    cursor: usize,
    instrument: Option<usize>,
    target: Option<(Owner, u16)>,
    elapsed_ns: u64,
    scopes: usize,
}

impl Sampler {
    pub(super) fn begin(
        &mut self,
        revision: &PreparedRevision,
        metering: bool,
        instruments: &mut [Option<MutableInstrumentTrackRuntime>],
        chains: &mut [NativeRuntimeChain],
    ) {
        self.instrument = None;
        self.target = None;
        self.elapsed_ns = 0;
        self.scopes = 0;
        // Candidate/seek preparation can borrow this same immutable revision.
        // The audio publication owner enables metering only after preparation.
        if !metering {
            return;
        }
        let tracks = revision.arrangement().tracks();
        let returns = revision.arrangement().return_buses();
        let count = tracks.len() + returns.len();
        if count == 0 {
            return;
        }
        let index = self.cursor % count;
        self.cursor = (index + 1) % count;
        let (owner, meter) = if index < tracks.len() {
            (Owner::Track(index), &tracks[index].instrument_meter)
        } else {
            let index = index - tracks.len();
            (Owner::Return(index), &returns[index].output_meter)
        };
        self.target = meter
            .render_work()
            .requested_epoch()
            .map(|epoch| (owner, epoch));
        if let Owner::Track(index) = owner {
            if !tracks[index].instrument_bypassed
                && let Some(Some(runtime)) = instruments.get_mut(index)
            {
                self.instrument = Some(index);
                runtime.render_work.begin(meter.instrument_work());
            }
            if self.target.is_some()
                && let Some(chain) = chains.get_mut(index)
            {
                chain.begin_track_work();
            }
        }
    }

    pub(super) fn track(&self, index: usize) -> Option<Instant> {
        self.start(Owner::Track(index))
    }
    pub(super) fn return_bus(&self, index: usize) -> Option<Instant> {
        self.start(Owner::Return(index))
    }
    fn start(&self, owner: Owner) -> Option<Instant> {
        (self.target.map(|target| target.0) == Some(owner)).then(Instant::now)
    }
    pub(super) fn finish(&mut self, start: Option<Instant>) {
        if let Some(start) = start {
            let elapsed = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.elapsed_ns = self.elapsed_ns.saturating_add(elapsed);
            self.scopes = self.scopes.saturating_add(1);
        }
    }
    pub(super) fn publish(
        &self,
        revision: &PreparedRevision,
        frames: usize,
        valid: bool,
        instruments: &mut [Option<MutableInstrumentTrackRuntime>],
        chains: &mut [NativeRuntimeChain],
    ) {
        let arrangement = revision.arrangement();
        let rate = arrangement.sample_rate();
        let mut sample = None;
        if let Some((owner, epoch)) = self.target {
            let meter = match owner {
                Owner::Track(index) => &arrangement.tracks()[index].instrument_meter,
                Owner::Return(index) => &arrangement.return_buses()[index].output_meter,
            };
            if valid && self.scopes != 0 && frames != 0 {
                meter
                    .render_work()
                    .publish(epoch, self.elapsed_ns, frames, rate);
                sample = meter.render_work().sample().filter(|s| s.epoch == epoch);
            }
            if let Owner::Track(index) = owner
                && let Some(chain) = chains.get_mut(index)
            {
                chain.finish_track_work(sample, frames, rate);
            }
        }
        if let Some(index) = self.instrument
            && let Some(Some(runtime)) = instruments.get_mut(index)
        {
            let work = std::mem::take(&mut runtime.render_work);
            if valid {
                let meter = arrangement.tracks()[index]
                    .instrument_meter
                    .instrument_work();
                work.publish(meter, frames, rate);
                if let Some(sample) = sample {
                    work.publish_contribution(meter, sample, frames, rate);
                }
            }
        }
    }
}
