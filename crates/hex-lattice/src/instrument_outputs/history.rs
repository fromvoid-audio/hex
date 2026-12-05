use super::*;

/// Atomic one-step edits over a `NativeMultiOutputPlan`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NativeMultiOutputEdit {
    AddRoute(NativeMultiOutputRoute),
    RemoveRoute(NonZeroU64),
    DisconnectPort(NativeOutputPortId),
    SetRouteGain {
        route_id: NonZeroU64,
        gain: f32,
    },
    SetRouteEnabled {
        route_id: NonZeroU64,
        enabled: bool,
    },
    SetRouteDestination {
        route_id: NonZeroU64,
        destination: NativeOutputDestination,
    },
}

/// Atomic one-step Undo/Redo history over a `NativeMultiOutputPlan`.
#[derive(Clone, Debug)]
pub struct NativeMultiOutputHistory {
    current: NativeMultiOutputPlan,
    undo_stack: Vec<NativeMultiOutputPlan>,
    redo_stack: Vec<NativeMultiOutputPlan>,
}

impl NativeMultiOutputHistory {
    pub fn new(
        initial: NativeMultiOutputPlan,
        ports: &[NativeOutputPortDescriptor],
        topology: &NativeMultiOutputTopology,
        limits: &NativeMultiOutputLimits,
    ) -> Result<Self, MultiOutputRoutingError> {
        initial.validate(ports, topology, limits)?;
        Ok(Self {
            current: initial,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        })
    }

    pub fn current(&self) -> &NativeMultiOutputPlan {
        &self.current
    }

    pub fn apply(
        &mut self,
        edit: NativeMultiOutputEdit,
        ports: &[NativeOutputPortDescriptor],
        topology: &NativeMultiOutputTopology,
        limits: &NativeMultiOutputLimits,
    ) -> Result<&NativeMultiOutputPlan, MultiOutputRoutingError> {
        let mut candidate = self.current.clone();
        match edit {
            NativeMultiOutputEdit::AddRoute(route) => candidate.routes.push(route),
            NativeMultiOutputEdit::RemoveRoute(id) => {
                let pos = candidate
                    .routes
                    .iter()
                    .position(|r| r.route_id == id)
                    .ok_or(MultiOutputRoutingError::RouteNotFound)?;
                candidate.routes.remove(pos);
            }
            NativeMultiOutputEdit::DisconnectPort(port_id) => {
                for route in &mut candidate.routes {
                    if route.port_id == port_id {
                        route.destination = NativeOutputDestination::Unconnected;
                    }
                }
            }
            NativeMultiOutputEdit::SetRouteGain { route_id, gain } => {
                let route = candidate
                    .routes
                    .iter_mut()
                    .find(|r| r.route_id == route_id)
                    .ok_or(MultiOutputRoutingError::RouteNotFound)?;
                route.gain = gain;
            }
            NativeMultiOutputEdit::SetRouteEnabled { route_id, enabled } => {
                let route = candidate
                    .routes
                    .iter_mut()
                    .find(|r| r.route_id == route_id)
                    .ok_or(MultiOutputRoutingError::RouteNotFound)?;
                route.enabled = enabled;
            }
            NativeMultiOutputEdit::SetRouteDestination {
                route_id,
                destination,
            } => {
                let route = candidate
                    .routes
                    .iter_mut()
                    .find(|r| r.route_id == route_id)
                    .ok_or(MultiOutputRoutingError::RouteNotFound)?;
                route.destination = destination;
            }
        }
        candidate.validate(ports, topology, limits)?;
        let prev = std::mem::replace(&mut self.current, candidate);
        self.undo_stack.push(prev);
        self.redo_stack.clear();
        Ok(&self.current)
    }

    pub fn undo(&mut self) -> Option<&NativeMultiOutputPlan> {
        let prev = self.undo_stack.pop()?;
        let cur = std::mem::replace(&mut self.current, prev);
        self.redo_stack.push(cur);
        Some(&self.current)
    }

    pub fn redo(&mut self) -> Option<&NativeMultiOutputPlan> {
        let next = self.redo_stack.pop()?;
        let cur = std::mem::replace(&mut self.current, next);
        self.undo_stack.push(cur);
        Some(&self.current)
    }
}
