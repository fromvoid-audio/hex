//! Align control signals once per distinct fader. Borrow those aligned
//! samples by slot ID and keep an optional real processor sidechain separate.
use super::*;
use crate::native_parameter_input::StageKeys;
use hex_lattice::{MAX_MODULATION_SOURCES, ModulationInputs, ModulationSourceId};

type Bindings<'a> = [(ModulationSourceId, &'a [Frame]); MAX_MODULATION_SOURCES];

pub(super) fn process_edge(
    graph: &SignalGraph,
    delays: &mut CompensationRuntime,
    index: usize,
    frames: &mut [Frame],
) -> Result<(), Invalid> {
    let index = *graph
        .pre_main_edges
        .get(index)
        .ok_or(Invalid("mapped delay edge is missing"))?;
    delays.process_edge_in_place(index, frames).map_err(error)
}

pub(super) struct ControlRuntime<'d, 'a> {
    pub graph: &'a SignalGraph,
    pub delay_graph: &'a SignalGraph,
    pub delays: &'d mut CompensationRuntime,
    pub key_taps: &'a [Frame],
    pub extra_keys: &'a mut [[Frame; 256]],
}

impl<'a> ControlRuntime<'_, 'a> {
    pub(super) fn align_keys(
        self,
        node: usize,
        frames: &mut [Frame],
        primary: &'a mut [Frame],
        block_taps: Option<&[[Frame; 256]]>,
        bindings: &'a mut Option<Bindings<'a>>,
    ) -> Result<Option<StageKeys<'a>>, Invalid> {
        let Some(stage) = self.graph.key_stages.get(node).and_then(Option::as_ref) else {
            return Ok(None);
        };
        let count = frames.len();
        process_edge(self.delay_graph, self.delays, stage.main_edge, frames)?;
        for (lane, tap) in stage.taps.iter().enumerate() {
            let dest = if lane == 0 {
                &mut *primary
            } else {
                &mut self.extra_keys[lane - 1][..count]
            };
            if let Some(taps) = block_taps {
                let source = taps
                    .get(tap.source_track)
                    .ok_or(Invalid("control source is missing"))?;
                dest.copy_from_slice(&source[..count]);
            } else {
                dest[0] = self.key_taps[tap.source_track];
            }
            process_edge(self.delay_graph, self.delays, tap.key_edge, dest)?;
        }
        let modulation = if let Some(&(first, _)) = stage.bindings.first() {
            let lanes = bindings.insert([(first, &[]); MAX_MODULATION_SOURCES]);
            let lanes = lanes
                .get_mut(..stage.bindings.len())
                .ok_or(Invalid("too many modulation inputs"))?;
            for (slot, &(id, lane)) in lanes.iter_mut().zip(&stage.bindings) {
                *slot = (
                    id,
                    if lane == 0 {
                        primary
                    } else {
                        &self.extra_keys[lane - 1][..count]
                    },
                );
            }
            ModulationInputs::new(lanes).map_err(|_| Invalid("invalid modulation input lanes"))?
        } else {
            ModulationInputs::default()
        };
        Ok(Some(StageKeys {
            sidechain: stage.sidechain.then_some(primary),
            modulation,
        }))
    }
}
