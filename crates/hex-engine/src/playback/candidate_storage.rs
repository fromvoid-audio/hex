//! Exact fresh-constructor runtime DATA; never a generic Playback declaration.
use super::*;
use crate::{
    AudioRootStorageLedger, AudioStorageError,
    audio_storage::{Location, Owner},
};
impl Playback {
    #[cfg(test)]
    pub(crate) fn test_main_chain(&self) -> Option<&hex_lattice::NativeRuntimeChain> {
        self.runtime.session().map(SessionPlayback::test_main_chain)
    }
    pub(crate) fn candidate_constructor_is_fresh(&self) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| runtime.require_fresh_candidate().is_ok())
    }
    pub(crate) fn visit_fresh_candidate_storage<'a>(
        &'a self,
        ledger: &mut AudioRootStorageLedger<'a>,
    ) -> Result<(), AudioStorageError> {
        let Self {
            metronome,
            tuning_audition,
            project,
            prepared_revision,
            resident_pcm_publication,
            runtime,
            position: _,
            performance_frame: _,
            performance_clock_exhausted: _,
            transport_fade,
            keyboard_selection: _,
            playing: _,
        } = self;
        let PlaybackRuntime::Session(session) = runtime else {
            return Err(AudioStorageError::UnsupportedGraph);
        };
        if resident_pcm_publication.is_some() || tuning_audition.is_some() {
            return Err(AudioStorageError::UnsupportedGraph);
        }
        let revision = prepared_revision
            .as_ref()
            .ok_or(AudioStorageError::UnsupportedGraph)?;
        if !Arc::ptr_eq(project, revision.arrangement()) {
            return Err(AudioStorageError::SourceMismatch);
        }
        ledger.existing_shared(
            project,
            Owner::exclusive(project),
            Location("playback-project", 0),
        )?;
        ledger.existing_shared(
            revision,
            Owner::exclusive(revision),
            Location("playback-revision", 0),
        )?;
        ledger.bytes(
            Owner::exclusive(session),
            Location("session-box", 0),
            std::mem::size_of::<SessionPlayback>(),
        )?;
        session.visit_fresh_candidate_storage(ledger)?;
        ledger.bytes(
            Owner::exclusive(transport_fade),
            Location("transport-fade-box", 0),
            std::mem::size_of::<super::transport_fade::TransportFade>(),
        )?;
        let metronome = metronome
            .as_ref()
            .ok_or(AudioStorageError::UnknownStorage)?;
        ledger.bytes(
            Owner::exclusive(metronome),
            Location("metronome-box", 0),
            std::mem::size_of::<Metronome>(),
        )?;
        metronome.visit_candidate_storage(ledger)
    }
}
