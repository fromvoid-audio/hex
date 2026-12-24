//! Display handoff for ordinary edits released by a pointer interaction.
//!
//! Mouse-up ends input capture, not display custody. Keep the owner's immutable
//! final preview until its own terminal and canonical state are received in the
//! same synchronous `EditorView::receive`; do not use a timer, an arbitrary
//! revision change or an idle queue as a completion witness. Repaint and hit/
//! overwrite geometry must use that same preview while it is pending.
//! Regression tests must complete repaints while acknowledgement is delayed,
//! then check the handoff. A final-state assertion alone misses release flicker.
//!
//! Owners retain their typed payload, exact request matcher and source identity.
//! Create a receipt before enqueueing; stamp it only AFTER successful Service
//! submission (including retries/barriers), using the resulting pending count.
//! Full queues keep the queued receipt; admission refusal, closed service and
//! source replacement retire it. Selection/blur/Escape can cancel held input,
//! but cannot undo a released edit already admitted to the worker.
//!
//! This follows the Service's ordered ordinary request completions. Every
//! `request_complete` counts, including typed gesture completions counted by the
//! controller. Existing keyed device GestureClient acknowledgements remain their
//! own stronger protocol; never replace those with an ordinary FIFO receipt.
use std::{collections::BTreeMap, num::NonZeroUsize};

#[derive(Debug)]
pub struct Receipt {
    generation: u64,
    state: State,
}

#[derive(Debug)]
enum State {
    Queued,
    Submitted(NonZeroUsize),
    Finished,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Disposition {
    Waiting,
    Terminal,
    Invalidated,
}

impl Receipt {
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            state: State::Queued,
        }
    }

    pub fn is_queued(&self) -> bool {
        matches!(self.state, State::Queued)
    }

    /// Returns false for an invalid or duplicate stamp; never rebinds custody.
    pub fn submitted(&mut self, pending: usize) -> bool {
        let Some(pending) = NonZeroUsize::new(pending) else {
            return false;
        };
        if !self.is_queued() {
            return false;
        }
        self.state = State::Submitted(pending);
        true
    }

    pub fn observe(
        &mut self,
        generation: u64,
        project_replaced: bool,
        request_complete: bool,
    ) -> Disposition {
        if matches!(self.state, State::Finished) {
            return Disposition::Waiting;
        }
        if project_replaced || generation != self.generation {
            self.state = State::Finished;
            return Disposition::Invalidated;
        }
        if request_complete && let State::Submitted(remaining) = self.state {
            if let Some(next) = NonZeroUsize::new(remaining.get() - 1) {
                self.state = State::Submitted(next);
            } else {
                self.state = State::Finished;
                return Disposition::Terminal;
            }
        }
        Disposition::Waiting
    }
}

/// Terminal outcome emitted by [`PendingReceiptRegistry::observe`] for one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptKeyEvent<K> {
    Terminal(K),
    Invalidated(K),
}

/// Typed, ordered registry of in-flight pending-edit receipts keyed by edit category.
///
/// Consolidates receipt lifecycle transitions (enqueue, submission stamp, ordered ACK
/// advancement, refusal retirement, abandonment cleanup, and atomic disconnect retirement)
/// so callers never maintain scattered manual clear lists across disconnect/receive paths.
#[derive(Debug)]
pub struct PendingReceiptRegistry<K> {
    entries: BTreeMap<K, Vec<Receipt>>,
}

impl<K> Default for PendingReceiptRegistry<K> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }
}

impl<K: Copy + Ord> PendingReceiptRegistry<K> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a newly queued pending edit under `key` bound to `generation`.
    pub fn enqueue(&mut self, key: K, generation: u64) {
        self.entries
            .entry(key)
            .or_default()
            .push(Receipt::new(generation));
    }

    /// Stamp the oldest queued receipt for `key` with the resulting `pending` worker count.
    /// Returns `false` if no queued receipt exists or `pending == 0`.
    pub fn mark_submitted(&mut self, key: K, pending: usize) -> bool {
        let Some(receipts) = self.entries.get_mut(&key) else {
            return false;
        };
        let Some(receipt) = receipts.iter_mut().find(|receipt| receipt.is_queued()) else {
            return false;
        };
        receipt.submitted(pending)
    }

    /// Advance every active receipt against one ordered session event,
    /// invoking `on_event` in key order for each terminal or invalidated receipt
    /// without allocating a result vector when none retire.
    pub fn observe_with(
        &mut self,
        generation: u64,
        project_replaced: bool,
        request_complete: bool,
        mut on_event: impl FnMut(ReceiptKeyEvent<K>),
    ) {
        self.entries.retain(|&key, receipts| {
            receipts.retain_mut(|receipt| {
                match receipt.observe(generation, project_replaced, request_complete) {
                    Disposition::Waiting => true,
                    Disposition::Terminal => {
                        on_event(ReceiptKeyEvent::Terminal(key));
                        false
                    }
                    Disposition::Invalidated => {
                        on_event(ReceiptKeyEvent::Invalidated(key));
                        false
                    }
                }
            });
            !receipts.is_empty()
        });
    }

    /// Advance every active receipt against one ordered session event.
    /// Completed and invalidated receipts are removed atomically and reported in key order.
    pub fn observe(
        &mut self,
        generation: u64,
        project_replaced: bool,
        request_complete: bool,
    ) -> Vec<ReceiptKeyEvent<K>> {
        let mut events = Vec::new();
        self.observe_with(generation, project_replaced, request_complete, |event| {
            events.push(event);
        });
        events
    }

    /// Retire all receipts registered under `key` (for example, on submission refusal).
    pub fn retire_key(&mut self, key: K) -> bool {
        self.entries.remove(&key).is_some()
    }

    /// Retire all submitted receipts when the worker queue is completely idle,
    /// preserving any queued-but-unsubmitted receipts. Returns each retired key once.
    pub fn retire_abandoned(&mut self) -> Vec<K> {
        let mut retired = Vec::new();
        let mut empty_keys = Vec::new();
        for (&key, receipts) in &mut self.entries {
            let before = receipts.len();
            receipts.retain(|receipt| receipt.is_queued());
            if receipts.len() != before {
                retired.push(key);
            }
            if receipts.is_empty() {
                empty_keys.push(key);
            }
        }
        for key in empty_keys {
            self.entries.remove(&key);
        }
        retired
    }

    /// Atomically retire every active receipt across all categories on worker disconnect.
    pub fn retire_all_on_disconnect(&mut self) -> Vec<K> {
        let keys: Vec<K> = self.entries.keys().copied().collect();
        self.entries.clear();
        keys
    }

    pub fn is_pending(&self, key: K) -> bool {
        self.entries.get(&key).is_some_and(|list| !list.is_empty())
    }

    pub fn has_any_pending(&self) -> bool {
        !self.entries.is_empty()
    }

    pub fn active_count(&self) -> usize {
        self.entries.values().map(Vec::len).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_and_earlier_events_cannot_retire_released_display() {
        let mut receipt = Receipt::new(7);
        assert_eq!(receipt.observe(7, false, true), Disposition::Waiting);
        assert!(!receipt.submitted(0));
        assert!(receipt.submitted(2));
        assert!(!receipt.submitted(1));
        assert_eq!(receipt.observe(7, false, false), Disposition::Waiting);
        assert_eq!(receipt.observe(7, false, true), Disposition::Waiting);
        // Success/refusal and revision equality are deliberately not inputs:
        // the same exact terminal releases paint for either canonical outcome.
        assert_eq!(receipt.observe(7, false, true), Disposition::Terminal);
        assert_eq!(receipt.observe(7, false, true), Disposition::Waiting);
        assert!(!receipt.submitted(1));
    }

    #[test]
    fn project_replacement_invalidates_both_queued_and_submitted_receipts() {
        for submitted in [false, true] {
            for replaced in [false, true] {
                let mut receipt = Receipt::new(7);
                if submitted {
                    assert!(receipt.submitted(3));
                }
                assert_eq!(
                    receipt.observe(if replaced { 7 } else { 8 }, replaced, false),
                    Disposition::Invalidated
                );
                assert!(!receipt.submitted(1));
            }
        }
    }
}

#[cfg(test)]
mod macro_gesture_tests {
    use super::*;

    #[test]
    fn macro_gesture_receipt_holds_final_preview_across_repaints_until_exact_ack_or_invalidation() {
        // Released macro knob drag submits a typed SetMacroValue edit at generation 7
        // while 2 earlier edits are still in flight (pending count = 3).
        let mut receipt = Receipt::new(7);
        assert!(receipt.is_queued());
        assert!(receipt.submitted(3));
        assert!(
            !receipt.submitted(1),
            "duplicate submission stamp must be refused"
        );

        // Intermediate repaints before ACK (no completion yet) keep frozen preview active.
        assert_eq!(receipt.observe(7, false, false), Disposition::Waiting);
        // Earlier requests 1 & 2 complete; macro edit still awaits its own exact ACK.
        assert_eq!(receipt.observe(7, false, true), Disposition::Waiting);
        assert_eq!(receipt.observe(7, false, true), Disposition::Waiting);
        // Exact terminal ACK arrives alongside canonical state -> retire preview atomically!
        assert_eq!(receipt.observe(7, false, true), Disposition::Terminal);
        // Post-terminal observations remain settled without re-firing.
        assert_eq!(receipt.observe(7, false, true), Disposition::Waiting);

        // Source/project replacement invalidates a pending macro preview immediately.
        let mut replaced_receipt = Receipt::new(7);
        assert!(replaced_receipt.submitted(2));
        assert_eq!(
            replaced_receipt.observe(7, true, false),
            Disposition::Invalidated
        );

        // Stale generation (refusal/reload) invalidates without mutating canonical state.
        let mut stale_receipt = Receipt::new(7);
        assert!(stale_receipt.submitted(1));
        assert_eq!(
            stale_receipt.observe(8, false, false),
            Disposition::Invalidated
        );
    }
}

#[cfg(test)]
mod macro_variation_gesture_tests {
    use super::*;

    #[test]
    fn macro_variation_recall_receipt_handles_delayed_ack_cancellation_and_project_replacement() {
        // Triggering one atomic variation recall enqueues a single receipt at generation 12.
        let mut recall = Receipt::new(12);
        assert!(recall.is_queued());
        // Before worker admission, a project replacement cancels custody immediately.
        let mut cancelled_before_submit = Receipt::new(12);
        assert_eq!(
            cancelled_before_submit.observe(12, true, false),
            Disposition::Invalidated
        );

        // Once admitted with 1 prior request ahead (pending = 2), repaints hold the
        // recalled variation preview steady until exact terminal ACK arrives.
        assert!(recall.submitted(2));
        assert_eq!(recall.observe(12, false, false), Disposition::Waiting);
        assert_eq!(recall.observe(12, false, true), Disposition::Waiting);
        assert_eq!(recall.observe(12, false, true), Disposition::Terminal);

        // Prepare refusal or reload bumps generation -> invalidates without leaving stale preview.
        let mut refused = Receipt::new(12);
        assert!(refused.submitted(1));
        assert_eq!(refused.observe(13, false, false), Disposition::Invalidated);
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum Slot {
        ClipMove,
        Fade,
        Gain,
        TrackReorder,
    }

    #[test]
    fn registry_tracks_staggered_delayed_acks_without_premature_release() {
        let mut registry = PendingReceiptRegistry::new();
        registry.enqueue(Slot::ClipMove, 4);
        registry.enqueue(Slot::Fade, 4);
        assert!(registry.mark_submitted(Slot::ClipMove, 1));
        assert!(registry.mark_submitted(Slot::Fade, 2));
        assert_eq!(registry.active_count(), 2);

        // Repaint without completion keeps both previews frozen.
        assert!(registry.observe(4, false, false).is_empty());
        assert!(registry.is_pending(Slot::ClipMove));
        assert!(registry.is_pending(Slot::Fade));

        // First ACK retires ClipMove only; Fade remains held until its exact ACK.
        assert_eq!(
            registry.observe(4, false, true),
            vec![ReceiptKeyEvent::Terminal(Slot::ClipMove)]
        );
        assert!(!registry.is_pending(Slot::ClipMove));
        assert!(registry.is_pending(Slot::Fade));

        // Second ACK retires Fade cleanly.
        assert_eq!(
            registry.observe(4, false, true),
            vec![ReceiptKeyEvent::Terminal(Slot::Fade)]
        );
        assert!(!registry.has_any_pending());
    }

    #[test]
    fn registry_retires_refusal_disconnect_abandonment_and_project_replacement_atomically() {
        let mut registry = PendingReceiptRegistry::new();
        registry.enqueue(Slot::ClipMove, 9);
        registry.enqueue(Slot::Gain, 9);
        registry.enqueue(Slot::TrackReorder, 9);
        assert!(registry.mark_submitted(Slot::ClipMove, 2));
        assert!(registry.mark_submitted(Slot::Gain, 3));
        // Refusal retires only Gain; ClipMove and queued TrackReorder stay active.
        assert!(registry.retire_key(Slot::Gain));
        assert!(!registry.is_pending(Slot::Gain));
        assert!(registry.is_pending(Slot::ClipMove));
        assert!(registry.is_pending(Slot::TrackReorder));

        // Abandonment retires submitted ClipMove but keeps queued TrackReorder.
        assert_eq!(registry.retire_abandoned(), vec![Slot::ClipMove]);
        assert!(!registry.is_pending(Slot::ClipMove));
        assert!(registry.is_pending(Slot::TrackReorder));

        // Worker disconnect retires every remaining category in one call.
        registry.enqueue(Slot::Fade, 9);
        assert!(registry.mark_submitted(Slot::Fade, 1));
        assert_eq!(
            registry.retire_all_on_disconnect(),
            vec![Slot::Fade, Slot::TrackReorder]
        );
        assert!(!registry.has_any_pending());

        // Project replacement invalidates both queued and submitted receipts across keys.
        registry.enqueue(Slot::ClipMove, 9);
        registry.enqueue(Slot::Fade, 9);
        assert!(registry.mark_submitted(Slot::Fade, 2));
        assert_eq!(
            registry.observe(9, true, false),
            vec![
                ReceiptKeyEvent::Invalidated(Slot::ClipMove),
                ReceiptKeyEvent::Invalidated(Slot::Fade),
            ]
        );
        assert!(!registry.has_any_pending());
    }
}
