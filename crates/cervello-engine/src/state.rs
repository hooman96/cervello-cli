use cervello_contract::{Event, ReviewState, StateTransition, now_rfc3339};

/// Pure transition table: QUEUED → SNAPSHOTTED → ANALYZING → VERIFYING →
/// COMPLETED, and any non-terminal state may end FAILED/CANCELLED/SUPERSEDED.
pub fn can_transition(from: ReviewState, to: ReviewState) -> bool {
    use ReviewState::*;
    if matches!(from, Completed | Failed | Cancelled | Superseded) {
        return false;
    }
    if matches!(to, Failed | Cancelled | Superseded) {
        return true;
    }
    matches!(
        (from, to),
        (Queued, Snapshotted) | (Snapshotted, Analyzing) | (Analyzing, Verifying) | (Verifying, Completed)
    )
}

/// Receives every review state transition (terminal output today, SSE later).
pub trait EventSink: Send + Sync {
    fn emit(&self, event: &Event);
}

pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _: &Event) {}
}

/// Tracks one review's state, validating and recording each transition.
pub(crate) struct Run<'a> {
    review_id: String,
    pub state: ReviewState,
    pub transitions: Vec<StateTransition>,
    sink: &'a dyn EventSink,
}

impl<'a> Run<'a> {
    pub fn new(review_id: &str, sink: &'a dyn EventSink) -> Self {
        let mut run = Self { review_id: review_id.into(), state: ReviewState::Queued, transitions: vec![], sink };
        run.record(ReviewState::Queued, None);
        run
    }

    pub fn advance(&mut self, to: ReviewState, note: Option<String>) -> anyhow::Result<()> {
        anyhow::ensure!(can_transition(self.state, to), "illegal review transition {:?} -> {:?}", self.state, to);
        self.state = to;
        self.record(to, note);
        Ok(())
    }

    fn record(&mut self, state: ReviewState, note: Option<String>) {
        let at = now_rfc3339();
        self.sink.emit(&Event { review_id: self.review_id.clone(), state, at: at.clone(), note: note.clone() });
        self.transitions.push(StateTransition { state, at, note });
    }
}
