//! Exact real-runtime demand and held-role transactions. Correlation is copied
//! from the same private State/runtime; it cannot be submitted independently.
use super::*;
use hex_stream::{ProtectionRole, ReadinessProgress, ReadinessStamp};

/// Observe only a demanded audio read/decode failure. Capacity is retryable,
/// source identity has its own report, and unrelated/scalar failures do not
/// describe the audio window that is about to render.
fn current_read_failure(failure: hex_stream::StreamFailure, demanded: bool) -> bool {
    demanded
        && failure.kind == hex_stream::StreamFailureKind::DecodeFailed
        && matches!(failure.key, hex_engine::StreamResourceKey::Audio(_))
}

mod active_view;
mod state_view;
#[cfg(test)]
mod tests;

pub(crate) use active_view::{StreamOutcome, StreamProgress, StreamRenderLanes};

pub(crate) enum TempoStreamWindow<'a> {
    Forecast(&'a hex_engine::session_playback::PreparedTempoAnchor),
    Exact(&'a hex_engine::session_playback::PreparedTempoAnchor),
}

pub(crate) struct StreamInstall<'a> {
    pub(crate) domains: &'a mut [Option<DomainEnvelope>; 2],
    pub(crate) pending_play: bool,
    pub(crate) command_prefix: u64,
    pub(crate) frames: usize,
    pub(crate) fenced_restart: bool,
    pub(crate) foreign_continuation: bool,
    pub(crate) confirmed_fade: Option<u32>,
    pub(crate) tempo_cut: Option<TempoStreamWindow<'a>>,
}
pub(super) fn envelope(
    domains: &mut [Option<DomainEnvelope>; 2],
    token: AudioCandidateDomainToken,
) -> Result<&mut DomainEnvelope, hex_engine::Invalid> {
    domains
        .get_mut(token.slot)
        .and_then(Option::as_mut)
        .filter(|pages| pages.inner.token == token && pages.inner.loan.is_some())
        .ok_or(hex_engine::Invalid("exact stream page loan is unavailable"))
}
impl Workspace {
    pub(super) fn insert(
        extents: &mut [Vec<StreamResourceExtent>; 2],
        limit: usize,
        index: usize,
        extent: StreamResourceExtent,
    ) -> Result<(), hex_engine::Invalid> {
        let rows = &mut extents[index];
        let key = (extent.source, extent.page_index);
        if let Some(last) = rows.last_mut() {
            let last_key = (last.source, last.page_index);
            if key > last_key {
                if rows.len() < limit {
                    rows.push(extent);
                    return Ok(());
                }
                return Err(hex_engine::Invalid("exact stream demand capacity exceeded"));
            }
            if key == last_key {
                last.start = last.start.min(extent.start);
                last.end = last.end.max(extent.end);
                return Ok(());
            }
        } else if limit > 0 {
            rows.push(extent);
            return Ok(());
        } else {
            return Err(hex_engine::Invalid("exact stream demand capacity exceeded"));
        }
        match rows.binary_search_by_key(&key, |row| (row.source, row.page_index)) {
            Ok(index) => {
                rows[index].start = rows[index].start.min(extent.start);
                rows[index].end = rows[index].end.max(extent.end);
            }
            Err(index) if rows.len() < limit => rows.insert(index, extent),
            Err(_) => return Err(hex_engine::Invalid("exact stream demand capacity exceeded")),
        }
        Ok(())
    }
    fn cancel_pending(
        &mut self,
        refs: [Option<AudioCandidateDomainToken>; 2],
        domains: &mut [Option<DomainEnvelope>; 2],
    ) {
        if let Some(role) = self.role.take() {
            for token in refs.into_iter().flatten() {
                if let Some(stamp) = self.stamps[token.slot].take()
                    && let Ok(pages) = envelope(domains, token)
                    && let Some(loan) = pages.inner.loan.as_mut()
                {
                    let _ = loan.cancel(role, stamp.request_epoch);
                }
            }
        }
    }
}
