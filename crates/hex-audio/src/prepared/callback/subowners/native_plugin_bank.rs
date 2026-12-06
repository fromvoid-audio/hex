//! Native endpoint banks, output transport, and parameter/editor delivery.
use super::*;

pub(in crate::prepared) struct NativePluginBank {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_sources: crate::candidate_custody::NativeEndpointBank,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    paused_native_sources: crate::candidate_custody::NativeEndpointBank,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    paused_monitor_host_frames: Option<usize>,
    plugin_callback_quantum: Option<u16>,
    output_transport: Option<Box<hex_plugin_host::transport::Callback>>,
    output_transport_cancelled: bool,
    transport_setup_open: bool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_endpoint_loans: Consumer<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_endpoint_returns: Producer<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    held_native_return: Option<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    paused_notes: input_monitor::Callback,
    native_parameter_input: Box<crate::native_parameter_input::Callback>,
    live_parameter_preview: Box<crate::live_parameter_preview::Callback>,
    foreign_parameter_delivery: crate::foreign_parameter_delivery::Callback,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    foreign_editor_delivery: crate::foreign_parameter_delivery::editor::Callback,
}

impl NativePluginBank {
    pub(in super::super) fn new(
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))] native_endpoint_loans: Consumer<
            crate::candidate_custody::NativeEndpointEnvelope,
        >,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))] native_endpoint_returns: Producer<
            crate::candidate_custody::NativeEndpointEnvelope,
        >,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        paused_notes: input_monitor::Callback,
        native_parameter_input: Box<crate::native_parameter_input::Callback>,
        live_parameter_preview: Box<crate::live_parameter_preview::Callback>,
        foreign_parameter_delivery: crate::foreign_parameter_delivery::Callback,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        foreign_editor_delivery: crate::foreign_parameter_delivery::editor::Callback,
    ) -> Result<Self, Invalid> {
        Ok(Self {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_sources: crate::candidate_custody::NativeEndpointBank::new().map_err(Invalid)?,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            paused_native_sources: crate::candidate_custody::NativeEndpointBank::new()
                .map_err(Invalid)?,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            paused_monitor_host_frames: None,
            plugin_callback_quantum: None,
            output_transport: None,
            output_transport_cancelled: false,
            transport_setup_open: true,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_endpoint_loans,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_endpoint_returns,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            held_native_return: None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            paused_notes,
            native_parameter_input,
            live_parameter_preview,
            foreign_parameter_delivery,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            foreign_editor_delivery,
        })
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn native_sources(&self) -> &crate::candidate_custody::NativeEndpointBank {
        &self.native_sources
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn native_sources_mut(&mut self) -> &mut crate::candidate_custody::NativeEndpointBank {
        &mut self.native_sources
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_native_sources(&self) -> &crate::candidate_custody::NativeEndpointBank {
        &self.paused_native_sources
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_native_sources_mut(
        &mut self,
    ) -> &mut crate::candidate_custody::NativeEndpointBank {
        &mut self.paused_native_sources
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn set_paused_monitor_host_frames(&mut self, frames: Option<usize>) {
        self.paused_monitor_host_frames = frames;
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_monitor_sources_mut(
        &mut self,
    ) -> Option<(&mut crate::candidate_custody::NativeEndpointBank, usize)> {
        self.paused_monitor_host_frames
            .map(|frames| (&mut self.paused_native_sources, frames))
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_note_render_parts_mut(
        &mut self,
    ) -> (
        &mut input_monitor::Callback,
        &mut crate::candidate_custody::NativeEndpointBank,
        &mut crate::candidate_custody::NativeEndpointBank,
        Option<usize>,
    ) {
        (
            &mut self.paused_notes,
            &mut self.native_sources,
            &mut self.paused_native_sources,
            self.paused_monitor_host_frames,
        )
    }

    #[inline]
    pub fn plugin_callback_quantum(&self) -> Option<u16> {
        self.plugin_callback_quantum
    }

    #[inline]
    pub fn set_plugin_callback_quantum(&mut self, quantum: Option<u16>) {
        self.plugin_callback_quantum = quantum;
    }

    #[inline]
    pub fn output_transport(&self) -> Option<&hex_plugin_host::transport::Callback> {
        self.output_transport.as_deref()
    }

    #[inline]
    pub fn output_transport_mut(&mut self) -> Option<&mut hex_plugin_host::transport::Callback> {
        self.output_transport.as_deref_mut()
    }

    #[inline]
    pub fn set_output_transport(
        &mut self,
        transport: Option<Box<hex_plugin_host::transport::Callback>>,
    ) {
        self.output_transport = transport;
    }

    #[inline]
    pub fn output_transport_cancelled(&self) -> bool {
        self.output_transport_cancelled
    }

    #[inline]
    pub fn revoke_forwarded_output_transport(&mut self) {
        if let Some(transport) = self.output_transport.as_mut() {
            transport.revoke();
            self.output_transport_cancelled = true;
        }
    }

    #[inline]
    pub fn transport_setup_open(&self) -> bool {
        self.transport_setup_open
    }

    #[inline]
    pub fn set_transport_setup_open(&mut self, open: bool) {
        self.transport_setup_open = open;
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn pop_native_endpoint_loan(
        &mut self,
    ) -> Option<crate::candidate_custody::NativeEndpointEnvelope> {
        self.native_endpoint_loans.pop().ok()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn take_next_native_endpoint_for_drain(
        &mut self,
    ) -> Option<crate::candidate_custody::NativeEndpointEnvelope> {
        self.held_native_return
            .take()
            .or_else(|| self.native_endpoint_loans.pop().ok())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn set_held_native_return(
        &mut self,
        endpoint: Option<crate::candidate_custody::NativeEndpointEnvelope>,
    ) {
        self.held_native_return = endpoint;
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn return_native_endpoint(
        &mut self,
        endpoint: crate::candidate_custody::NativeEndpointEnvelope,
    ) {
        if let Err(rtrb::PushError::Full(endpoint)) = self.native_endpoint_returns.push(endpoint) {
            self.held_native_return = Some(endpoint);
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn flush_held_native_return(&mut self) {
        if let Some(endpoint) = self.held_native_return.take() {
            self.return_native_endpoint(endpoint);
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn can_return_native_endpoint(&self) -> bool {
        self.held_native_return.is_none() && !self.native_endpoint_returns.is_full()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn native_endpoints_drained(&self) -> bool {
        self.native_endpoint_loans.is_empty() && self.held_native_return.is_none()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_notes(&self) -> &input_monitor::Callback {
        &self.paused_notes
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_notes_mut(&mut self) -> &mut input_monitor::Callback {
        &mut self.paused_notes
    }

    #[inline]
    pub fn native_parameter_input(&self) -> &crate::native_parameter_input::Callback {
        &self.native_parameter_input
    }

    #[inline]
    pub fn native_parameter_input_mut(&mut self) -> &mut crate::native_parameter_input::Callback {
        &mut self.native_parameter_input
    }

    #[inline]
    pub fn live_parameter_preview_mut(&mut self) -> &mut crate::live_parameter_preview::Callback {
        &mut self.live_parameter_preview
    }

    #[inline]
    pub fn foreign_parameter_delivery(&self) -> &crate::foreign_parameter_delivery::Callback {
        &self.foreign_parameter_delivery
    }

    #[inline]
    pub fn foreign_parameter_delivery_mut(
        &mut self,
    ) -> &mut crate::foreign_parameter_delivery::Callback {
        &mut self.foreign_parameter_delivery
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn foreign_editor_delivery(&self) -> &crate::foreign_parameter_delivery::editor::Callback {
        &self.foreign_editor_delivery
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn foreign_editor_delivery_mut(
        &mut self,
    ) -> &mut crate::foreign_parameter_delivery::editor::Callback {
        &mut self.foreign_editor_delivery
    }
}
