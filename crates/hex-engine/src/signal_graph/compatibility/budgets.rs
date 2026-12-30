//! Signal graph storage/preflight byte budgets and DAG output tail queries.

use super::super::*;

impl SignalGraph {
    pub(crate) fn table_bytes(&self) -> Option<usize> {
        size_of::<Self>()
            .checked_add(2 * size_of::<usize>())?
            .checked_add(self.nested_bytes()?)
    }
    pub(crate) fn nested_bytes(&self) -> Option<usize> {
        let Self {
            plan,
            tracks,
            returns,
            owner_order,
            owner_waves,
            track_indices,
            has_group_outputs: _,
            has_custom_outputs: _,
            main: _,
            main_devices,
            pre_main_edges,
            key_stages,
            typed,
        } = self;
        let mut total = plan
            .storage_bytes()
            .ok()?
            .checked_add(typed.capacity().checked_mul(size_of::<NodeId>())?)?
            .checked_add(tracks.capacity().checked_mul(size_of::<TrackPlan>())?)?
            .checked_add(returns.capacity().checked_mul(size_of::<ReturnPlan>())?)?
            .checked_add(owner_order.capacity().checked_mul(size_of::<Owner>())?)?
            .checked_add(owner_waves.capacity().checked_mul(size_of::<OwnerWave>())?)?
            .checked_add(
                track_indices
                    .capacity()
                    .checked_mul(size_of::<(TrackId, usize)>())?,
            )?;
        total = total.checked_add(main_devices.capacity().checked_mul(size_of::<usize>())?)?;
        total = total.checked_add(pre_main_edges.capacity().checked_mul(size_of::<usize>())?)?;
        total = total.checked_add(
            key_stages
                .capacity()
                .checked_mul(size_of::<Option<KeyStage>>())?,
        )?;
        for stage in key_stages.iter().flatten() {
            total = total
                .checked_add(stage.taps.capacity().checked_mul(size_of::<KeyTap>())?)?
                .checked_add(
                    stage
                        .bindings
                        .capacity()
                        .checked_mul(size_of::<(hex_lattice::ModulationSourceId, usize)>())?,
                )?;
        }
        for track in tracks {
            total = total
                .checked_add(track.devices.capacity().checked_mul(size_of::<usize>())?)?
                .checked_add(track.sends.capacity().checked_mul(size_of::<Send>())?)?
                .checked_add(
                    track
                        .group_output_mutes
                        .capacity()
                        .checked_mul(size_of::<GroupOutputMuteRange>())?,
                )?
                .checked_add(
                    track
                        .audio_feeds
                        .capacity()
                        .checked_mul(size_of::<Send>())?,
                )?;
        }
        for bus in returns {
            total = total
                .checked_add(bus.devices.capacity().checked_mul(size_of::<usize>())?)?
                .checked_add(bus.feeds.capacity().checked_mul(size_of::<Send>())?)?
                .checked_add(bus.audio_feeds.capacity().checked_mul(size_of::<Send>())?)?;
        }
        Some(total)
    }
    // The block renderer already owns one primary input lane. All stages
    // reuse the additional scratch of the widest keyed effect.
    pub(in crate::signal_graph) fn extra_key_lanes(&self) -> usize {
        self.key_stages
            .iter()
            .flatten()
            .map(|s| s.taps.len())
            .max()
            .unwrap_or_default()
            .saturating_sub(1)
    }
    pub(crate) fn runtime_preflight_bytes(&self) -> Option<usize> {
        let stamp = (self.plan.max_latency_frames() as usize)
            .checked_add(1)?
            .checked_mul(size_of::<Option<TransportStamp>>())?
            .checked_mul(2)?;
        let rings = self.plan.edges().iter().try_fold(0_usize, |n, edge| {
            n.checked_add(
                (edge.delay_frames as usize)
                    .checked_mul(size_of::<Frame>())?
                    .checked_mul(2)?,
            )
        })?;
        self.table_bytes()?
            .checked_add(
                self.extra_key_lanes()
                    .checked_mul(size_of::<[Frame; 256]>())?,
            )?
            .checked_add(
                self.tracks
                    .len()
                    .checked_mul(size_of::<Frame>())?
                    .checked_mul(2 + usize::from(!self.key_stages.is_empty()))?,
            )?
            .checked_add(self.plan.storage_bytes().ok()?)?
            .checked_add(stamp)?
            .checked_add(rings)?
            .checked_add(
                self.plan
                    .edges()
                    .len()
                    .checked_mul(size_of::<DelayPair>())?,
            )
    }

    /// Longest declared residual tail feeding Main, or the selected pre-Main
    /// capture edges. This is a control-side query over the prepared DAG.
    pub(crate) fn output_tail_frames(
        &self,
        project: &Project,
        captures: Option<&[crate::OutputCaptureId]>,
    ) -> Result<u64, Invalid> {
        use hex_lattice::{OutputTail, PreparedProcessorFactory, PreparedRuntimeInstance};

        let mut tails = Vec::new();
        tails
            .try_reserve_exact(self.plan.nodes().len())
            .map_err(|_| Invalid("could not reserve output tail plan"))?;
        tails.resize(self.plan.nodes().len(), Some(0_u64));
        let declared_tail = |device: &PreparedRuntimeInstance| {
            if device.bypassed {
                return Some(0);
            }
            match device.definition.as_ref().map_or(
                OutputTail::Finite { max_tail_frames: 0 },
                PreparedProcessorFactory::output_tail,
            ) {
                OutputTail::Finite { max_tail_frames } => Some(max_tail_frames),
                OutputTail::Unbounded => None,
            }
        };
        let mut assign = |indices: &[usize], chain: &[PreparedRuntimeInstance]| {
            if indices.len() != chain.len() {
                return Err(Invalid("output tail graph does not match device chain"));
            }
            for (&index, device) in indices.iter().zip(chain) {
                *tails
                    .get_mut(index)
                    .ok_or(Invalid("output tail node is missing"))? = declared_tail(device);
            }
            Ok(())
        };
        if self.tracks.len() != project.tracks.len()
            || self.returns.len() != project.return_buses.len()
        {
            return Err(Invalid("output tail graph does not match project"));
        }
        for (plan, track) in self.tracks.iter().zip(&project.tracks) {
            assign(&plan.devices, &track.device_chain)?;
        }
        for (plan, bus) in self.returns.iter().zip(&project.return_buses) {
            assign(&plan.devices, &bus.device_chain)?;
        }
        assign(&self.main_devices, &project.main_device_chain)?;
        for recipe in &project.source_effects {
            let generator = self
                .tracks
                .get(recipe.receiver)
                .and_then(|track| track.generator)
                .ok_or(Invalid("source effect tail has no prepared generator"))?;
            let tail = recipe
                .instances
                .iter()
                .try_fold(0_u64, |sum, device| sum.checked_add(declared_tail(device)?));
            *tails
                .get_mut(generator)
                .ok_or(Invalid("source effect tail node is missing"))? = tail;
        }

        // None means an unbounded or overflowing path. Keeping it in the DAG
        // allows an unrelated selected capture to remain independently valid.
        for &node in self.plan.topological_order() {
            let mut incoming = Some(0_u64);
            for edge in self
                .plan
                .edges()
                .iter()
                .filter(|edge| edge.to_index == node)
            {
                incoming = match (incoming, tails[edge.from_index]) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    _ => None,
                };
            }
            tails[node] =
                incoming.and_then(|frames| tails[node].and_then(|tail| frames.checked_add(tail)));
        }
        let mut maximum = 0_u64;
        if let Some(captures) = captures {
            for capture in captures {
                let edge = match *capture {
                    crate::OutputCaptureId::Track(id) => {
                        let plan = self
                            .tracks
                            .iter()
                            .find(|track| track.id == Some(id))
                            .ok_or(Invalid("capture track is missing"))?;
                        match plan.output {
                            TrackOutput::Main { edge }
                            | TrackOutput::Group { edge, .. }
                            | TrackOutput::Track { edge, .. }
                            | TrackOutput::Return { edge, .. } => edge,
                            TrackOutput::SendsOnly => {
                                maximum = maximum.max(tails[plan.fader].ok_or(Invalid(
                                    "automatic output tail is unbounded or overflows",
                                ))?);
                                continue;
                            }
                        }
                    }
                    crate::OutputCaptureId::Return(id) => {
                        self.returns
                            .iter()
                            .find(|bus| bus.id == id)
                            .ok_or(Invalid("capture return is missing"))?
                            .main
                    }
                };
                let planned = *self
                    .pre_main_edges
                    .get(edge)
                    .ok_or(Invalid("capture edge is missing"))?;
                let node = self
                    .plan
                    .edges()
                    .get(planned)
                    .ok_or(Invalid("capture edge is missing"))?
                    .from_index;
                maximum = maximum.max(
                    tails[node]
                        .ok_or(Invalid("automatic output tail is unbounded or overflows"))?,
                );
            }
        } else {
            let node = self.main_devices.last().copied().unwrap_or(self.main);
            maximum =
                tails[node].ok_or(Invalid("automatic output tail is unbounded or overflows"))?;
        }
        Ok(maximum)
    }
}
