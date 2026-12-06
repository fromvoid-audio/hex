//! Ledger recording, ownership validation, and shared-handle registration for `AudioRootStorageLedger`.

use super::*;

impl<'a> AudioRootStorageLedger<'a> {
    #[inline]
    pub(super) fn has_data_owner(&self, owner: Owner<'a>) -> bool {
        if self.data_by_owner.is_active() {
            self.data_by_owner
                .find_in_chain(owner.addr as u64, |idx| self.data[idx].owner.same(owner))
                .is_some()
        } else {
            self.data.iter().any(|row| row.owner.same(owner))
        }
    }
    #[inline]
    fn has_root_owner(&self, owner: Owner<'a>) -> bool {
        if self.roots_by_owner.is_active() {
            self.roots_by_owner
                .find_in_chain(owner.addr as u64, |idx| self.roots[idx].owner.same(owner))
                .is_some()
        } else {
            self.roots.iter().any(|row| row.owner.same(owner))
        }
    }
    /// Native shared-root payload selection only. The enclosing sealed shared
    /// constructor is inventoried first. Each actual inner field is visited once
    /// even when several outer owner fields select that same immutable payload.
    pub(crate) fn native_payload_once<T: 'static>(
        &mut self,
        value: &'a T,
    ) -> Result<bool, AudioStorageError> {
        let owner = Owner::exclusive(value);
        if self.has_root_owner(owner) {
            return Ok(false);
        }
        if self.roots.len() == self.reservation.root_rows {
            return Err(AudioStorageError::Capacity);
        }
        let idx = self.roots.len();
        self.roots.push(Root {
            owner,
            _role: AudioStorageRole::Current,
        });
        self.roots_by_owner.insert(owner.addr as u64, idx);
        Ok(true)
    }
    pub(crate) fn root<T: 'static>(
        &mut self,
        value: &'a T,
        role: AudioStorageRole,
    ) -> Result<(), AudioStorageError> {
        let owner = Owner::exclusive(value);
        if self.has_root_owner(owner) {
            return Err(AudioStorageError::SourceMismatch);
        }
        if self.roots.len() == self.reservation.root_rows {
            return Err(AudioStorageError::Capacity);
        }
        let idx = self.roots.len();
        self.roots.push(Root { owner, _role: role });
        self.roots_by_owner.insert(owner.addr as u64, idx);
        self.bytes(owner, Location("root-inline", 0), std::mem::size_of::<T>())
    }
    pub(super) fn data(
        &mut self,
        owner: Owner<'a>,
        location: Location,
        declaration: Declaration,
        streamed: Option<&'a StreamedSourceMetadata>,
    ) -> Result<(), AudioStorageError> {
        let existing = if self.data_by_owner.is_active() {
            self.data_by_owner
                .find_in_chain(owner.addr as u64, |idx| {
                    let row = &self.data[idx];
                    row.owner.same(owner) && row.location == location
                })
                .map(|idx| &self.data[idx])
        } else {
            self.data
                .iter()
                .find(|row| row.owner.same(owner) && row.location == location)
        };
        if let Some(old) = existing {
            if old.declaration != declaration {
                return Err(AudioStorageError::UnknownStorage);
            }
            return Ok(());
        }
        if self.data.len() == self.reservation.data_rows {
            return Err(AudioStorageError::Capacity);
        }
        let idx = self.data.len();
        self.data.push(Data {
            owner,
            location,
            declaration,
            streamed,
        });
        self.data_by_owner.insert(owner.addr as u64, idx);
        Ok(())
    }
    pub(crate) fn allocation(
        &mut self,
        owner: Owner<'a>,
        location: Location,
        capacity: usize,
        element_bytes: usize,
    ) -> Result<(), AudioStorageError> {
        let bytes = capacity
            .checked_mul(element_bytes)
            .ok_or(AudioStorageError::Overflow)?;
        self.data(
            owner,
            location,
            Declaration {
                bytes,
                capacity,
                element_bytes,
                overhead: 0,
            },
            None,
        )
    }
    pub(crate) fn bytes(
        &mut self,
        owner: Owner<'a>,
        location: Location,
        bytes: usize,
    ) -> Result<(), AudioStorageError> {
        self.data(
            owner,
            location,
            Declaration {
                bytes,
                capacity: bytes,
                element_bytes: 1,
                overhead: 0,
            },
            None,
        )
    }
    pub(crate) fn vec<T: 'static>(&mut self, value: &'a Vec<T>) -> Result<(), AudioStorageError> {
        let bytes = value
            .capacity()
            .checked_mul(std::mem::size_of::<T>())
            .ok_or(AudioStorageError::Overflow)?;
        self.data(
            Owner::exclusive(value),
            Location("vec-buffer", 0),
            Declaration {
                bytes,
                capacity: value.capacity(),
                element_bytes: std::mem::size_of::<T>(),
                overhead: 0,
            },
            None,
        )
    }
    pub(crate) fn string(&mut self, value: &'a String) -> Result<(), AudioStorageError> {
        self.bytes(
            Owner::exclusive(value),
            Location("string-buffer", 0),
            value.capacity(),
        )
    }
    pub(crate) fn shared<T: 'static + ?Sized>(
        &mut self,
        owner: &'a Arc<T>,
        parts: Option<(usize, usize)>,
        field: Owner<'a>,
        handle: u64,
        streamed: Option<&'a StreamedSourceMetadata>,
    ) -> Result<(), AudioStorageError> {
        let (payload, overhead) = parts.ok_or(AudioStorageError::UnknownStorage)?;
        if Arc::weak_count(owner) != 0 {
            return Err(AudioStorageError::UnknownStorage);
        }
        let anchor = Owner::shared(owner);
        self.data(
            anchor,
            Location("shared-owner", 0),
            Declaration {
                bytes: payload
                    .checked_add(overhead)
                    .ok_or(AudioStorageError::Overflow)?,
                capacity: 1,
                element_bytes: payload,
                overhead,
            },
            streamed,
        )?;
        self.handle(anchor, field, handle)
    }
    /// An additional physical field may only refer to DATA already declared by
    /// the actual constructor custody. Equal contents never supply that link.
    pub(crate) fn existing_shared<T: 'static + ?Sized>(
        &mut self,
        owner: &'a Arc<T>,
        field: Owner<'a>,
        location: Location,
    ) -> Result<(), AudioStorageError> {
        let owner = Owner::shared(owner);
        if !self.has_data_owner(owner) {
            return Err(AudioStorageError::SourceMismatch);
        }
        self.handle_at(owner, field, location, crate::audio_only_inputs::handle()?)
    }
    /// Count observation detects excess caller handles only. It cannot create
    /// a declaration, prove provenance or grant retirement/publication rights.
    pub(crate) fn validate_closed_shared_handles(&self) -> Result<(), AudioStorageError> {
        self.summary()?;
        for row in &self.data {
            if let Some(counts) = row.owner.counts {
                let (strong, weak) =
                    counts(row.owner.value).ok_or(AudioStorageError::UnknownStorage)?;
                let declared = if self.handles_by_owner.is_active() {
                    self.handles_by_owner
                        .count_in_chain(row.owner.addr as u64, |idx| {
                            self.handles[idx].owner.same(row.owner)
                        })
                } else {
                    self.handles
                        .iter()
                        .filter(|h| h.owner.same(row.owner))
                        .count()
                };
                if strong != declared || weak != 0 {
                    return Err(AudioStorageError::UnknownStorage);
                }
            }
        }
        Ok(())
    }
    pub(crate) fn shared_resource_counts(&self) -> (usize, usize) {
        let allocations = self
            .data
            .iter()
            .enumerate()
            .filter(|(index, row)| {
                if row.owner.counts.is_none() {
                    return false;
                }
                if self.data_by_owner.is_active() {
                    self.data_by_owner
                        .find_in_chain(row.owner.addr as u64, |idx| {
                            idx < *index && self.data[idx].owner.same(row.owner)
                        })
                        .is_none()
                } else {
                    !self.data[..*index]
                        .iter()
                        .any(|old| old.owner.same(row.owner))
                }
            })
            .count();
        (allocations, self.handles.len())
    }
    pub(crate) fn handle(
        &mut self,
        owner: Owner<'a>,
        field: Owner<'a>,
        id: u64,
    ) -> Result<(), AudioStorageError> {
        self.handle_at(owner, field, Location("handle-field", 0), id)
    }
    pub(crate) fn handle_at(
        &mut self,
        owner: Owner<'a>,
        field: Owner<'a>,
        location: Location,
        id: u64,
    ) -> Result<(), AudioStorageError> {
        let duplicate = if self.handles_by_id.is_active() {
            self.handles_by_id
                .find_in_chain(id, |idx| self.handles[idx].id == id)
                .is_some()
                || self
                    .handles_by_field
                    .find_in_chain(field.addr as u64, |idx| {
                        let row = &self.handles[idx];
                        row.field.same(field) && row.location == location
                    })
                    .is_some()
        } else {
            self.handles
                .iter()
                .any(|row| row.id == id || (row.field.same(field) && row.location == location))
        };
        if id == 0 || duplicate {
            return Err(AudioStorageError::SourceMismatch);
        }
        if self.handles.len() == self.reservation.handle_rows {
            return Err(AudioStorageError::Capacity);
        }
        let idx = self.handles.len();
        self.handles.push(Handle {
            owner,
            field,
            location,
            id,
        });
        self.handles_by_id.insert(id, idx);
        self.handles_by_field.insert(field.addr as u64, idx);
        self.handles_by_owner.insert(owner.addr as u64, idx);
        Ok(())
    }
    pub(crate) fn growth(&mut self, bytes: usize) -> Result<(), AudioStorageError> {
        self.growth = self
            .growth
            .checked_add(bytes)
            .ok_or(AudioStorageError::Overflow)?;
        Ok(())
    }
    pub(crate) fn unknown(&mut self) -> Result<(), AudioStorageError> {
        self.unknown = self
            .unknown
            .checked_add(1)
            .ok_or(AudioStorageError::Overflow)?;
        Ok(())
    }
}
