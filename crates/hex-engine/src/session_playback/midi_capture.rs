//! Bounded callback admission against the actual prepared route and input root.
use super::*;
use crate::{Invalid, live_keyboard_runtime::KeyboardActivationClock, midi_capture::*};
impl SessionPlayback {
    pub(crate) fn arrangement_loop_pass(&self) -> u64 {
        self.clocks.arrangement_loop_pass
    }
    pub(crate) fn midi_capture_clock(&self, route: MidiCaptureRoute) -> MidiCaptureClock {
        match route {
            MidiCaptureRoute::Arrangement => MidiCaptureClock {
                content_frame: self.clocks.arrangement_frame,
                performance_frame: self.clocks.performance_frame,
                loop_pass: self.clocks.arrangement_loop_pass,
            },
            MidiCaptureRoute::SessionMidi { .. } | MidiCaptureRoute::SessionCell { .. } => {
                MidiCaptureClock {
                    content_frame: self.clocks.performance_frame,
                    performance_frame: self.clocks.performance_frame,
                    loop_pass: 0,
                }
            }
        }
    }
    fn route_matches_binding(&self, route: &TrackRoute, binding: MidiCaptureBinding) -> bool {
        let cell = matches!(binding.route, MidiCaptureRoute::SessionCell { .. });
        if route.id != binding.track || (route.pending.is_some() && !cell) {
            return false;
        }
        match binding.route {
            MidiCaptureRoute::Arrangement => route.owner == RouteOwner::Arrangement,
            MidiCaptureRoute::SessionMidi {
                clip,
                origin,
                clock_anchor,
            } => {
                self.clock_anchor() == clock_anchor
                    && matches!(
                        route.owner,
                        RouteOwner::Session {
                            clip: active_clip,
                            origin: active_origin,
                            ..
                        } if active_clip == clip && active_origin == origin
                    )
            }
            MidiCaptureRoute::SessionCell { clock_anchor } => self.clock_anchor() == clock_anchor,
        }
    }
    // A Session pass never projects events through Arrangement loop bounds.
    // Repeating a tempo map with changes would require a periodic edit clock.
    fn capture_loop_matches(
        &self,
        binding: MidiCaptureBinding,
        active_loop: Option<(u64, u64)>,
    ) -> bool {
        match binding.route {
            MidiCaptureRoute::Arrangement => binding.loop_region == active_loop,
            MidiCaptureRoute::SessionMidi { .. } | MidiCaptureRoute::SessionCell { .. } => {
                binding.loop_region.is_none()
                    && (active_loop.is_none()
                        || self.revision.session().timing().point_count() == 1)
            }
        }
    }

    pub(crate) fn arm_midi_capture(
        &mut self,
        binding: MidiCaptureBinding,
        clock: &KeyboardActivationClock,
    ) -> Result<MidiCaptureClock, Invalid> {
        let active_loop = self
            .loop_region()
            .map(|region| (region.start(), region.end()));
        let loop_valid = self.capture_loop_matches(binding, active_loop);
        let window = binding.first_frame..binding.end_frame;
        let position_valid = match binding.route {
            MidiCaptureRoute::Arrangement => match active_loop {
                Some((start, end)) => start < end && self.clocks.arrangement_frame < end,
                None => window.contains(&self.clocks.arrangement_frame),
            },
            MidiCaptureRoute::SessionMidi { .. } | MidiCaptureRoute::SessionCell { .. } => {
                window.contains(&self.clocks.performance_frame)
            }
        };
        if binding.take_id == 0
            || binding.output_epoch == 0
            || binding.sample_rate != self.revision.arrangement().sample_rate()
            || binding.first_frame >= binding.end_frame
            || !loop_valid
            || !position_valid
        {
            return Err(Invalid(
                "midi capture requires a playing arrangement or active console clip",
            ));
        }
        let latency = u64::from(self.graph_output_latency_frames());
        binding
            .end_frame
            .checked_add(latency)
            .ok_or(Invalid("midi capture latency exceeds frame range"))?;
        if !self.capture_route_supported() {
            return Err(Invalid(
                "midi capture requires a playing arrangement or active console clip",
            ));
        }
        let route = self
            .route_state
            .routes
            .iter()
            .position(|route| self.route_matches_binding(route, binding))
            .ok_or(Invalid("midi capture route is unavailable"))?;
        if let Some(keyboard) = self.live_input.computer_keyboard.as_mut() {
            keyboard.arm_capture(binding, clock, route, latency)?;
        } else if self.foreign_arrangement.has_capture() {
            self.foreign_arrangement
                .arm_capture(binding, clock, route, latency)?;
        } else {
            return Err(Invalid("midi recording input was not prepared"));
        }
        Ok(self.midi_capture_clock(binding.route))
    }
    fn capture_route_supported(&self) -> bool {
        self.clocks.playing
            && !self.handoff_policy.linear_arrangement_export
            && !self.handoff_policy.current_sampler_console
    }
    /// Join the renders of one host quantum into a single delivered batch.
    /// Streamed audio can split a quantum, or hold it without rendering.
    pub(crate) fn begin_midi_capture_quantum(&mut self) {
        let active_loop = self
            .active_loop_region()
            .map(|region| (region.start(), region.end()));
        let capture = match self.live_input.computer_keyboard.as_mut() {
            Some(keyboard) => keyboard.capture.as_deref_mut(),
            None => self.foreign_arrangement.capture_mut(),
        };
        if let Some(capture) = capture {
            capture.begin_quantum();
            // The previous quantum may still be awaiting output confirmation at
            // handoff. Only a new quantum can adopt the new wrap rule.
            if let Some(binding) = capture.binding.as_mut()
                && matches!(binding.route, MidiCaptureRoute::Arrangement)
            {
                binding.loop_region = active_loop;
            }
        }
    }
    pub(super) fn begin_midi_capture_render(&mut self, frames: usize) {
        let supported = self.capture_route_supported();
        let active_loop = self
            .active_loop_region()
            .map(|region| (region.start(), region.end()));
        if self.live_input.computer_keyboard.is_none() {
            if !self.foreign_arrangement.has_capture() {
                return;
            }
            self.foreign_arrangement.hide_capture_render();
            let Some(binding) = self.foreign_arrangement.capture_binding() else {
                return;
            };
            let Some(route_index) = self.foreign_arrangement.capture_route_index() else {
                self.foreign_arrangement
                    .fail_capture(MidiCaptureFault::InputChanged);
                return;
            };
            let loop_matches = self.capture_loop_matches(binding, active_loop);
            let route_supported = self
                .route_state
                .routes
                .get(route_index)
                .is_some_and(|route| self.route_matches_binding(route, binding));
            if !supported || !route_supported || !loop_matches {
                self.foreign_arrangement
                    .fail_capture(MidiCaptureFault::RouteChanged);
                return;
            }
            let keys_supported = self
                .foreign_arrangement
                .capture_ordered_keys_active(binding);
            if !keys_supported
                || !self
                    .foreign_arrangement
                    .validate_capture_input(binding, None)
            {
                let fault = self.foreign_arrangement.capture_input_fault(binding);
                self.foreign_arrangement.fail_capture(fault);
                return;
            }
            let capture_clock = self.midi_capture_clock(binding.route);
            self.foreign_arrangement.begin_capture_render(
                capture_clock.content_frame,
                capture_clock.performance_frame,
                capture_clock.loop_pass,
                frames,
            );
            return;
        }
        let Some(keyboard) = self.live_input.computer_keyboard.as_mut() else {
            return;
        };
        keyboard.hide_capture_render();
        let Some(capture) = keyboard
            .capture
            .as_ref()
            .filter(|capture| capture.is_active())
        else {
            return;
        };
        let Some(binding) = capture.route_binding() else {
            keyboard.fail_capture(MidiCaptureFault::InputChanged);
            return;
        };
        let route_index = capture.route;
        let loop_matches = self.capture_loop_matches(binding, active_loop);
        let route_supported = self
            .route_state
            .routes
            .get(route_index)
            .is_some_and(|route| self.route_matches_binding(route, binding));
        let capture_clock = self.midi_capture_clock(binding.route);
        let Some(keyboard) = self.live_input.computer_keyboard.as_mut() else {
            return;
        };
        let keys_supported = keyboard
            .input
            .lease()
            .and_then(|input| input.ordered_keys.as_ref())
            .is_some_and(|queue| queue.active(binding.keys));
        if !supported || !route_supported || !loop_matches {
            keyboard.fail_capture(MidiCaptureFault::RouteChanged);
            return;
        }
        if !keys_supported || !keyboard.validate_capture_input(binding, None) {
            let fault = if keyboard.input.lease().is_some_and(|input| {
                !input.is_cancelled()
                    && (input.ordered_keys_faulted(binding.keys)
                        || binding.hardware.is_some_and(|token| {
                            input
                                .live_notes()
                                .is_some_and(|live| live.activation_rejected(token))
                        }))
            }) {
                MidiCaptureFault::Capacity
            } else {
                MidiCaptureFault::InputChanged
            };
            keyboard.fail_capture(fault);
            return;
        }
        if let Some(capture) = &mut keyboard.capture
            && capture
                .begin(
                    capture_clock.content_frame,
                    capture_clock.performance_frame,
                    capture_clock.loop_pass,
                    frames,
                )
                .is_err()
        {
            capture.fail(MidiCaptureFault::Clock);
        }
    }
    pub(super) fn seal_midi_capture_render(&mut self) {
        if self.live_input.computer_keyboard.is_none() {
            self.foreign_arrangement.seal_capture_render();
            return;
        }
        let Some(keyboard) = &mut self.live_input.computer_keyboard else {
            return;
        };
        let Some(binding) = keyboard
            .capture
            .as_ref()
            .filter(|capture| capture.is_active())
            .and_then(|capture| capture.binding)
        else {
            return;
        };
        // A producer refusal during rendering must not be hidden by a concurrent
        // normal Finish. Output-clock revocation is deliberately not rechecked:
        // this batch describes an already rendered transaction, and the caller
        // still validates its delivered host chunk and Stop intent.
        let fault = keyboard.input.lease().and_then(|input| {
            if input.is_cancelled() {
                Some(MidiCaptureFault::InputChanged)
            } else if input.ordered_keys_faulted(binding.keys)
                || binding.hardware.is_some_and(|token| {
                    input
                        .live_notes()
                        .is_some_and(|live| live.activation_rejected(token))
                })
            {
                Some(MidiCaptureFault::Capacity)
            } else if input
                .ordered_keys
                .as_ref()
                .is_none_or(|queue| !queue.active(binding.keys))
                || match binding.hardware {
                    Some(token) => input
                        .live_notes()
                        .is_none_or(|live| !live.same_current_activation(token)),
                    None => input.live_notes().is_some_and(|live| !live.is_cancelled()),
                }
            {
                Some(MidiCaptureFault::InputChanged)
            } else {
                None
            }
        });
        if let Some(fault) = fault {
            keyboard.fail_capture(fault);
            return;
        }
        if let Some(capture) = &mut keyboard.capture {
            capture.seal();
        }
    }
    pub(super) fn fail_midi_capture_render(&mut self) {
        if let Some(keyboard) = self.live_input.computer_keyboard.as_mut() {
            keyboard.fail_capture(MidiCaptureFault::RenderFailed);
        }
        self.foreign_arrangement
            .fail_capture(MidiCaptureFault::RenderFailed);
    }
    pub(crate) fn midi_capture_render(
        &self,
        take_id: u64,
    ) -> Result<Option<MidiCaptureRender<'_>>, Invalid> {
        if let Some(keyboard) = self.live_input.computer_keyboard.as_ref() {
            keyboard.capture_render(take_id)
        } else {
            self.foreign_arrangement.capture_render(take_id)
        }
    }
    pub(crate) fn finish_midi_capture(
        &mut self,
        take_id: u64,
    ) -> Result<MidiCaptureClock, Invalid> {
        if let Some(keyboard) = self.live_input.computer_keyboard.as_mut() {
            let route = keyboard
                .capture
                .as_ref()
                .and_then(|capture| capture.binding)
                .filter(|binding| binding.take_id == take_id)
                .map_or(MidiCaptureRoute::Arrangement, |binding| binding.route);
            keyboard.finish_capture(take_id)?;
            return Ok(self.midi_capture_clock(route));
        }
        if self.foreign_arrangement.has_capture() {
            let route = self
                .foreign_arrangement
                .capture_binding_for(take_id)
                .map_or(MidiCaptureRoute::Arrangement, |binding| binding.route);
            self.foreign_arrangement.finish_capture(take_id)?;
            return Ok(self.midi_capture_clock(route));
        }
        Err(Invalid("midi recording input was not prepared"))
    }
    pub(crate) fn midi_capture_finish_fault(&self, take_id: u64) -> Option<MidiCaptureFault> {
        if let Some(keyboard) = self.live_input.computer_keyboard.as_ref() {
            return keyboard.capture_finish_fault(take_id);
        }
        self.foreign_arrangement.capture_finish_fault(take_id)
    }
    pub(crate) fn midi_capture_fault(&self, take_id: u64) -> Option<MidiCaptureFault> {
        if let Some(keyboard) = self.live_input.computer_keyboard.as_ref() {
            keyboard
                .capture
                .as_ref()?
                .binding
                .filter(|binding| binding.take_id == take_id)?;
            return keyboard.capture.as_ref()?.faulted;
        }
        self.foreign_arrangement.capture_fault(take_id)
    }
    /// A replacement graph refuses a running take it cannot continue. The take
    /// then stays with the graph that is already playing.
    pub(super) fn midi_capture_blocks_inheritance(&self, previous: &Self) -> bool {
        self.midi_capture_active()
            || (previous.midi_capture_active() && !self.can_carry_midi_capture_from(previous))
    }
    fn capture_loop_compatible(&self, previous: &Self) -> bool {
        let old = previous.revision.arrangement().loop_region();
        let new = self.revision.arrangement().loop_region();
        if old == new {
            return self.loop_region() == previous.loop_region();
        }
        let (Some(old), Some(new)) = (old, new) else {
            return false;
        };
        old.start() == new.start()
            && old.end() == new.end()
            && old.enabled() != new.enabled()
            && previous.handoff_policy.transient_loop.is_none()
            && self.handoff_policy.transient_loop.is_none()
            && self
                .revision
                .session()
                .timing()
                .same_map(previous.revision.session().timing())
            && previous
                .active_capture_binding()
                .is_some_and(|binding| match binding.route {
                    MidiCaptureRoute::Arrangement => true,
                    MidiCaptureRoute::SessionMidi { .. } => {
                        self.revision.session().timing().point_count() == 1
                    }
                    MidiCaptureRoute::SessionCell { .. } => false,
                })
    }

    /// Keep a running take on the same input, instrument and latency.
    /// A same-scope loop toggle changes only the next wrap deadline.
    pub(crate) fn can_carry_midi_capture_from(&self, previous: &Self) -> bool {
        if !previous.capture_route_supported()
            || self.handoff_policy.live_restart
            || self.handoff_policy.linear_arrangement_export
            || self.handoff_policy.current_sampler_console
            || !self.capture_loop_compatible(previous)
            || self.revision.arrangement().sample_rate()
                != previous.revision.arrangement().sample_rate()
            || self.graph_output_latency_frames() != previous.graph_output_latency_frames()
        {
            return false;
        }
        match (
            self.live_input.computer_keyboard.as_ref(),
            previous.live_input.computer_keyboard.as_ref(),
        ) {
            (Some(next), Some(old)) => next.can_carry_capture_from(old),
            (None, None) => self
                .foreign_arrangement
                .can_carry_capture_from(&previous.foreign_arrangement),
            _ => false,
        }
    }
    /// Move a running take once the session state has committed. The storage
    /// changes owner whole, so notes already accepted in this host
    /// quantum stay in its batch. Nothing is allocated or dropped.
    pub(crate) fn carry_midi_capture_from(&mut self, previous: &mut Self) {
        if !previous.midi_capture_active() {
            return;
        }
        let capture = if let Some(keyboard) = self.live_input.computer_keyboard.as_mut() {
            let Some(old) = previous.live_input.computer_keyboard.as_mut() else {
                return;
            };
            std::mem::swap(&mut keyboard.capture, &mut old.capture);
            keyboard.capture.as_deref_mut()
        } else {
            self.foreign_arrangement
                .swap_capture(&mut previous.foreign_arrangement);
            self.foreign_arrangement.capture_mut()
        };
        let Some(capture) = capture else {
            return;
        };
        let Some(route) = capture.binding.and_then(|binding| {
            self.route_state
                .routes
                .iter()
                .position(|route| route.id == binding.track)
        }) else {
            capture.fail(MidiCaptureFault::RouteChanged);
            return;
        };
        // A saved region switch re-anchors the clock at the cut, even at
        // constant tempo. Only the already validated same-scope transfer can
        // adopt that anchor. Leave the delivery identity and origin intact.
        if self.revision.arrangement().loop_region()
            != previous.revision.arrangement().loop_region()
        {
            capture.route_anchor = self.clocks.anchor;
        }
        // The next render still verifies the route's owner and the input.
        capture.route = route;
    }
    fn active_capture_binding(&self) -> Option<MidiCaptureBinding> {
        self.live_input
            .computer_keyboard
            .as_ref()
            .map_or(self.foreign_arrangement.capture_ref(), |keyboard| {
                keyboard.capture.as_deref()
            })
            .filter(|capture| capture.is_active())
            .and_then(|capture| capture.binding)
    }
    pub(crate) fn midi_capture_carries(&self, take_id: u64) -> bool {
        self.active_capture_binding()
            .is_some_and(|binding| binding.take_id == take_id)
    }
    pub(crate) fn has_recording_monitor(&self) -> bool {
        self.live_input
            .computer_keyboard
            .as_ref()
            .is_some_and(|k| k.has_recording_monitor())
            || self.foreign_arrangement.has_recording_monitor()
    }

    pub(crate) fn midi_capture_active(&self) -> bool {
        self.live_input
            .computer_keyboard
            .as_ref()
            .is_some_and(|keyboard| keyboard.midi_capture_active())
            || self.foreign_arrangement.midi_capture_active()
    }
}
