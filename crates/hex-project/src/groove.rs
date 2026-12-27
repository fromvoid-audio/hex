//! Captured beat offsets and accents are independent of their source clip.
//! Pool order is user-visible. Snapshots and Undo share the immutable hit lists.
mod links;
mod perform;
use crate::{BeatTime, Invalid, Project};
use std::sync::Arc;

pub const MAX_GROOVES: usize = 128;
pub const MAX_GROOVE_HITS: usize = 4096;

/// Base is the denominator of a straight note division. The other fields are
/// percentages. A new pattern follows the captured timing and dynamics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrooveSettings {
    pub base: u8,
    pub quantize: u8,
    pub timing: u8,
    pub accent: u8,
    pub random: u8,
}

impl Default for GrooveSettings {
    fn default() -> Self {
        Self {
            base: 16,
            quantize: 0,
            timing: 100,
            accent: 100,
            random: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Groove {
    pub name: Arc<str>,
    pub cycle: BeatTime,
    /// Strictly ordered onsets within one cycle with the strongest simultaneous hit.
    pub hits: Arc<[(BeatTime, u8)]>,
    pub settings: GrooveSettings,
}

impl Groove {
    fn validate(&self) -> Result<(), Invalid> {
        if self.name.is_empty()
            || self.name.len() > 128
            || self.name.trim() != self.name.as_ref()
            || self.name.chars().any(char::is_control)
        {
            return Err(Invalid(
                "use a groove name of 1 to 128 bytes without surrounding spaces",
            ));
        }
        let s = self.settings;
        if !matches!(s.base, 4 | 8 | 16 | 32 | 64)
            || [s.timing, s.quantize, s.accent, s.random]
                .into_iter()
                .any(|n| n > 100)
        {
            return Err(Invalid("invalid groove grid or strength"));
        }
        if self.hits.is_empty() || self.hits.len() > MAX_GROOVE_HITS {
            return Err(Invalid("a groove needs 1 to 4096 hits"));
        }
        if self
            .hits
            .iter()
            .any(|&(at, v)| at >= self.cycle || !(1..=127).contains(&v))
            || self.hits.windows(2).any(|p| p[0].0 >= p[1].0)
        {
            return Err(Invalid(
                "groove hits must be ordered within one cycle with accents from 1 to 127",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroovePool {
    entries: Arc<[Groove]>,
    links: Arc<std::collections::BTreeMap<crate::ClipId, usize>>,
}

impl GroovePool {
    pub fn new(entries: Vec<Groove>) -> Result<Self, Invalid> {
        if entries.len() > MAX_GROOVES {
            return Err(Invalid("the groove pool is full"));
        }
        for (i, entry) in entries.iter().enumerate() {
            entry.validate()?;
            if entries[..i].iter().any(|g| g.name == entry.name) {
                return Err(Invalid("choose a unique groove name"));
            }
        }
        Ok(Self {
            entries: entries.into(),
            ..Default::default()
        })
    }

    pub fn entries(&self) -> &[Groove] {
        &self.entries
    }
}

/// Compare the original entry before replacing or removing it so a pending
/// control gesture cannot overwrite a later change or a replacement at its index.
#[derive(Clone, Debug)]
pub enum GrooveEdit {
    Add(Groove),
    Assign {
        groove: Option<Groove>,
        clips: Vec<crate::ClipId>,
    },
    Commit(Vec<crate::ClipId>),
    /// Apply one stored performance to distinct independent arrangement clips.
    Apply {
        original: Groove,
        clips: Vec<crate::ClipId>,
    },
    Update {
        original: Groove,
        name: String,
        settings: GrooveSettings,
    },
    Remove(Groove),
}

impl Project {
    pub fn grooves(&self) -> &[Groove] {
        self.groove_pool.entries()
    }

    pub(crate) fn edit_groove(&mut self, edit: GrooveEdit) -> Result<(), Invalid> {
        let mut removed = None;
        let mut entries = self.grooves().to_vec();
        let find = |original: &Groove| {
            self.grooves()
                .iter()
                .position(|g| g == original)
                .ok_or(Invalid("groove changed · select it again"))
        };
        match edit {
            GrooveEdit::Assign { groove, clips } => {
                let index = groove.as_ref().map(find).transpose()?;
                return self.set_groove(clips, index);
            }
            GrooveEdit::Commit(clips) => return self.commit_grooves(&clips),
            GrooveEdit::Add(entry) => entries.push(entry),
            GrooveEdit::Apply { original, clips } => {
                find(&original)?;
                self.check_groove_selection(&clips)?;
                if clips
                    .iter()
                    .any(|id| self.groove_for_clip(*id).is_some() || self.clip_alias(*id).is_some())
                {
                    return Err(Invalid("use an independent clip without a groove link"));
                }
                return self.perform_groove(&original, &clips);
            }
            GrooveEdit::Update {
                original,
                name,
                settings,
            } => {
                let entry = &mut entries[find(&original)?];
                entry.name = name.into();
                entry.settings = settings;
            }
            GrooveEdit::Remove(original) => {
                let index = find(&original)?;
                entries.remove(index);
                removed = Some(index);
            }
        }
        self.groove_pool.entries = GroovePool::new(entries)?.entries;
        if let Some(removed) = removed {
            Arc::make_mut(&mut self.groove_pool.links).retain(|_, i| {
                if *i == removed {
                    return false;
                }
                if *i > removed {
                    *i -= 1;
                }
                true
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Editor, TrackCommand};
    fn groove(name: &str) -> Groove {
        Groove {
            name: name.into(),
            cycle: BeatTime::ONE,
            hits: vec![(BeatTime::ZERO, 83)].into(),
            settings: Default::default(),
        }
    }

    #[test]
    fn edit_multiple_performances_in_place_and_reject_stale_writes() {
        let mut e = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let cmd = |edit| TrackCommand::EditGroove(edit).into();
        for name in ["swing", "rush"] {
            e.execute(cmd(GrooveEdit::Add(groove(name)))).unwrap();
        }
        let before = e.project().clone();
        let update = |name: &str| {
            cmd(GrooveEdit::Update {
                original: groove("swing"),
                name: name.into(),
                settings: GrooveSettings {
                    timing: 50,
                    ..Default::default()
                },
            })
        };
        assert!(e.execute(update("rush")).is_err());
        assert_eq!(e.project(), &before);
        e.execute(update("late")).unwrap();
        let revised = e.project().clone();
        assert_eq!(revised.grooves()[0].settings.timing, 50);
        assert!(e.execute(update("stale")).is_err());
        assert!(e.execute(cmd(GrooveEdit::Remove(groove("swing")))).is_err());
        assert_eq!(e.project(), &revised);
        e.execute(cmd(GrooveEdit::Remove(groove("rush")))).unwrap();
        assert_eq!(e.project().grooves().len(), 1);
        assert!(e.undo());
        assert_eq!(e.project(), &revised);
        assert!(e.undo());
        assert_eq!(e.project(), &before);
        assert!(e.redo());
        assert_eq!(e.project(), &revised);
        assert_eq!(Project::from_snapshot(revised.snapshot()).unwrap(), revised);
    }

    #[test]
    fn pool_and_hit_limits_are_inclusive() {
        let mut entries: Vec<_> = (0..MAX_GROOVES).map(|i| groove(&i.to_string())).collect();
        let mut hits: Vec<_> = (0..MAX_GROOVE_HITS)
            .map(|i| (BeatTime::from_raw(i as u64), 100))
            .collect();
        entries[0].hits = hits.clone().into();
        assert!(GroovePool::new(entries.clone()).is_ok());
        entries.push(groove("extra"));
        assert!(GroovePool::new(entries.clone()).is_err());
        entries.pop();
        hits.push((BeatTime::from_raw(MAX_GROOVE_HITS as u64), 100));
        entries[0].hits = hits.into();
        assert!(GroovePool::new(entries).is_err());
    }
}
