use super::{
    ENVELOPE_HEADROOM, document_too_large, matches_bytes, matches_digest, open_document,
    read_still_current, slice_contains, stream_contains_verified,
};
use crate::{StorageError, encode};
use hex_project::Project;
use std::{path::Path, sync::Arc};

/// Maximum raw document size retained inline inside [`FileToken`].
/// Larger documents (up to 512 MiB) retain only their exact byte length, SHA-256
/// digest, and schema/capability metadata so opening a large project never pins
/// hundreds of megabytes of raw JSON bytes in RAM for the session lifetime.
pub(crate) const INLINE_TOKEN_BYTES_LIMIT: usize = 256 * 1024;

/// Opaque exact-content snapshot, shared cheaply between owners.
/// This is a content check, not a filesystem lock, identity or overwrite permit.
#[derive(Clone)]
pub struct FileToken(pub(crate) Arc<TokenData>);

struct InlineTokenBytes {
    bytes: Box<[u8]>,
    payload_start: usize,
}

pub(crate) struct TokenData {
    byte_len: usize,
    sha256: [u8; 32],
    inline_bytes: Option<InlineTokenBytes>,
    version: Option<u32>,
    capabilities: Option<Vec<String>>,
}

impl std::fmt::Debug for FileToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileToken")
            .field("byte_count", &self.byte_len())
            .finish_non_exhaustive()
    }
}

impl FileToken {
    pub(crate) fn byte_len(&self) -> usize {
        self.0.byte_len
    }

    pub(crate) fn sha256(&self) -> [u8; 32] {
        self.0.sha256
    }

    pub(crate) fn inline_bytes(&self) -> Option<&[u8]> {
        self.0
            .inline_bytes
            .as_ref()
            .map(|inline| &inline.bytes[inline.payload_start..])
    }

    /// Compare an in-memory encoded document against this token without requiring
    /// raw bytes to be retained inline for large documents.
    pub(crate) fn matches_slice(&self, bytes: &[u8]) -> bool {
        if bytes.len() != self.byte_len() {
            return false;
        }
        match self.inline_bytes() {
            Some(inline) => inline == bytes,
            None => {
                use sha2::{Digest, Sha256};
                let digest: [u8; 32] = Sha256::digest(bytes).into();
                digest == self.sha256()
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> &[u8] {
        self.inline_bytes()
            .expect("inline bytes retained only for documents <= INLINE_TOKEN_BYTES_LIMIT")
    }

    #[cfg(test)]
    pub(crate) fn retained_inline_bytes(&self) -> usize {
        self.0
            .inline_bytes
            .as_ref()
            .map_or(0, |inline| inline.bytes.len())
    }

    /// True when the file is older than [`crate::CURRENT_SCHEMA_VERSION`], so
    /// saving any project over it writes a format older readers cannot open.
    /// Tokens are constructed only after validated decoding or current encoding;
    /// an unexpected header conservatively requires confirmation too.
    pub fn requires_format_upgrade(&self) -> bool {
        self.0.version.is_none_or(|version| {
            !(crate::CURRENT_SCHEMA_VERSION..=crate::NEWEST_SCHEMA_VERSION).contains(&version)
        })
    }

    /// The bound file's schema can store exact media fingerprints.
    pub fn supports_asset_fingerprints(&self) -> bool {
        self.0
            .version
            .is_some_and(|version| version >= crate::ASSET_FINGERPRINT_SCHEMA_VERSION)
    }

    /// True when saving `project` writes a newer schema or requires capabilities
    /// absent from this file's saved format, for example adding sinc v2 media to
    /// a schema63 file or adding a new capability to a schema126 manifest.
    /// Compares the actual saved formats, not application versions.
    pub fn requires_schema_upgrade_for(&self, project: &Project) -> bool {
        if self.requires_format_upgrade() {
            return true;
        }
        let Some(version) = self.0.version else {
            return true;
        };
        if version < crate::schema_version_for(project) {
            return true;
        }
        if crate::is_capability_manifest_schema(version) {
            let Some(existing) = self.0.capabilities.as_deref() else {
                return true;
            };
            return crate::capabilities_for(project).into_iter().any(|cap| {
                existing
                    .binary_search_by(|item| item.as_str().cmp(cap))
                    .is_err()
            });
        }
        false
    }

    /// Control-side preflight for replacing a file an older reader could open.
    /// The saved layout is unchanged, but crossing its former byte ceiling loses
    /// reader compatibility just as a schema upgrade does. Already-large files
    /// do not acquire a new compatibility loss on subsequent saves.
    pub fn requires_save_confirmation(&self, project: &Project) -> Result<bool, StorageError> {
        self.requires_save_confirmation_within(project, crate::LEGACY_READER_DOCUMENT_BYTES)
    }

    /// The same preflight against an explicit older-reader ceiling. Production
    /// uses [`crate::LEGACY_READER_DOCUMENT_BYTES`]; callers may pass a smaller
    /// ceiling to exercise their consent flow without encoding 8 MiB documents.
    pub fn requires_save_confirmation_within(
        &self,
        project: &Project,
        limit: usize,
    ) -> Result<bool, StorageError> {
        Ok(self.requires_schema_upgrade_for(project)
            || (self.byte_len() <= limit && encode(project)?.len() > limit))
    }

    /// Construct a token from an already-decoded document without re-parsing JSON.
    /// Documents exceeding [`INLINE_TOKEN_BYTES_LIMIT`] drop their raw byte buffer
    /// immediately after hashing so RAM usage stays bounded.
    pub(crate) fn from_decoded(
        bytes: Box<[u8]>,
        payload_start: usize,
        version: u32,
        capabilities: Option<Vec<String>>,
    ) -> Self {
        Self::build(bytes, payload_start, Some(version), capabilities)
    }

    /// Construct a token from bytes freshly encoded from `project` without re-parsing JSON.
    pub(crate) fn from_encoded(bytes: Box<[u8]>, project: &Project) -> Self {
        let (version, capabilities) = Self::encoded_metadata(project);
        Self::build(bytes, 0, Some(version), capabilities)
    }

    /// Capture canonical schema version and capability manifest for `project`
    /// without re-parsing the encoded JSON document.
    pub(crate) fn encoded_metadata(project: &Project) -> (u32, Option<Vec<String>>) {
        let version = crate::schema_version_for(project);
        let capabilities = (version >= crate::CAPABILITY_MANIFEST_SCHEMA_VERSION).then(|| {
            crate::capabilities_for(project)
                .into_iter()
                .map(str::to_owned)
                .collect()
        });
        (version, capabilities)
    }

    fn build(
        bytes: Box<[u8]>,
        payload_start: usize,
        version: Option<u32>,
        capabilities: Option<Vec<String>>,
    ) -> Self {
        use sha2::{Digest, Sha256};
        let payload = &bytes[payload_start..];
        let byte_len = payload.len();
        let sha256: [u8; 32] = Sha256::digest(payload).into();
        let inline_bytes = (byte_len <= INLINE_TOKEN_BYTES_LIMIT).then_some(InlineTokenBytes {
            bytes,
            payload_start,
        });
        Self(Arc::new(TokenData {
            byte_len,
            sha256,
            inline_bytes,
            version,
            capabilities,
        }))
    }

    #[cfg(test)]
    pub(crate) fn from_validated_bytes(bytes: Box<[u8]>) -> Self {
        Self::from_validated_suffix(bytes, 0)
    }

    /// Recovery payloads are the complete suffix of a validated sidecar.
    /// Keeping its small header avoids copying the whole project.
    #[cfg(test)]
    pub(crate) fn from_validated_suffix(bytes: Box<[u8]>, payload_start: usize) -> Self {
        let payload = &bytes[payload_start..];
        if let Some((_, version)) = crate::inspect_document_header(payload)
            && version < crate::CAPABILITY_MANIFEST_SCHEMA_VERSION
        {
            return Self::build(bytes, payload_start, Some(version), None);
        }
        #[derive(serde::Deserialize)]
        struct Header {
            version: u32,
            #[serde(default)]
            capabilities: Option<Vec<String>>,
        }
        crate::record_json_parse();
        let parsed = serde_json::from_slice::<Header>(payload).ok();
        let version = parsed.as_ref().map(|header| header.version);
        let capabilities = parsed.and_then(|header| header.capabilities);
        Self::build(bytes, payload_start, version, capabilities)
    }

    /// Compare the current document with the captured content without modifying it.
    /// Byte-identical replacement is accepted. A later noncooperating write can
    /// still race any future publication; this method is not a compare-and-swap.
    pub fn check_unchanged(&self, path: impl AsRef<Path>) -> Result<(), StorageError> {
        let path = path.as_ref();
        let (file, metadata) = open_document(path)?;
        self.check_open_document(path, &file, &metadata)
    }

    /// Check from offset zero on the caller's handle. During replacement a
    /// second handle may be unable to read the exclusively locked document.
    pub(crate) fn check_open_document(
        &self,
        path: &Path,
        file: &std::fs::File,
        metadata: &std::fs::Metadata,
    ) -> Result<(), StorageError> {
        let limit = crate::MAX_PROJECT_DOCUMENT_BYTES + ENVELOPE_HEADROOM;
        if metadata.len() > limit as u64 {
            return Err(document_too_large(path, limit).into());
        }
        let content_matches = if metadata.len() == self.byte_len() as u64 {
            match self.inline_bytes() {
                Some(bytes) => matches_bytes(file, bytes)?,
                None => matches_digest(file, self.byte_len(), self.sha256())?,
            }
        } else {
            false
        };
        if content_matches && read_still_current(path, file, metadata)? {
            Ok(())
        } else {
            Err(StorageError::Conflict {
                path: path.to_path_buf(),
            })
        }
    }

    /// True when the captured document contains the non-empty byte slice `needle`.
    ///
    /// Inline tokens (`<= INLINE_TOKEN_BYTES_LIMIT`) are searched directly in
    /// memory. Larger tokens stream `path` in bounded chunks while verifying its
    /// exact byte length and SHA-256 digest against the token, returning
    /// [`StorageError::Conflict`] if the file at `path` no longer matches the
    /// captured snapshot.
    pub fn contains_bytes(
        &self,
        path: impl AsRef<Path>,
        needle: &[u8],
    ) -> Result<bool, StorageError> {
        if needle.is_empty() || needle.len() > self.byte_len() {
            return Ok(false);
        }
        if let Some(bytes) = self.inline_bytes() {
            return Ok(slice_contains(bytes, needle));
        }
        let path = path.as_ref();
        let (file, metadata) = open_document(path)?;
        let limit = crate::MAX_PROJECT_DOCUMENT_BYTES + ENVELOPE_HEADROOM;
        if metadata.len() > limit as u64 {
            return Err(document_too_large(path, limit).into());
        }
        if metadata.len() != self.byte_len() as u64 {
            return Err(StorageError::Conflict {
                path: path.to_path_buf(),
            });
        }
        let Some(found) = stream_contains_verified(&file, self.byte_len(), self.sha256(), needle)?
        else {
            return Err(StorageError::Conflict {
                path: path.to_path_buf(),
            });
        };
        if read_still_current(path, &file, &metadata)? {
            Ok(found)
        } else {
            Err(StorageError::Conflict {
                path: path.to_path_buf(),
            })
        }
    }
}
