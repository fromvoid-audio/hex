//! Coherent nonowning observation of an actual eligible installation ACK.
//! Each instance has one callback publisher. Repeating the same complete source
//! must not create a false-absence window for bounded control-side readers.
use super::*;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppliedAudioSource {
    pub context: hex_engine::AudioSourceContext,
    pub audio_revision: u64,
    pub output_identity: u64,
}

impl AppliedAudioSource {
    /// Control checks its observation before enqueueing. The callback repeats
    /// the proof against the actual predecessor at installation.
    pub(super) fn permits_loop_successor(
        self,
        playback: &Playback,
        policy: PublicationPolicy,
        generation: u64,
        context: Option<hex_engine::AudioSourceContext>,
    ) -> bool {
        policy.may_carry_recording()
            && playback.recording_loop_source().is_some_and(|marker| {
                self.context == marker.context
                    && self.output_identity == marker.output_identity
                    && self.audio_revision == marker.audio_revision
            })
            && context.is_some_and(|next| {
                next.project_generation == self.context.project_generation
                    && next.project_generation == generation
                    && self.context.editor_revision.checked_add(1) == Some(next.editor_revision)
            })
    }
}

#[derive(Default)]
pub(crate) struct AppliedSourceStatus {
    sequence: AtomicU64,
    root: AtomicU64,
    generation: AtomicU64,
    editor: AtomicU64,
    audio: AtomicU64,
}
impl AppliedSourceStatus {
    pub(crate) fn publish(&self, source: Option<AppliedAudioSource>) {
        self.publish_between(source, || {});
    }
    fn publish_between(&self, source: Option<AppliedAudioSource>, observe: impl FnOnce()) {
        let before = self.sequence.load(SeqCst);
        // The sole publisher can compare its stable fields without opening a
        // write window. Real changes still invalidate readers before replacing
        // any field; contention is never accepted as an installed source.
        if before & 1 == 0
            && self.root.load(SeqCst) == source.map_or(0, |s| s.output_identity)
            && self.generation.load(SeqCst) == source.map_or(0, |s| s.context.project_generation)
            && self.editor.load(SeqCst) == source.map_or(0, |s| s.context.editor_revision)
            && self.audio.load(SeqCst) == source.map_or(0, |s| s.audio_revision)
        {
            return;
        }
        self.sequence.store(before.wrapping_add(1), SeqCst);
        observe();
        self.root
            .store(source.map_or(0, |s| s.output_identity), SeqCst);
        self.generation
            .store(source.map_or(0, |s| s.context.project_generation), SeqCst);
        self.editor
            .store(source.map_or(0, |s| s.context.editor_revision), SeqCst);
        self.audio
            .store(source.map_or(0, |s| s.audio_revision), SeqCst);
        self.sequence.store(before.wrapping_add(2), SeqCst);
    }
    pub(crate) fn read(&self) -> Option<AppliedAudioSource> {
        for _ in 0..3 {
            let before = self.sequence.load(SeqCst);
            if before & 1 != 0 {
                continue;
            }
            let root = self.root.load(SeqCst);
            let generation = self.generation.load(SeqCst);
            let editor = self.editor.load(SeqCst);
            let audio = self.audio.load(SeqCst);
            if before == self.sequence.load(SeqCst) {
                return (root != 0 && audio != 0).then_some(AppliedAudioSource {
                    context: hex_engine::AudioSourceContext {
                        project_generation: generation,
                        editor_revision: editor,
                    },
                    audio_revision: audio,
                    output_identity: root,
                });
            }
        }
        None
    }
}
impl Status {
    // Only the callback extends this run of consecutive verified Loop installs.
    // Other publications break the chain because audio revisions never repeat.
    pub(super) fn note_monitor_loop(&self, before: u64, after: u64) {
        if self.monitor_loop_end.load(Relaxed) != before {
            self.monitor_loop_start.store(before, Relaxed);
        }
        self.monitor_loop_end.store(after, Release);
    }

    /// Keep monitor commands addressed to their original receipt key. The
    /// callback still validates its own slot against the actual installation.
    pub(crate) fn monitor_loop_source(
        &self,
        original: u64,
        epoch: u64,
    ) -> Option<AppliedAudioSource> {
        let current = self.recording_source()?;
        (self.monitor_loop_end.load(Acquire) == current.audio_revision
            && (self.monitor_loop_start.load(Relaxed)..current.audio_revision).contains(&original)
            && self.transport_epoch.load(Acquire) == epoch)
            .then_some(current)
    }

    /// Source for ordinary native restoration only. A second Stop can revoke
    /// the first successor after the callback returned the original graph.
    /// Its identity survives until the next installation, but never authorizes
    /// recording, playback or endpoint access. A fresh fence is still required.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn ordinary_native_restore_source(&self) -> Option<AppliedAudioSource> {
        self.recording_source().or_else(|| {
            let returned = self.returned_ordinary_source.read()?;
            (self.applied_revision.load(Acquire) == returned.audio_revision).then_some(returned)
        })
    }

    /// Exact installed source for native epoch renewal. Ordinary native effects
    /// reuse the coherent recording-source ACK and its matching native revision;
    /// constructor/sampler `applied_audio_source` keeps its existing meaning.
    /// This observation grants no graph, endpoint or native preparation custody.
    pub fn native_effect_source(&self) -> Option<AppliedAudioSource> {
        self.applied_audio_source().or_else(|| {
            let revision = self.ordinary_native_revision.load(Acquire);
            if revision == 0 {
                return None;
            }
            self.recording_source()
                .filter(|source| source.audio_revision == revision)
        })
    }
    /// Expose a synthetic ordinary native revision on the headless test fixture.
    #[cfg(feature = "worker-test-support")]
    pub fn set_ordinary_native_revision_for_test(&self, revision: u64) {
        self.ordinary_native_revision.store(revision, Release);
    }
    /// The ordinary source and epoch eligible for new live parameter input.
    /// Priority Stop invalidates admission before the callback consumes it.
    pub fn live_native_parameter_source(&self) -> Option<(AppliedAudioSource, u64)> {
        self.native_parameter_source(true)
    }
    /// Current ordinary source at the requested transport state. Idle uses the
    /// installed canonical graph observation. After ordinary graph return,
    /// canonical preparation instead requires its held restore fence. Root
    /// independently matches the exact native binding and state in either case.
    pub fn native_parameter_source(&self, playing: bool) -> Option<(AppliedAudioSource, u64)> {
        let epoch = self.transport_epoch.load(Acquire);
        let source = if playing {
            self.native_effect_source()?
        } else {
            self.recording_source()?
        };
        (self.playing.load(Acquire) == playing
            && self.pending_stop_marker.load(Acquire) == 0
            && self.applied_audio_source().is_none()
            && !self.closing.load(Acquire)
            && self.transport_epoch.load(Acquire) == epoch)
            .then_some((source, epoch))
    }
    /// Canonical source captured with the actual installed ordinary or eligible
    /// graph. This is correlation, not sink delivery or admission authority.
    pub fn recording_source(&self) -> Option<AppliedAudioSource> {
        let source = self.recording_source.read()?;
        (self.applied_revision.load(Acquire) == source.audio_revision).then_some(source)
    }
    /// Control-side request witness for a stopped ordinary input monitor.
    /// The callback still revalidates the exact source, epoch, and runtime.
    pub fn paused_input_source(&self) -> Option<(AppliedAudioSource, u64)> {
        let interval = self.paused_input_interval()?;
        (!self.publication_in_flight()).then_some(interval)
    }
    /// The installed stopped interval even while its successor is preparing.
    /// It can keep existing input custody alive but cannot admit a new monitor.
    pub fn paused_input_interval(&self) -> Option<(AppliedAudioSource, u64)> {
        let epoch = self.transport_epoch.load(Acquire);
        let command = self.admitted_ticket.load(Acquire);
        let source = self.recording_source()?;
        (!self.playing.load(Acquire)
            && !self.closing.load(Acquire)
            && !self.device_fault.load(Acquire)
            && !self.render_fault.load(Acquire)
            && self.pending_stop_marker.load(Acquire) == 0
            && self.consumed_command.load(Acquire) == command
            && self.transport_epoch.load(Acquire) == epoch
            && self.admitted_ticket.load(Acquire) == command
            && self.recording_source() == Some(source))
        .then_some((source, epoch))
    }
    /// A settled paused cursor with retained history eligible for note-monitor
    /// preparation. The publication worker still validates the exact revision,
    /// installed endpoints and runtime scope before rendering.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn paused_note_source(&self) -> Option<(AppliedAudioSource, u64)> {
        let scope = self.paused_input_source()?;
        ((self.position.load(Relaxed) != 0 || self.performance_frame.load(Relaxed) != 0)
            && self.paused_input_source() == Some(scope))
        .then_some(scope)
    }
    /// Actual active constructor source, independent of delivery of Submitted
    /// events. None includes bounded-reader contention or a legacy install.
    /// This correlation observation grants neither custody nor readiness.
    pub fn applied_audio_source(&self) -> Option<AppliedAudioSource> {
        let source = self.applied_source.read()?;
        (self.applied_revision.load(Acquire) == source.audio_revision).then_some(source)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_latch_and_vst3_delivery_hold_publication_until_both_finish() {
        use crate::foreign_parameter_delivery::{self as delivery, Receipt};
        for native_first in [true, false] {
            let status = Status::default();
            let (_, _, target, marker) = delivery::tests::fixture();
            let source = target.source;
            status
                .applied_revision
                .store(source.audio_revision, Release);
            status
                .ordinary_native_revision
                .store(source.audio_revision, Release);
            status.recording_source.publish(Some(source));
            status
                .transport_epoch
                .store(target.transport_epoch, Release);
            status.playing.store(true, Release);
            let (mut control, mut callback) = delivery::channel();
            if native_first {
                status
                    .reserve_parameter_input(crate::prepared::ParameterInputOwner::Native)
                    .unwrap();
            }
            let admitted = control
                .begin(
                    &status,
                    source,
                    target.binding,
                    target.operation,
                    target.parameter,
                )
                .unwrap();
            assert_eq!(admitted, target);
            if !native_first {
                status
                    .reserve_parameter_input(crate::prepared::ParameterInputOwner::Native)
                    .unwrap();
            }
            assert!(
                status
                    .reserve_parameter_input(crate::prepared::ParameterInputOwner::Native)
                    .is_err()
            );
            assert!(!status.publication_pending.reserve_publication());
            if !native_first {
                status.parameter_input_end(crate::prepared::ParameterInputOwner::Native);
            }
            assert!(!status.publication_pending.reserve_publication());
            callback.prepare();
            callback.finish(
                Some(marker),
                Some((source, target.transport_epoch)),
                131,
                30,
                true,
                true,
            );
            assert!(
                matches!(control.try_receipt(&status), Some(Receipt::Delivered { target: seen, .. }) if seen == target)
            );
            if native_first {
                assert!(!status.publication_pending.reserve_publication());
                status.parameter_input_end(crate::prepared::ParameterInputOwner::Native);
            }
            assert!(status.publication_pending.reserve_publication());
            assert!(
                control
                    .begin(&status, source, target.binding, 2, target.parameter)
                    .is_err()
            );
        }
    }

    #[test]
    fn monitor_continuity_requires_a_chain_of_installed_toggles_in_one_transport() {
        let status = Status::default();
        status.transport_epoch.store(5, Release);
        let installed = |audio_revision| {
            let source = AppliedAudioSource {
                context: hex_engine::AudioSourceContext {
                    project_generation: 3,
                    editor_revision: audio_revision + 2,
                },
                audio_revision,
                output_identity: 10,
            };
            status.recording_source.publish(Some(source));
            status.applied_revision.store(audio_revision, Release);
            source
        };
        installed(9);
        status.note_monitor_loop(9, 10);
        assert_eq!(status.monitor_loop_source(9, 5), None);
        let first = installed(10);
        assert_eq!(status.monitor_loop_source(9, 5), Some(first));
        status.note_monitor_loop(10, 12);
        let second = installed(12);
        for original in [9, 10] {
            assert_eq!(status.monitor_loop_source(original, 5), Some(second));
            assert_eq!(status.monitor_loop_source(original, 6), None);
        }
        installed(13);
        assert_eq!(status.monitor_loop_source(9, 5), None);
        status.note_monitor_loop(13, 14);
        let last = installed(14);
        assert_eq!(status.monitor_loop_source(10, 5), None);
        assert_eq!(status.monitor_loop_source(13, 5), Some(last));
    }

    #[test]
    fn unchanged_source_stays_observable_at_callback_republication_frontier() {
        let status = Status::default();
        let source = AppliedAudioSource {
            context: hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: 7,
            },
            audio_revision: 3,
            output_identity: 9,
        };
        status
            .applied_revision
            .store(source.audio_revision, Release);
        status
            .ordinary_native_revision
            .store(source.audio_revision, Release);
        status.recording_source.publish(Some(source));
        let seen = std::cell::Cell::new(Some(source));
        status
            .recording_source
            .publish_between(Some(source), || seen.set(status.native_effect_source()));
        assert_eq!(
            seen.get(),
            Some(source),
            "an unchanged callback publication must not cancel a live source reader"
        );
        assert_eq!(status.native_effect_source(), Some(source));
    }

    #[test]
    fn real_source_change_and_removal_revoke_reader_before_data_replacement() {
        let source = AppliedSourceStatus::default();
        let first = AppliedAudioSource {
            context: hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: 7,
            },
            audio_revision: 3,
            output_identity: 9,
        };
        let next = AppliedAudioSource {
            audio_revision: 4,
            ..first
        };
        source.publish(Some(first));
        let observed = std::cell::Cell::new(false);
        source.publish_between(Some(next), || {
            observed.set(true);
            assert_eq!(source.read(), None);
        });
        assert!(
            observed.get(),
            "sensitivity: the changed-source write frontier must be exercised"
        );
        assert_eq!(source.read(), Some(next));
        source.publish_between(None, || assert_eq!(source.read(), None));
        assert_eq!(source.read(), None);
    }
    #[test]
    fn missing_unacked_contended_or_legacy_source_is_never_reported_as_applied() {
        let status = Status::default();
        let source = AppliedAudioSource {
            context: hex_engine::AudioSourceContext {
                project_generation: 2,
                editor_revision: 7,
            },
            audio_revision: 3,
            output_identity: 9,
        };
        status.applied_source.publish(Some(source));
        assert_eq!(status.applied_audio_source(), None);
        status.applied_revision.store(3, Release);
        assert_eq!(status.applied_audio_source(), Some(source));
        status.applied_source.sequence.store(3, SeqCst);
        assert_eq!(status.applied_audio_source(), None);
        status.applied_source.sequence.store(4, SeqCst);
        status.applied_source.publish(None);
        assert_eq!(status.applied_audio_source(), None);
    }

    #[test]
    fn parameter_source_requires_exact_transport_mode_and_current_ordinary_graph() {
        let status = Status::default();
        let source = AppliedAudioSource {
            context: hex_engine::AudioSourceContext {
                project_generation: 3,
                editor_revision: 7,
            },
            audio_revision: 9,
            output_identity: 11,
        };
        status.recording_source.publish(Some(source));
        status.applied_revision.store(9, Release);
        status.transport_epoch.store(5, Release);
        assert_eq!(status.native_parameter_source(false), Some((source, 5)));
        assert_eq!(status.live_native_parameter_source(), None);
        status.pending_stop_marker.store(1, Release);
        assert_eq!(status.native_parameter_source(false), None);
        status.pending_stop_marker.store(0, Release);
        status.playing.store(true, Release);
        status.ordinary_native_revision.store(9, Release);
        assert_eq!(status.native_parameter_source(false), None);
        assert_eq!(status.live_native_parameter_source(), Some((source, 5)));
        status.closing.store(true, Release);
        assert_eq!(status.live_native_parameter_source(), None);
        status.closing.store(false, Release);
        status.playing.store(false, Release);
        status.applied_source.publish(Some(source));
        assert_eq!(status.native_parameter_source(false), None);
        status.applied_source.publish(None);
        status.applied_revision.store(10, Release);
        assert_eq!(status.native_parameter_source(false), None);
    }
}
