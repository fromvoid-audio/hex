//! One nonwaiting controller query through the original serialized reader.
//! SDK getters run on the helper main lane while ordinary processing continues.
use super::exchange::{self, ExchangeChannel};
use super::*;
use protocol::{ControllerRequest, ParameterPageProgress, ParameterPageQuery};

mod automation;
pub use automation::{AuthoredParameterExtensionProgress, AuthoredParameterMetadata};

#[derive(Clone, Copy)]
pub(super) struct PendingPage {
    operation: u64,
    query: ControllerRequest,
    until: Instant,
    authored: Option<automation::AuthoredTarget>,
}

impl Prepared {
    /// Admit one bounded metadata page or read-only SDK conversion. This exchange returns
    /// pending without waiting for a controller getter. A second begin refuses
    /// without disturbing the first query; rows never identify edit targets.
    pub fn begin_parameter_page_on_worker(&mut self, query: ParameterPageQuery) -> Result<()> {
        self.begin_controller_request_on_worker(query.into())
    }

    /// Includes the editor toggle on the same one-request lane and source.
    pub fn begin_controller_request_on_worker(&mut self, query: ControllerRequest) -> Result<()> {
        self.begin_controller_request_until(query, end_after(self.limits.startup)?)
    }

    fn begin_controller_request_until(
        &mut self,
        query: ControllerRequest,
        until: Instant,
    ) -> Result<()> {
        if self.parameter_page.is_some() {
            return Err(Error::Protocol("controller page is still pending"));
        }
        if let Some(control) = self.control.as_mut() {
            let result = control.begin_controller_request_until(query, until);
            if control.is_faulted() {
                self.faulted = true;
                self.lease.cancel_native();
            }
            return result;
        }
        self.begin_controller_request_on_audio_channel(query, until)
    }

    fn begin_controller_request_on_audio_channel(
        &mut self,
        query: ControllerRequest,
        until: Instant,
    ) -> Result<()> {
        query.validate()?;
        self.require_live_epoch()?;
        if self.parameter_page.is_some() {
            return Err(Error::Protocol("controller page is still pending"));
        }
        if Instant::now() >= until {
            return Err(Error::Timeout);
        }
        let operation = self
            .parameter_page_sequence
            .checked_add(1)
            .ok_or(Error::Protocol("controller page operation exhausted"))?;
        if !self.controller_page_gate.try_acquire() {
            return Err(Error::Protocol("controller page is still pending"));
        }
        let pending = PendingPage {
            operation,
            query,
            until,
            authored: None,
        };
        let sequence = self.sequence;
        let mut io = ExchangeChannel {
            channel: &mut self.lease.channel,
            packet: &mut self.packet,
            config: &self.config,
            cancellation: &self.lease.cancellation,
            exchange_limit: self.limits.exchange,
        };
        let outcome = exchange::parameter_page_exchange(
            &mut io,
            sequence,
            pending.operation,
            pending.query,
            pending.until,
            false,
        )
        .and_then(|res| {
            self.require_live_epoch()?;
            Ok(res)
        });
        match outcome {
            Ok(ParameterPageProgress::Pending) => {
                self.parameter_page = Some(pending);
                self.parameter_page_sequence = operation;
                Ok(())
            }
            Ok(_) => {
                self.controller_page_gate.release();
                self.refuse_parameter_page(Error::Protocol(
                    "controller page completed before admission",
                ))
            }
            Err(error) => {
                self.controller_page_gate.release();
                self.refuse_parameter_page(error)
            }
        }
    }

    /// Poll once on the same reader. Changed is normal invalidation, not a
    /// processor fault. A completed page owns bounded copied data only and
    /// grants no canonical edit, SDK object, source custody or publication.
    pub fn poll_parameter_page_on_worker(&mut self) -> Result<ParameterPageProgress> {
        if self
            .parameter_page
            .is_some_and(|page| page.authored.is_some())
        {
            return Err(Error::Protocol("authored parameter extension is pending"));
        }
        if let Some(control) = self.control.as_mut() {
            let result = control.poll_parameter_page_on_control();
            if control.is_faulted() {
                self.faulted = true;
                self.lease.cancel_native();
            }
            return result;
        }
        self.poll_parameter_page()
    }

    fn poll_parameter_page(&mut self) -> Result<ParameterPageProgress> {
        self.require_live_epoch()?;
        let pending = self
            .parameter_page
            .ok_or(Error::Protocol("controller page is not pending"))?;
        let sequence = self.sequence;
        let mut io = ExchangeChannel {
            channel: &mut self.lease.channel,
            packet: &mut self.packet,
            config: &self.config,
            cancellation: &self.lease.cancellation,
            exchange_limit: self.limits.exchange,
        };
        let outcome = exchange::parameter_page_exchange(
            &mut io,
            sequence,
            pending.operation,
            pending.query,
            pending.until,
            true,
        )
        .and_then(|res| {
            self.require_live_epoch()?;
            Ok(res)
        });
        match outcome {
            Ok(result) => {
                if !matches!(result, ParameterPageProgress::Pending) {
                    self.parameter_page = None;
                    self.controller_page_gate.release();
                }
                Ok(result)
            }
            Err(error) => {
                self.parameter_page = None;
                self.controller_page_gate.release();
                self.refuse_parameter_page(error)
            }
        }
    }

    pub(super) fn check_parameter_page_deadline(&self) -> Result<()> {
        if self
            .parameter_page
            .is_some_and(|page| Instant::now() >= page.until)
        {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    fn refuse_parameter_page<T>(&mut self, error: Error) -> Result<T> {
        self.faulted = true;
        self.lease.cancel_native();
        Err(error)
    }
}

impl Quiescent {
    /// Same original stopped reader; querying never invents process/flush work.
    pub fn begin_parameter_page_on_control(&mut self, query: ParameterPageQuery) -> Result<()> {
        let until = end_after(self.instance.limits.startup)?;
        self.instance
            .begin_controller_request_on_audio_channel(query.into(), until)
    }
    pub fn poll_parameter_page_on_control(&mut self) -> Result<ParameterPageProgress> {
        self.instance.poll_parameter_page()
    }
}
