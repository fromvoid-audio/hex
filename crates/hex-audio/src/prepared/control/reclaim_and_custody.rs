//! Bounded control-thread reclamation, native candidate custody, and shutdown signaling.

use super::super::*;
use super::PublicationControl;

impl PublicationControl {
    /// Bounded reclamation on the control thread, including final PCM drops.
    pub fn reclaim(&mut self) -> usize {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.paused_notes.reclaim();
        self.status.retire_stopped_edit_on_control();
        let mut count = 0;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        for _ in 0..NATIVE_ENDPOINT_QUEUE_CAPACITY {
            let endpoint = self.held_native_return.take().or_else(|| {
                self.native_endpoint_returns
                    .as_mut()
                    .and_then(|r| r.pop().ok())
            });
            let Some(endpoint) = endpoint else {
                break;
            };
            if let Err(endpoint) = self.candidate_root.ingest_native_endpoint(endpoint) {
                self.held_native_return = Some(endpoint);
                break;
            }
            count += 1;
        }
        for _ in 0..RETIRED {
            let publication = self
                .held_control_return
                .take()
                .or_else(|| self.retired.as_mut().and_then(|r| r.pop().ok()));
            let Some(publication) = publication else {
                break;
            };
            match publication {
                ReturnedPublication::Domain(pages) => {
                    if let Err(pages) = self.candidate_root.ingest_pages(pages) {
                        self.held_control_return = Some(ReturnedPublication::Domain(pages));
                        break;
                    }
                }
                ReturnedPublication::Eligible(value) => {
                    if let Err(value) = self.candidate_root.ingest_eligible(value) {
                        self.held_control_return = Some(ReturnedPublication::Eligible(value));
                        break;
                    }
                }
                ReturnedPublication::Ordinary(mut publication) => {
                    publication.release_streams_on_control(&self.candidate_root);
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    if let Some((references, binding)) = publication
                        .native_references
                        .as_ref()
                        .zip(publication.playback.retired_foreign_instrument())
                    {
                        references.retire_displaced_instrument_on_control(binding);
                    }
                    let frames = publication.pcm_frames;
                    let forwarded = publication.forwarded_pcm;
                    if let Some(resources) = self.device_resources.as_mut() {
                        if let Err(playback) = resources.retire_on_control(publication.playback) {
                            publication.playback = playback;
                            self.held_control_return =
                                Some(ReturnedPublication::Ordinary(publication));
                            break;
                        }
                    } else {
                        drop(publication.playback);
                    } // actual owner destruction precedes obligation release
                    if forwarded {
                        if let Some(bridge) = &self.resident_forwarding {
                            bridge.release_pcm_after_drop(frames);
                        }
                    } else {
                        self.legacy_pcm_frames = self
                            .legacy_pcm_frames
                            .checked_sub(frames)
                            .unwrap_or(u64::MAX);
                    }
                }
            }
            count += 1;
        }
        crate::lifecycle::request_candidate_cleanup(&self.candidate_root);
        count
    }

    pub(crate) fn enable_native_custody(&mut self) -> Result<(), String> {
        crate::lifecycle::prepare_candidate_cleanup()?;
        self.native_custody = true;
        Ok(())
    }

    pub(crate) fn native_candidate_root(&self) -> crate::candidate_custody::CandidateRoot {
        self.candidate_root.clone()
    }

    /// Opt in only on a vacant native channel. This reserves retained domain
    /// DATA, not native installation, page readiness or complete scalar costs.
    pub fn configure_audio_candidate_domains(
        &mut self,
        reservation: crate::AudioCandidateDomainReservation,
    ) -> Result<(), &'static str> {
        if self.device_resources.is_some()
            || self.status.client_exposed.load(Acquire)
            || !self.native_custody
            || self.revision != 0
            || self.status.closing.load(Acquire)
            || self.status.publication_pending.load(Acquire)
            || self.held_control_return.is_some()
            || self.latest_fresh_runtime_cancellation.is_some()
        {
            return Err("constructor publication requires a vacant native channel");
        }
        self.candidate_root.configure_domains(reservation)
    }

    /// Retains one actual factory pair in a fixed Root cell. Successful custody
    /// may already be closing; the token does not promise publication/readiness.
    pub fn register_audio_candidate_domain(
        &mut self,
        domain: crate::CandidateDomain,
    ) -> Result<crate::AudioCandidateDomainToken, Box<crate::AudioCandidateDomainRefusal>> {
        self.candidate_root.register_domain(domain)
    }

    pub fn retire_audio_candidate_domain(
        &mut self,
        token: crate::AudioCandidateDomainToken,
    ) -> bool {
        self.candidate_root.retire_domain(token)
    }

    /// Moves an already READY scalar report; never joins or destroys endpoints.
    pub fn recover_audio_candidate_domain(
        &mut self,
        token: crate::AudioCandidateDomainToken,
    ) -> Option<hex_stream::PagePoolReport> {
        self.candidate_root.recover_domain(token)
    }

    /// Nonblocking observation. None includes temporary lifecycle contention;
    /// it does not establish zero occupancy or release any reservation.
    pub fn audio_candidate_domain_usage(&self) -> Option<crate::AudioCandidateDomainUsage> {
        self.candidate_root.domain_usage()
    }

    pub fn recover_audio_candidate(
        &mut self,
        ticket: &crate::AudioCandidateTicket,
    ) -> Option<crate::AudioCandidateRecovery> {
        // Caller polls ordinary return ingestion with reclaim(); this method
        // only moves a READY original bank/receipt, with no destructor or join.
        self.candidate_root.recover(ticket)
    }

    pub fn audio_candidate_custody(&self) -> crate::AudioCandidateCustodyReport {
        self.candidate_root.report()
    }

    pub fn request_shutdown(&mut self) {
        self.status.closing.store(true, Release);
        self.status.keyboard_activation.revoke_reserved_prefix();
        self.status.sampler_keyboard.revoke_all();
        if let Some(reaper) = self.output_transport_reaper.as_ref() {
            reaper.revoke();
        }
        self.status.pending_stop_marker.store(
            self.status.admitted_ticket.load(Acquire).saturating_add(1),
            Release,
        );
    }
}
