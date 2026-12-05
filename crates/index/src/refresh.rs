//! When to rebuild a volume's index after FSEvents lost track. Never right away and never in a
//! loop: wait until the disk has been quiet for a while, and only so often per volume. The old
//! index keeps answering (and keeps applying normal events) the whole time.

/// Why a refresh is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefreshKind {
    /// FSEvents dropped events in a burst (the index may miss a few changes).
    Deferred,
    /// The change history itself is gone (ids wrapped, root replaced, history reset).
    HistoryLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshStep {
    Start,
    Wait,
}

#[derive(Debug, Clone)]
pub struct RefreshPolicy {
    /// Seconds without any FSEvents before a refresh may start.
    pub quiet_secs: u64,
    /// Minimum seconds between refreshes after dropped events.
    pub deferred_gap_secs: u64,
    /// Minimum seconds between refreshes after lost history.
    pub lost_gap_secs: u64,
}

impl Default for RefreshPolicy {
    fn default() -> Self {
        RefreshPolicy {
            quiet_secs: 60,
            deferred_gap_secs: 6 * 3600,
            lost_gap_secs: 3600,
        }
    }
}

/// Start a refresh now, or keep waiting. Times are Unix seconds; `last_event` is when FSEvents
/// last delivered anything, `last_refresh` when this volume was last rebuilt.
pub fn decide_refresh(
    kind: RefreshKind,
    now: u64,
    last_event: u64,
    last_refresh: Option<u64>,
    p: &RefreshPolicy,
) -> RefreshStep {
    let quiet = now.saturating_sub(last_event) >= p.quiet_secs;
    let gap = match kind {
        RefreshKind::Deferred => p.deferred_gap_secs,
        RefreshKind::HistoryLost => p.lost_gap_secs,
    };
    let rested = last_refresh.is_none_or(|t| now.saturating_sub(t) >= gap);
    if quiet && rested {
        RefreshStep::Start
    } else {
        RefreshStep::Wait
    }
}
