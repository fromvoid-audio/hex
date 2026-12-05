//! Edit completion, foreign program frontier queries, and retiring successor validation.
use super::*;

impl Plugins {
    pub(in crate::native_audio) fn received_foreign_program_on_control(
        control: &mut PublicationControl,
        binding: Binding,
        cancellation: Option<&RequestCancellation>,
    ) -> hex_engine::ForeignProgramFrontier {
        use hex_engine::ForeignProgramFrontier;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(150);
        loop {
            if check_cancel(cancellation).is_err() {
                return ForeignProgramFrontier::Unknown;
            }
            match control.try_native_source_program_frontier_on_control(binding) {
                Ok(frontier) if frontier != ForeignProgramFrontier::Unknown => return frontier,
                Ok(ForeignProgramFrontier::Unknown)
                | Err(
                    hex_audio::prepared::NativeControlError::PreparationBusy
                    | hex_audio::prepared::NativeControlError::SourceBusy,
                ) if std::time::Instant::now() < deadline => {
                    poll_control(control);
                }
                _ => return ForeignProgramFrontier::Unknown,
            }
        }
    }

    pub(in crate::native_audio) fn preparing_edit(&self, context: AudioSourceContext) -> bool {
        self.edit == Some(context)
    }

    pub(in crate::native_audio) fn finish_edit(
        &mut self,
        context: AudioSourceContext,
        accepted: bool,
    ) {
        if self.edit != Some(context) {
            return;
        }
        self.edit = None;
        for source in &mut self.sources {
            if source.operation.edit_context() == Some(context) {
                source.accepted = accepted && !source.retiring;
                source.editor_retirement.ever_accepted |= source.accepted;
                source.retiring |= !source.accepted;
            }
        }
        if accepted {
            let mut cleared = Vec::new();
            for source in &self.sources {
                if source.accepted
                    && !source.retiring
                    && source.operation.edit_context() == Some(context)
                {
                    cleared.push((source.binding.root, source.device));
                }
            }
            for (output_id, device) in cleared {
                if let Some(entries) = self.degraded.clear_device(output_id, device) {
                    self.degraded_changed = Some((context.project_generation, output_id, entries));
                }
            }
            for source in &mut self.sources {
                if source.accepted
                    && !source.retiring
                    && source.operation.edit_context() != Some(context)
                    && self
                        .degraded
                        .is_binding_degraded(source.binding.root, source.binding)
                {
                    source.accepted = false;
                    source.retiring = true;
                }
            }
            self.installed_removals_checked = None;
            if let Some((generation, identity)) = self.saved_off_document
                && self.sources.iter().any(|source| {
                    source.accepted
                        && !source.retiring
                        && source.project_generation == generation
                        && source.owner == identity.owner()
                        && source.device == identity.device_id()
                })
            {
                self.saved_off_document = None;
            }
            // A newly restored version supersedes earlier instances of this
            // canonical device. History owns their opaque payloads, not their
            // live DSP state: epoch resume deliberately does not restore those
            // bytes. Keep the newest source as restoration provenance and let
            // Root retire predecessors only after their actual graph/endpoint
            // and outgoing-tail references return. Refusal leaves predecessors
            // untouched; no endpoint is reset or freed here.
            for index in 0..self.sources.len() {
                let successor = {
                    let old = &self.sources[index];
                    if !old.accepted
                        || old.retiring
                        || old.operation.edit_context() == Some(context)
                    {
                        None
                    } else {
                        self.sources
                            .iter()
                            .rev()
                            .find(|new| {
                                new.accepted
                                    && !new.retiring
                                    && new.project_generation == old.project_generation
                                    && new.device == old.device
                                    && new.operation.edit_context() == Some(context)
                            })
                            .map(|new| {
                                let predecessor_admitted_through = match new.operation {
                                    SourceOperation::Edit {
                                        predecessor: Some(cut),
                                        ..
                                    } if cut.binding == old.binding => Some(cut.admitted_through),
                                    _ => None,
                                };
                                RetiringSuccessor {
                                    binding: new.binding,
                                    context,
                                    predecessor_admitted_through,
                                }
                            })
                    }
                };
                if let Some(successor) = successor {
                    let old = &mut self.sources[index];
                    old.accepted = false;
                    old.retiring = true;
                    old.editor_retirement.successor = Some(successor);
                    // The original helper must detach without cutting an
                    // active gesture before its editor moves to the successor.
                    old.editor_transfer = old.editor_open;
                }
            }
        }
    }

    /// Validate the exact successor selected by the accepted transition. A
    /// later replacement must not inherit an earlier editor's pending input.
    /// Session must separately validate that its canonical context still matches.
    pub(in crate::native_audio::plugins) fn retiring_successor(
        &self,
        index: usize,
    ) -> Result<RetiringSuccessor, &'static str> {
        let old = self
            .sources
            .get(index)
            .ok_or("vst3 retiring source changed")?;
        let successor = old
            .editor_retirement
            .successor
            .ok_or("vst3 editor replacement is unavailable")?;
        let provider = old
            .provider
            .ok_or("vst3 retiring editor provider is unavailable")?;
        self.sources
            .iter()
            .find(|source| {
                source.binding == successor.binding
                    && source.provider == Some(provider)
                    && successor.binding.root == old.binding.root
                    && source.accepted
                    && !source.retiring
                    && source.project_generation == old.project_generation
                    && source.device == old.device
                    && source.operation.edit_context() == Some(successor.context)
            })
            .ok_or("vst3 editor replacement changed before its edit was transferred")?;
        Ok(successor)
    }
}
