//! Planned handoff admission and runtime state commit.
use super::*;

pub(super) mod analytic_import;
mod chain_and_tail_plan;
mod commit_transfer;
mod compensation_plan;
mod fast_reset;
mod preflight;
mod scratch;
mod tail_alignment;
mod tail_group_activation;

pub(in crate::session_playback) use scratch::HandoffScratch;

use chain_and_tail_plan::ChainPlanInput;
use compensation_plan::CompensationInput;
use preflight::PreflightInput;

#[derive(Clone, Copy)]
pub(super) struct PlannedHandoffOptions<'a> {
    pub(super) live: bool,
    pub(super) restart: Restart,
    pub(super) source_transfer: Option<&'a crate::source_effect_stage::SourceEffectTransfer>,
    pub(super) continuation: Option<&'a hex_lattice::ForeignConfigurationContinuation<'a>>,
    pub(super) anchor: Option<&'a PreparedTempoAnchor>,
}

impl SessionPlayback {
    pub(super) fn inherit_state_planned_once(
        &mut self,
        previous: &mut Self,
        mut groups: Option<crate::audio_candidate::groups::Transfer<'_>>,
        mut demand: Option<&mut super::stream_demand::HandoffDemand<'_>>,
        options: PlannedHandoffOptions<'_>,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        let mut scratch = self
            .handoff_policy
            .handoff_scratch
            .take()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        scratch.cut_tails = false;
        let mut result = self.inherit_state_planned_with_scratch(
            previous,
            &mut scratch,
            groups
                .as_mut()
                .map(crate::audio_candidate::groups::Transfer::reborrow),
            demand.as_deref_mut(),
            options,
        );
        // A ringing tail must never hold up an edit: reverbs outlast the
        // publication deadline. This refusal comes before any commit or group
        // journaling, so plan again without the tails. The owner smooths the
        // audible join. A further refusal can still restart the graph.
        if result == Err(SessionPlaybackError::GroupTailRoutingBusy) {
            scratch.cut_tails = true;
            result = self
                .inherit_state_planned_with_scratch(previous, &mut scratch, groups, demand, options)
                .map(|report| SessionHandoffReport {
                    tail_cuts: scratch.tails.tail_cuts,
                    ..report
                });
        }
        // An unrelated change in the same revision, such as a new delay, can
        // still refuse. Report the skipped chase so the owner restarts instead
        // of leaving audio on the old revision.
        if result.is_err()
            && self.handoff_policy.candidate_admission_open
            && scratch.chase.skips_note_chase
        {
            result = Err(SessionPlaybackError::MutableInstrumentChase);
        }
        self.handoff_policy.handoff_scratch = Some(scratch);
        result
    }

    #[inline(never)]
    fn inherit_state_planned_with_scratch(
        &mut self,
        previous: &mut Self,
        scratch: &mut HandoffScratch,
        groups: Option<crate::audio_candidate::groups::Transfer<'_>>,
        demand: Option<&mut super::stream_demand::HandoffDemand<'_>>,
        options: PlannedHandoffOptions<'_>,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        let PlannedHandoffOptions {
            live,
            restart,
            source_transfer,
            continuation,
            anchor,
        } = options;
        scratch.chase.skips_note_chase = false;
        // Before looking ahead, so the same random follows are found.
        self.clocks.run = previous.clocks.run;
        let mut preflight = self.preflight_handoff(
            previous,
            PreflightInput {
                has_groups: groups.is_some(),
                demand: demand.as_deref(),
                restart,
                source_transfer,
                continuation,
                anchor,
            },
            &mut scratch.foreign_handoff,
        )?;
        if scratch.cut_tails && preflight.tail_policy == DeviceEditTailPolicy::Preserve {
            preflight.tail_policy = DeviceEditTailPolicy::Cut;
        }
        let comp = self.plan_compensation(
            previous,
            &preflight,
            &scratch.foreign_handoff,
            CompensationInput {
                has_groups: groups.is_some(),
                demand: demand.as_deref(),
                restart,
                source_transfer,
                anchor,
            },
            &mut scratch.main_pass_delay,
        )?;
        self.plan_chains_and_tails(
            previous,
            &preflight,
            &comp,
            scratch,
            ChainPlanInput {
                groups,
                demand,
                live,
                source_transfer,
                continuation,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_consumes_single_candidate_admission_opportunity() {
        let project = hex_project::Project::new(48_000).unwrap();
        let media = std::collections::BTreeMap::new();
        let sine = Arc::new(crate::SineTable::new());
        let rev = Arc::new(PreparedRevision::prepare(&project, &media, sine, None).unwrap());
        let mut previous = SessionPlayback::new(Arc::clone(&rev)).unwrap();
        previous.play_from(64).unwrap();
        let mut candidate = SessionPlayback::new(rev).unwrap();
        assert!(candidate.handoff_policy.candidate_admission_open);
        candidate
            .inherit_state_planned_once(
                &mut previous,
                None,
                None,
                PlannedHandoffOptions {
                    live: false,
                    restart: Restart::None,
                    source_transfer: None,
                    continuation: None,
                    anchor: None,
                },
            )
            .unwrap();
        assert!(!candidate.handoff_policy.candidate_admission_open);
        assert_eq!(candidate.arrangement_frame(), 64);
    }

    #[test]
    fn live_handoff_fits_within_constrained_coreaudio_stack() {
        let project = hex_project::Project::new(48_000).unwrap();
        let media = std::collections::BTreeMap::new();
        let sine = Arc::new(crate::SineTable::new());
        let rev = Arc::new(PreparedRevision::prepare(&project, &media, sine, None).unwrap());
        let mut previous = Box::new(SessionPlayback::new(Arc::clone(&rev)).unwrap());
        previous.play_from(128).unwrap();
        let mut candidate = Box::new(SessionPlayback::new(rev).unwrap());

        // CoreAudio IOThreads on macOS run with a 512 KB stack; prove live
        // handoff commits cleanly well inside a 256 KB stack (even unoptimized).
        let (candidate, _) = std::thread::Builder::new()
            .name("coreaudio-stack-budget-test".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                candidate
                    .inherit_state_planned_once(
                        &mut previous,
                        None,
                        None,
                        PlannedHandoffOptions {
                            live: true,
                            restart: Restart::None,
                            source_transfer: None,
                            continuation: None,
                            anchor: None,
                        },
                    )
                    .unwrap();
                (candidate, previous)
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(!candidate.handoff_policy.candidate_admission_open);
        assert_eq!(candidate.arrangement_frame(), 128);
        assert!(candidate.handoff_policy.handoff_scratch.is_some());
    }
}
