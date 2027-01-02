//! Worker-only clock storage. Growing a long take must never copy the
//! entire timestamp history while the writer is draining device packets.
use std::collections::TryReserveError;

const PAGE: usize = 4096;

pub(crate) struct TimingPages<T> {
    pages: Vec<Vec<T>>,
    len: usize,
}

impl<T> Default for TimingPages<T> {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            len: 0,
        }
    }
}

impl<T> TimingPages<T> {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn get(&self, index: usize) -> Option<&T> {
        self.pages.get(index / PAGE)?.get(index % PAGE)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        self.pages.iter().flatten()
    }

    pub(crate) fn try_push(&mut self, value: T) -> Result<(), TryReserveError> {
        if self.len.is_multiple_of(PAGE) {
            self.pages.try_reserve(1)?;
            let mut page = Vec::new();
            page.try_reserve_exact(PAGE)?;
            self.pages.push(page);
        }
        self.pages[self.len / PAGE].push(value);
        self.len += 1;
        Ok(())
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        if len >= self.len {
            return;
        }
        self.pages.truncate(len.div_ceil(PAGE));
        if !len.is_multiple_of(PAGE) {
            self.pages[len / PAGE].truncate(len % PAGE);
        }
        self.len = len;
    }

    #[cfg(test)]
    pub(crate) fn allocated_bytes(&self) -> usize {
        self.pages.capacity() * size_of::<Vec<T>>()
            + self
                .pages
                .iter()
                .map(|p| p.capacity() * size_of::<T>())
                .sum::<usize>()
    }
}
