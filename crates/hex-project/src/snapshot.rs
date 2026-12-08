//! Validated, std-only metadata snapshots for storage adapters.

mod capture;
mod legacy;
mod restore;
mod restore_session;
mod restore_tracks;
mod types;
mod validate;

#[cfg(test)]
mod tests;

pub use types::*;

use crate::Invalid;
use std::collections::BTreeSet;

pub(crate) fn insert_id(
    id: u64,
    seen: &mut BTreeSet<u64>,
    max_id: &mut u64,
) -> Result<(), Invalid> {
    if id == 0 {
        return Err(Invalid("project ids must be nonzero"));
    }
    if !seen.insert(id) {
        return Err(Invalid("project ids must be globally unique"));
    }
    *max_id = (*max_id).max(id);
    Ok(())
}
