//! An assignment belongs to an arrangement placement. Render it in a temporary
//! project on control so a shared adjustment always starts with authored data.
use super::*;
use crate::{ClipId, MAX_CLIPS};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

impl GroovePool {
    /// Restore bounded pairs of clip identity and pool position. The owning
    /// project validates membership once all of its tracks have been restored.
    pub fn with_links(mut self, links: Vec<(u64, usize)>) -> Result<Self, Invalid> {
        if links.len() > MAX_CLIPS {
            return Err(Invalid("too many groove links"));
        }
        let mut map = BTreeMap::new();
        for (id, index) in links {
            if id == 0 || index >= self.entries.len() || map.insert(ClipId(id), index).is_some() {
                return Err(Invalid("invalid or duplicate groove link"));
            }
        }
        self.links = Arc::new(map);
        Ok(self)
    }

    pub(crate) fn retain_links(&mut self, live: &BTreeSet<u64>) {
        if self.links.keys().any(|id| !live.contains(&id.value())) {
            Arc::make_mut(&mut self.links).retain(|key, _| live.contains(&key.value()));
        }
    }

    pub(crate) fn has_links(&self) -> bool {
        !self.links.is_empty()
    }
}

impl Project {
    pub fn groove_for_clip(&self, id: ClipId) -> Option<&Groove> {
        self.grooves().get(*self.groove_pool.links.get(&id)?)
    }

    pub fn has_groove_links(&self) -> bool {
        self.groove_pool.has_links()
    }

    pub fn groove_links(&self) -> impl ExactSizeIterator<Item = (ClipId, usize)> + '_ {
        self.groove_pool
            .links
            .iter()
            .map(|(&id, &index)| (id, index))
    }

    fn arrangement_placements(&self) -> BTreeSet<u64> {
        self.tracks()
            .iter()
            .flat_map(|t| {
                t.clips()
                    .iter()
                    .map(|c| c.id().value())
                    .chain(t.midi_clips().iter().map(|c| c.id().value()))
            })
            .collect()
    }

    pub(crate) fn validate_groove_links(&self) -> Result<(), Invalid> {
        if self.has_groove_links() {
            let live = self.arrangement_placements();
            if self
                .groove_pool
                .links
                .keys()
                .any(|id| !live.contains(&id.value()))
            {
                return Err(Invalid("groove link refers to a missing arrangement clip"));
            }
        }
        Ok(())
    }

    pub(crate) fn retain_groove_links(&mut self) {
        if self.has_groove_links() {
            let live = self.arrangement_placements();
            self.groove_pool.retain_links(&live);
        }
    }

    pub(super) fn set_groove(
        &mut self,
        clips: Vec<ClipId>,
        index: Option<usize>,
    ) -> Result<(), Invalid> {
        self.check_groove_selection(&clips)?;
        let links = Arc::make_mut(&mut self.groove_pool.links);
        for id in clips {
            if let Some(i) = index {
                links.insert(id, i);
            } else {
                links.remove(&id);
            }
        }
        Ok(())
    }

    pub(super) fn check_groove_selection(&self, clips: &[ClipId]) -> Result<(), Invalid> {
        if clips.is_empty()
            || clips.len() > MAX_CLIPS
            || clips.iter().collect::<BTreeSet<_>>().len() != clips.len()
        {
            return Err(Invalid("choose distinct clips for the groove"));
        }
        let live = self.arrangement_placements();
        if clips.iter().any(|id| !live.contains(&id.value())) {
            return Err(Invalid("select an arrangement audio or midi clip"));
        }
        Ok(())
    }

    pub(super) fn commit_grooves(&mut self, clips: &[ClipId]) -> Result<(), Invalid> {
        self.check_groove_selection(clips)?;
        if clips.iter().any(|id| self.clip_alias(*id).is_some()) {
            return Err(Invalid(
                "make the clip independent before committing a groove",
            ));
        }
        self.render_grooves(clips)?;
        let links = Arc::make_mut(&mut self.groove_pool.links);
        for id in clips {
            links.remove(id);
        }
        Ok(())
    }

    fn render_grooves(&mut self, clips: &[ClipId]) -> Result<(), Invalid> {
        let mut batches = BTreeMap::<usize, Vec<ClipId>>::new();
        for id in clips {
            let i = *self
                .groove_pool
                .links
                .get(id)
                .ok_or(Invalid("choose a clip with a groove"))?;
            batches.entry(i).or_default().push(*id);
        }
        let entries = self.groove_pool.entries.clone();
        for (i, batch) in batches {
            let entry = entries.get(i).ok_or(Invalid("invalid groove assignment"))?;
            self.perform_groove(entry, &batch)?;
        }
        Ok(())
    }

    /// The compiler must call this on control, before compiling either kind
    /// of clip. No linked placements means no project clone or allocation.
    pub fn groove_playback(&self) -> Result<Cow<'_, Project>, Invalid> {
        if !self.has_groove_links() {
            return Ok(Cow::Borrowed(self));
        }
        let mut played = self.clone();
        let ids = self.groove_pool.links.keys().copied().collect::<Vec<_>>();
        played.render_grooves(&ids)?;
        played.groove_pool.links = Default::default();
        Ok(Cow::Owned(played))
    }
}
