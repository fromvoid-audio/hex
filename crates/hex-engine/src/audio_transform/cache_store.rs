//! Control-side transform cache entries, transactions, sidecar queries, and eviction.
use super::*;

pub(super) struct Entry {
    pub(super) source: Audio,
    pub(super) key: EntryKey,
    pub(super) algorithm_version: u32,
    pub(super) conversion: u32,
    pub(super) source_rate: u32,
    pub(super) prepared: Audio,
    pub(super) event_source_peaks: Option<Arc<PreparedEventSourcePeaks>>,
    pub(super) event_source_occurrences: Option<Arc<PreparedEventOccurrences>>,
    pub(super) event_sources: Option<Arc<PreparedEventSources>>,
    pub(super) musical_outer_peaks: Option<(usize, Arc<preview_peaks::PeakSummary>)>,
    pub(super) bytes: usize,
}

pub(crate) fn previews_transformed_frame_events(edit: &AudioClipEdit) -> bool {
    matches!(edit.domain.clock, hex_project::AudioDomainClock::Frames(_))
        && previews_event_source_peaks(edit)
}

pub(crate) fn previews_event_source_peaks(edit: &AudioClipEdit) -> bool {
    let domain = &edit.domain;
    (matches!(domain.clock, hex_project::AudioDomainClock::Beats(_))
        || domain.pitch_cents != 0
        || domain.warp_enabled
        || !domain.source_gain.is_empty())
        && domain
            .events
            .as_ref()
            .is_none_or(|events| events.sources.is_empty())
}
// A grouped entry may repeat one source. Only inspect the incoming entry
// during admission. Tests also use this independent scan as an accounting oracle.
pub(super) fn source_charge<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
) -> Result<usize, Invalid> {
    let mut seen = std::collections::HashSet::new();
    let mut bytes = 0;
    for audio in entries.into_iter().flat_map(Entry::sources) {
        seen.try_reserve(1)
            .map_err(|_| Invalid("audio source accounting allocation failed"))?;
        if seen.insert(identity(audio)) {
            bytes += capacity(audio);
        }
    }
    Ok(bytes)
}
pub(super) enum EntryKey {
    Root {
        domain: Arc<AudioClipDomain>,
        tempo: Option<Arc<hex_project::TempoMap>>,
        /// A single-span warp can share a render across fractional origins
        /// only when both endpoints quantize to the same output length.
        frames: u64,
        origin: Option<i128>,
    },
    Group {
        root_only: bool,
        sparse: bool,
        edit: AudioClipEdit,
        duration: u64,
        sources: Vec<(Audio, u64, u32, u32)>,
    },
    View {
        packed_roots: bool,
        edit: AudioClipEdit,
        tempo: Arc<hex_project::TempoMap>,
        start: u64,
        duration: u64,
    },
    MusicalOuterFade {
        edit: AudioClipEdit,
        tempo: Arc<hex_project::TempoMap>,
        start: u64,
        end: u64,
        source_offset: usize,
        source_length: usize,
        looping: bool,
        phase: u64,
        active: bool,
        musical_repeat: Option<crate::audio_transform::RepeatSchedule>,
    },
}
impl EntryKey {
    /// Frame-clock output is defined by its source program and finite view,
    /// independent of destination onset or the current project tempo. Musical
    /// views retain both because their sample projection can differ there.
    pub(super) fn matches_view(
        &self,
        edit: &AudioClipEdit,
        tempo_map: &hex_project::TempoMap,
        start: u64,
        duration: u64,
        packed: bool,
    ) -> bool {
        matches!(self, Self::View {packed_roots, edit: retained, tempo, start: at, duration: length }
            if *packed_roots==packed && retained == edit && *length == duration
                && (matches!(edit.domain.clock, hex_project::AudioDomainClock::Frames(_))
                    || (*at == start && tempo.as_ref() == tempo_map)))
    }
}
// The address is an identity only. Each count is backed by an Entry's
// strong Audio handle and is removed before that handle can be dropped.
#[derive(Default)]
pub(super) struct Sources {
    owners: std::collections::HashMap<usize, usize>,
    pub(super) bytes: usize,
}
fn identity(audio: &Audio) -> usize {
    Arc::as_ptr(audio.shared_data()).addr()
}
fn capacity(audio: &Audio) -> usize {
    audio.pcm_capacity_frames() * std::mem::size_of::<crate::Frame>()
}

impl Entry {
    fn sources(&self) -> impl Iterator<Item = &Audio> {
        let group = match &self.key {
            EntryKey::Group { sources, .. } => sources.as_slice(),
            _ => &[],
        };
        std::iter::once(&self.source).chain(group.iter().map(|(audio, ..)| audio))
    }
}
impl Sources {
    pub(super) fn including(&self, source: &Audio) -> usize {
        self.bytes
            + if self.owners.contains_key(&identity(source)) {
                0
            } else {
                capacity(source)
            }
    }
    fn reserve(&mut self, entry: &Entry) -> Result<(), Invalid> {
        self.owners
            .try_reserve(entry.sources().count())
            .map_err(|_| Invalid("audio source accounting allocation failed"))
    }
    fn add(&mut self, entry: &Entry) {
        for source in entry.sources() {
            let count = self.owners.entry(identity(source)).or_default();
            if *count == 0 {
                self.bytes += capacity(source);
            }
            *count += 1;
        }
    }
    fn remove(&mut self, entry: &Entry) {
        for source in entry.sources() {
            let id = identity(source);
            let count = self
                .owners
                .get_mut(&id)
                .expect("retained audio must be charged");
            *count -= 1;
            if *count == 0 {
                self.owners.remove(&id);
                self.bytes -= capacity(source);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Cache {
    pub(super) entries: VecDeque<Entry>,
    pub(super) bytes: usize,
    pub(super) pending_bytes: usize,
    pub(super) sources: Sources,
    pub(super) pending_sources: Sources,
}
impl Cache {
    pub(super) fn discard_pending(&mut self, entry: Entry) {
        self.pending_bytes -= entry.bytes;
        self.pending_sources.remove(&entry);
        self.sources.remove(&entry);
    }
    pub(super) fn evict_oldest(&mut self) -> Result<(), Invalid> {
        let old = self
            .entries
            .pop_front()
            .ok_or(Invalid("audio cache accounting is inconsistent"))?;
        self.sources.remove(&old);
        self.bytes = self
            .bytes
            .checked_sub(old.bytes)
            .ok_or(Invalid("audio cache byte count underflow"))?;
        Ok(())
    }
}

pub(super) type CachedMusicalOuterFade = (Audio, Option<Arc<preview_peaks::PeakSummary>>);

impl AudioTransformPreparation {
    pub(super) fn cancelled(&self) -> bool {
        #[cfg(test)]
        if let Some(remaining) = self.cancel_after_polls.get() {
            if remaining == 0 {
                return true;
            }
            self.cancel_after_polls.set(Some(remaining - 1));
        }
        self.shutdown.load(Ordering::Acquire)
            || self
                .preview_cancel
                .borrow()
                .as_ref()
                .is_some_and(|cancel| cancel.load(Ordering::Acquire))
    }
    /// Cooperatively abandon a superseded control-side preview without
    /// cancelling the document's canonical preparation.
    pub fn with_preview_cancellation<T>(
        &self,
        cancel: &Arc<AtomicBool>,
        prepare: impl FnOnce() -> T,
    ) -> T {
        let previous = self.preview_cancel.replace(Some(Arc::clone(cancel)));
        let result = prepare();
        self.preview_cancel.replace(previous);
        result
    }
    pub fn retained_pcm_bytes(&self) -> usize {
        self.budget.used()
    }
    pub fn cached_pcm_bytes(&self) -> Result<usize, Invalid> {
        Ok(self
            .cache
            .try_borrow()
            .map_err(|_| Invalid("audio transform cache is already borrowed"))?
            .bytes)
    }
    pub fn cache_hits(&self) -> u64 {
        self.hits.get()
    }
    pub fn transaction<T>(
        &self,
        prepare: impl FnOnce() -> Result<T, Invalid>,
    ) -> Result<T, Invalid> {
        // Reserve the finite metadata capacity before any candidate PCM exists.
        // Publication can then move entries without a late allocation failure.
        {
            let mut cache = self
                .cache
                .try_borrow_mut()
                .map_err(|_| Invalid("audio transform cache is already borrowed"))?;
            let extra = self.entry_limit.saturating_sub(cache.entries.len());
            cache
                .entries
                .try_reserve(extra)
                .map_err(|_| Invalid("audio cache metadata allocation failed"))?;
        }

        {
            let mut pending = self
                .pending
                .try_borrow_mut()
                .map_err(|_| Invalid("audio preparation is already borrowed"))?;
            if pending.is_some() {
                return Err(Invalid("audio preparation transaction is already active"));
            }
            *pending = Some(Vec::new());
        }
        let result = prepare();
        let entries = self
            .pending
            .try_borrow_mut()
            .map_err(|_| Invalid("audio preparation is already borrowed"))?
            .take()
            .ok_or(Invalid("audio preparation transaction is missing"))?;
        let mut cache = self
            .cache
            .try_borrow_mut()
            .map_err(|_| Invalid("audio transform cache is already borrowed"))?;
        for entry in entries {
            if result.is_ok() {
                // Retain already admitted the union. Promotion needs no new source counts.
                while cache.entries.len() >= self.entry_limit {
                    cache.evict_oldest()?;
                }
                cache.pending_sources.remove(&entry);
                cache.pending_bytes -= entry.bytes;
                cache.bytes += entry.bytes;
                cache.entries.push_back(entry);
            } else {
                cache.discard_pending(entry);
            }
        }
        result
    }
    pub(crate) fn compile_transaction<T>(
        &self,
        prepare: impl FnOnce() -> Result<T, Invalid>,
    ) -> Result<T, Invalid> {
        let active = self
            .pending
            .try_borrow()
            .map_err(|_| Invalid("audio preparation is already borrowed"))?
            .is_some();
        if active {
            prepare()
        } else {
            self.transaction(prepare)
        }
    }
    pub(super) fn shared_tempo(
        &self,
        map: &hex_project::TempoMap,
    ) -> Result<Arc<hex_project::TempoMap>, Invalid> {
        let mut retained = self
            .tempo
            .try_borrow_mut()
            .map_err(|_| Invalid("audio tempo context is already borrowed"))?;
        if let Some(old) = retained.as_ref()
            && old.as_ref() == map
        {
            return Ok(Arc::clone(old));
        }
        let result = Arc::new(map.clone());
        *retained = Some(Arc::clone(&result));
        Ok(result)
    }
    pub(super) fn retain(&self, entry: Entry) -> Result<(), Invalid> {
        if entry.bytes > self.cache_limit || self.entry_limit == 0 {
            return Ok(());
        }
        let source_bytes = if matches!(entry.key, EntryKey::Group { .. }) {
            source_charge(std::iter::once(&entry))?
        } else {
            capacity(&entry.source)
        };
        if source_bytes > self.source_limit {
            return Ok(());
        }
        let mut pending = self
            .pending
            .try_borrow_mut()
            .map_err(|_| Invalid("audio preparation transaction is already borrowed"))?;
        let mut cache = self
            .cache
            .try_borrow_mut()
            .map_err(|_| Invalid("audio transform cache is already borrowed"))?;
        cache.sources.reserve(&entry)?;
        if let Some(entries) = pending.as_mut() {
            entries
                .try_reserve(1)
                .map_err(|_| Invalid("audio pending-cache allocation failed"))?;
            cache.pending_sources.reserve(&entry)?;
            cache.pending_sources.add(&entry);
            cache.pending_bytes += entry.bytes;
            while entries.len() >= self.entry_limit
                || cache.pending_bytes > self.cache_limit
                || cache.pending_sources.bytes > self.source_limit
            {
                cache.discard_pending(entries.remove(0));
            }
        } else {
            cache
                .entries
                .try_reserve(1)
                .map_err(|_| Invalid("audio cache metadata allocation failed"))?;
        }
        cache.sources.add(&entry);
        let incoming = if pending.is_some() {
            cache.pending_bytes
        } else {
            entry.bytes
        };
        while cache.bytes > self.cache_limit - incoming
            || cache.sources.bytes > self.source_limit
            || (pending.is_none() && cache.entries.len() >= self.entry_limit)
        {
            cache.evict_oldest()?;
        }
        if let Some(entries) = pending.as_mut() {
            entries.push(entry);
        } else {
            cache.bytes += entry.bytes;
            cache.entries.push_back(entry);
        }
        Ok(())
    }
    /// Optional metadata from the same immutable root already selected for
    /// playback. A miss or eviction grants no authority to prepare more PCM.
    pub(crate) fn event_source_peaks(
        &self,
        audio: &Audio,
    ) -> Option<Arc<PreparedEventSourcePeaks>> {
        self.prepared_sidecar(audio, |entry| entry.event_source_peaks.clone())
    }

    pub(crate) fn event_source_occurrences(
        &self,
        audio: &Audio,
    ) -> Option<Arc<PreparedEventOccurrences>> {
        self.prepared_sidecar(audio, |entry| entry.event_source_occurrences.clone())
    }

    pub(crate) fn event_sources(&self, audio: &Audio) -> Option<Arc<PreparedEventSources>> {
        self.prepared_sidecar(audio, |entry| entry.event_sources.clone())
    }

    pub(super) fn capture_event_occurrence(
        &self,
        table: &mut Option<PreparedEventOccurrences>,
        placement: hex_project::AudioViewOccurrence,
        root: &Audio,
    ) {
        if let Some(reads) = table {
            // Only retain the summary belonging to this exact PCM. A miss
            // abandons the optional table without interrupting playback.
            if let Some(source) = self
                .event_source_peaks(root)
                .filter(|source| source.musical_clock().is_some())
            {
                reads.push(placement, source);
            } else {
                *table = None;
            }
        }
    }

    pub(super) fn prepared_sidecar<T>(
        &self,
        audio: &Audio,
        read: impl Fn(&Entry) -> Option<T>,
    ) -> Option<T> {
        let matches = |entry: &Entry| {
            if entry.prepared.shares_pcm_with(audio) {
                read(entry)
            } else {
                None
            }
        };
        if let Ok(pending) = self.pending.try_borrow()
            && let Some(peaks) = pending.iter().flatten().find_map(matches)
        {
            return Some(peaks);
        }
        self.cache
            .try_borrow()
            .ok()?
            .entries
            .iter()
            .find_map(matches)
    }

    pub(super) fn lookup(
        &self,
        source: &Audio,
        edit: &AudioClipEdit,
        tempo: &Option<Arc<hex_project::TempoMap>>,
        origin: Option<i128>,
        frames: u64,
        asset: &Asset,
    ) -> Result<Option<Audio>, Invalid> {
        self.lookup_key(source, asset, |key| {
            matches!(key, EntryKey::Root { domain, tempo: retained, origin: at, frames: length }
                if *length == frames && *at == origin && retained.as_deref() == tempo.as_deref()
                    && (Arc::ptr_eq(domain, &edit.domain) || domain == &edit.domain
                        || (origin.is_none() && same_translated_domain(domain, &edit.domain))))
        })
    }
    pub(super) fn lookup_key(
        &self,
        source: &Audio,
        asset: &Asset,
        key_matches: impl Fn(&EntryKey) -> bool,
    ) -> Result<Option<Audio>, Invalid> {
        let matching = |entry: &Entry| {
            entry.algorithm_version == hex_warp::ALGORITHM_VERSION
                && entry.source.shares_pcm_with(source)
                && entry.source.sample_rate() == source.sample_rate()
                && entry.conversion == asset.conversion_version()
                && entry.source_rate == asset.source_sample_rate()
                && key_matches(&entry.key)
        };
        if let Some(entries) = self
            .pending
            .try_borrow()
            .map_err(|_| Invalid("audio pending cache is already borrowed"))?
            .as_ref()
            && let Some(entry) = entries.iter().find(|entry| matching(entry))
        {
            self.hits.set(self.hits.get().saturating_add(1));
            return Ok(Some(entry.prepared.clone()));
        }
        let mut cache = self
            .cache
            .try_borrow_mut()
            .map_err(|_| Invalid("audio transform cache is already borrowed"))?;
        let Some(index) = cache.entries.iter().position(matching) else {
            return Ok(None);
        };
        let entry = cache
            .entries
            .remove(index)
            .ok_or(Invalid("audio cache entry disappeared"))?;
        let audio = entry.prepared.clone();
        cache.entries.push_back(entry);
        self.hits.set(self.hits.get().saturating_add(1));
        Ok(Some(audio))
    }
    pub(super) fn lookup_musical_outer_fade(
        &self,
        source: &Audio,
        asset: &Asset,
        required_peak_limit: Option<usize>,
        key_matches: impl Fn(&EntryKey) -> bool,
    ) -> Result<Option<CachedMusicalOuterFade>, Invalid> {
        let matching = |entry: &Entry| {
            entry.algorithm_version == hex_warp::ALGORITHM_VERSION
                && entry.source.shares_pcm_with(source)
                && entry.source.sample_rate() == source.sample_rate()
                && entry.conversion == asset.conversion_version()
                && entry.source_rate == asset.source_sample_rate()
                && required_peak_limit.is_none_or(|limit| {
                    entry
                        .musical_outer_peaks
                        .as_ref()
                        .is_some_and(|(cached_limit, _)| *cached_limit == limit)
                })
                && key_matches(&entry.key)
        };
        if let Some(entries) = self
            .pending
            .try_borrow()
            .map_err(|_| Invalid("audio pending cache is already borrowed"))?
            .as_ref()
            && let Some(entry) = entries.iter().find(|entry| matching(entry))
        {
            self.hits.set(self.hits.get().saturating_add(1));
            return Ok(Some((
                entry.prepared.clone(),
                entry
                    .musical_outer_peaks
                    .as_ref()
                    .map(|(_, summary)| Arc::clone(summary)),
            )));
        }
        let mut cache = self
            .cache
            .try_borrow_mut()
            .map_err(|_| Invalid("audio transform cache is already borrowed"))?;
        let Some(index) = cache.entries.iter().position(matching) else {
            return Ok(None);
        };
        let entry = cache
            .entries
            .remove(index)
            .ok_or(Invalid("audio cache entry disappeared"))?;
        let audio = entry.prepared.clone();
        let peaks = entry
            .musical_outer_peaks
            .as_ref()
            .map(|(_, summary)| Arc::clone(summary));
        cache.entries.push_back(entry);
        self.hits.set(self.hits.get().saturating_add(1));
        Ok(Some((audio, peaks)))
    }
    pub(super) fn reserve_with_eviction(&self, bytes: usize) -> Result<Reservation, Invalid> {
        loop {
            match self.budget.reserve(bytes) {
                Ok(reservation) => return Ok(reservation),
                Err(error) => {
                    let mut cache = self
                        .cache
                        .try_borrow_mut()
                        .map_err(|_| Invalid("audio transform cache is already borrowed"))?;
                    if !cache.entries.is_empty() {
                        cache.evict_oldest()?;
                        continue;
                    }
                    let mut pending = self
                        .pending
                        .try_borrow_mut()
                        .map_err(|_| Invalid("audio pending cache is already borrowed"))?;
                    if let Some(entries) = pending.as_mut()
                        && !entries.is_empty()
                    {
                        cache.discard_pending(entries.remove(0));
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }
}
