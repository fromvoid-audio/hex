//! # Purpose
//! Own strict canonical project metadata serialization, recoverable file and folder publication and independent
//! source-bound automation recording drafts and disposable playback extents. Drafts are not canonical lane references.
//!
//! # Dependencies
//! Uses hex-project, hex-text, hex-tuning, hex-lattice-contract, hex-plugin-state, base64, serde/serde_json, sha2 and fs2, plus
//! tempfile for anonymous scratch storage, libc errno/flags, rustix's safe exclusive rename for create-new publication and its safe
//! xattr calls to keep a replaced project's extended attributes, and same-file on Windows
//! for hardlink/alias file identity checks.
//!
//! # Does not own
//! Does not decode PCM, construct DSP, access callback state or silently convert unsupported
//! formats. Unsupported/malformed input refuses without rewriting the original file.
//! Interrupted-save temporaries remain for deliberate inspection: their names and ages do not
//! establish ownership or authorize deletion.
pub mod automation_draft;
mod browser_copy;
pub use browser_copy::copy_browser_entry;
pub mod device_packages;
pub mod factory_library;
mod files;
mod journal;
pub mod library_item;
pub mod preset;
pub mod project_folder;
pub mod project_name;
mod publication;
pub use hex_text as text;
pub mod tuning_library;
pub use journal::{
    Journal, JournalFingerprint, JournalRestartOutcome, JournalRestartToken, MAX_UNTITLED_SLOTS,
    UntitledSlotClaim, journal_lock_path, journal_path, load_journal, restart_journal,
    untitled_owner_path, untitled_slot_path,
};
mod audio_edit;
mod decode;
mod encode;
mod error;
mod extended_attributes;
mod framing;
pub mod playback_cache;
mod replacement;
mod schema;
pub mod temporaries;
#[cfg(test)]
pub(crate) mod test_temp;
mod versions;
mod volume_identity;
pub mod wav_analysis;

pub use decode::decode;
#[cfg(test)]
pub(crate) use decode::decode_impl_within;
pub(crate) use decode::validation::{
    contains_extended_frame_events, contains_larger_device_state, contains_leading_audio_once,
};
pub(crate) use decode::{decode_base, decode_with_metadata};
pub(crate) use encode::encode_base;
pub use encode::{
    capabilities_for, encode, encode_capability_manifest, encode_schema20, encode_schema22,
    schema_version_for,
};
#[cfg(test)]
pub(crate) use encode::{encode_prior, encode_stacked_legacy};
pub use error::{JournalChange, StorageError};
pub use extended_attributes::MetadataWarning;
pub use files::{
    FileToken, SaveNewOutcome, load, load_with_token, matches_any_existing_file,
    open_regular_nofollow, same_existing_file, save_new, save_new_with_outcome,
    save_new_with_token, sync_directory,
};
pub(crate) use framing::{
    DecodedDocument, encode_document, encode_document_with_capacity, inspect_document_header,
    record_json_parse,
};
#[cfg(test)]
pub(crate) use framing::{json_parse_count, reset_json_parse_count};
pub(crate) use hex_project::Project;
pub use replacement::{
    PreparedReplacement, RecoveryDocument, ReplaceOutcome, ReplaceWarning, load_recovery,
    prepare_replacement_within, recovery_path, replace_confirmed, replace_existing,
};
pub use temporaries::{
    AbandonedStage, AbandonedStageKind, discard_verified_stage, inspect_abandoned_stages,
    recover_abandoned_stage_as,
};
pub use versions::*;
