//! Control reservation and the same real publication/return rings. This owning
//! seam does not itself grant native installation or page readiness.
#[cfg(test)]
use super::*;

mod callback;
mod control_domains;
mod control_publish;
#[cfg(test)]
pub(super) mod tests;
