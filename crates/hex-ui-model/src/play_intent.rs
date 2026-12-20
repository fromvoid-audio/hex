//! UI-side transport intent for rapid commands before callback feedback.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntentToken(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenExhausted;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionError {
    QueueFull,
    TokenExhausted,
}

#[derive(Clone, Copy, Debug)]
struct Intent {
    token: IntentToken,
    desired_playing: bool,
    ticket: Option<u64>,
}

#[derive(Debug)]
pub struct Tracker {
    next_token: u64,
    latest: Option<Intent>,
    awaiting_stop: bool,
}

pub fn has_ui_queue_capacity(pending: usize, capacity: usize) -> bool {
    pending < capacity
}

pub fn prepare_admission(
    tracker: &mut Tracker,
    desired_playing: Option<bool>,
    pending: usize,
    capacity: usize,
) -> Result<Option<IntentToken>, AdmissionError> {
    if !has_ui_queue_capacity(pending, capacity) {
        return Err(AdmissionError::QueueFull);
    }
    desired_playing
        .map(|_| {
            tracker
                .reserve_token()
                .map_err(|_| AdmissionError::TokenExhausted)
        })
        .transpose()
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            next_token: 1,
            latest: None,
            awaiting_stop: false,
        }
    }
}

impl Tracker {
    // The standalone unit target exercises exhaustion without exposing a runtime setter.
    pub fn starting_at(next_token: u64) -> Self {
        Self {
            next_token,
            ..Self::default()
        }
    }

    /// Reserve a unique token before admission. Call `admit` only after the
    /// control or bounded UI queue accepts the corresponding action.
    pub fn reserve_token(&mut self) -> Result<IntentToken, TokenExhausted> {
        let token = IntentToken(self.next_token);
        self.next_token = self.next_token.checked_add(1).ok_or(TokenExhausted)?;
        Ok(token)
    }

    pub fn admit(&mut self, token: IntentToken, desired_playing: bool) {
        self.latest = Some(Intent {
            token,
            desired_playing,
            ticket: None,
        });
        self.awaiting_stop = false;
    }

    pub fn attach_ticket(&mut self, token: IntentToken, ticket: u64) {
        if let Some(intent) = self.latest.as_mut()
            && intent.token == token
        {
            intent.ticket = Some(ticket);
        }
    }

    pub fn clear_if_current(&mut self, token: IntentToken) {
        if self.latest.is_some_and(|intent| intent.token == token) {
            self.latest = None;
        }
    }

    pub fn desired_playing(&self, actual_playing: bool) -> bool {
        if self.awaiting_stop {
            return false;
        }
        self.latest
            .map_or(actual_playing, |intent| intent.desired_playing)
    }

    /// Priority Stop never needs a UI token or bounded-queue capacity.
    pub fn priority_stop(&mut self) {
        self.latest = None;
        self.awaiting_stop = true;
    }

    pub fn clear(&mut self) {
        self.latest = None;
        self.awaiting_stop = false;
    }

    /// Resolve only the latest intent. An earlier command's consumed ticket
    /// cannot erase a newer unsent Play/Pause intent.
    pub fn reconcile(
        &mut self,
        consumed_high_water: u64,
        actual_playing: bool,
        rejected_ticket: Option<u64>,
    ) {
        if let Some(ticket) = self.latest.and_then(|intent| intent.ticket)
            && (rejected_ticket == Some(ticket) || consumed_high_water >= ticket)
        {
            self.reconcile_receipt(ticket, actual_playing, rejected_ticket != Some(ticket));
        } else {
            self.reconcile_actual(actual_playing);
        }
    }

    /// An applied Pause receipt precedes the audible end of the fade. Keep
    /// the stopped intent until the callback catches up or a newer command
    /// replaces it. A rejected Pause must leave the transport controllable.
    pub fn reconcile_receipt(&mut self, ticket: u64, actual_playing: bool, applied: bool) {
        self.reconcile_actual(actual_playing);
        if let Some(intent) = self.latest
            && intent.ticket == Some(ticket)
        {
            self.awaiting_stop = applied && !intent.desired_playing && actual_playing;
            self.latest = None;
        }
    }

    pub fn reconcile_actual(&mut self, actual_playing: bool) {
        if self.awaiting_stop && !actual_playing {
            self.awaiting_stop = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_successful_current_pause_holds_intent_through_the_fade() {
        let mut tracker = Tracker::default();
        for rejected in [true, false] {
            let pause = tracker.reserve_token().unwrap();
            tracker.admit(pause, false);
            tracker.attach_ticket(pause, 2);
            tracker.reconcile_receipt(1, true, true);
            assert!(!tracker.desired_playing(true));
            tracker.reconcile(2, true, rejected.then_some(2));
            assert_eq!(tracker.desired_playing(true), rejected);
        }
        tracker.reconcile_actual(false);
        assert!(tracker.desired_playing(true));
    }
}
