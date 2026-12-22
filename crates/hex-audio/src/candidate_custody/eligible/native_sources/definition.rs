//! Pure compiler view borrowed from selected actual Root owners. The Work
//! guard holds those owners through the visitor; no ordinary bank lock spans
//! compilation and no worker, callback or publication authority escapes.
use super::*;
use crate::plugin_effects::NativeEffectDefinition;

impl Custody {
    pub(in crate::candidate_custody) fn with_native_effect_definition<R>(
        &self,
        bindings: &[Binding],
        prepare: impl FnOnce(&NativeEffectDefinition<'_>) -> Result<R, String>,
    ) -> Result<R, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let bank = self
            .bank
            .try_lock()
            .map_err(|_| NativeControlError::SelectionBusy)?;
        if !self.enabled() || bank.closing {
            return Err(NativeControlError::failed(
                "native effect selection is closing",
            ));
        }
        let definition = bank
            .sources
            .definition(&work.sources, bindings)
            .map_err(NativeControlError::failed)?;
        drop(bank);
        prepare(&definition).map_err(NativeControlError::failed)
    }
}

impl Bank {
    pub(in crate::candidate_custody::eligible) fn definition<'a>(
        &self,
        work: &'a Work,
        bindings: &[Binding],
    ) -> Result<NativeEffectDefinition<'a>, String> {
        if bindings.len() > MAX_SOURCES {
            return Err("native effect selection capacity exceeded".into());
        }
        let mut selected = Vec::new();
        let mut clap = Vec::new();
        selected
            .try_reserve_exact(bindings.len())
            .map_err(|_| "native effect selection allocation refused")?;
        for binding in bindings {
            let index = self.index(*binding).ok_or("native effect source differs")?;
            let slot = &self.slots[index];
            if slot.phase != Phase::Accepted
                || slot.retiring
                || slot.starting
                || slot.processor.is_none()
            {
                return Err("native effect source is not constructed".into());
            }
            let effect = match work.cells[index].owner.as_ref() {
                Some(Owner::Clap(effect))
                    if effect.binding() == *binding && slot.identity == Some(effect.identity()) =>
                {
                    clap.try_reserve(1)
                        .map_err(|_| "clap selection allocation refused")?;
                    clap.push(effect.as_ref());
                    continue;
                }
                Some(Owner::Effect(effect)) => {
                    crate::plugin_effects::NativeEffectReference::Unsplit(effect)
                }
                Some(Owner::Loaned(control)) => {
                    crate::plugin_effects::NativeEffectReference::Loaned(control)
                }
                _ => return Err("native effect source owner differs".into()),
            };
            if effect.binding() != *binding || slot.identity != Some(effect.identity()) {
                return Err("native effect source binding differs".into());
            }
            selected.push(effect);
        }
        NativeEffectDefinition::from_root_sources(selected)
            .and_then(|d| d.including_clap(clap))
            .map_err(|error| format!("native effect definition refused: {error}"))
    }
}

impl CandidateRoot {
    pub(crate) fn with_native_runtime_preparation(
        &self,
        token: publication::AudioCandidatePreparationToken,
        bindings: &[Binding],
        prepare: impl FnOnce(
            &mut hex_engine::AudioCandidatePreparation,
            &hex_engine::AudioCandidateEffects<'_, '_>,
        ) -> Result<(), hex_engine::AudioStorageError>,
    ) -> Result<publication::AudioCandidatePreparationProgress, crate::prepared::NativeControlError>
    {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .with_native_runtime_preparation(token, bindings, prepare);
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }
}

impl CandidateRoot {
    pub(crate) fn with_native_effect_definition<R>(
        &self,
        bindings: &[Binding],
        prepare: impl FnOnce(&NativeEffectDefinition<'_>) -> Result<R, String>,
    ) -> Result<R, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .with_native_effect_definition(bindings, prepare)
    }
}
