use index::{
    Index, IndexBuilder, RefreshKind, RefreshPolicy, RefreshStep, WatchEvent, classify_event,
    decide_refresh, dedupe_events,
};
use std::path::{Path, PathBuf};

const H: u64 = 3600;

fn policy() -> RefreshPolicy {
    RefreshPolicy::default()
}

#[test]
fn deferred_refresh_waits_for_quiet_and_rate_limit() {
    let p = policy();
    let now = 100_000;
    // Events still arriving: wait.
    assert_eq!(decide_refresh(RefreshKind::Deferred, now, now - 10, None, &p), RefreshStep::Wait);
    // Quiet for a minute and never refreshed: go.
    assert_eq!(decide_refresh(RefreshKind::Deferred, now, now - 60, None, &p), RefreshStep::Start);
    // Refreshed an hour ago: at most once per 6 hours.
    assert_eq!(
        decide_refresh(RefreshKind::Deferred, now, now - 600, Some(now - H), &p),
        RefreshStep::Wait
    );
    assert_eq!(
        decide_refresh(RefreshKind::Deferred, now, now - 600, Some(now - 7 * H), &p),
        RefreshStep::Start
    );
}

#[test]
fn lost_history_refreshes_sooner_but_still_debounced() {
    let p = policy();
    let now = 100_000;
    assert_eq!(decide_refresh(RefreshKind::HistoryLost, now, now - 5, None, &p), RefreshStep::Wait);
    assert_eq!(
        decide_refresh(RefreshKind::HistoryLost, now, now - 90, Some(now - 2 * H), &p),
        RefreshStep::Start
    );
    assert_eq!(
        decide_refresh(RefreshKind::HistoryLost, now, now - 90, Some(now - 600), &p),
        RefreshStep::Wait,
        "never loops: at most once an hour"
    );
}

#[test]
fn dropped_events_are_not_lost_history() {
    let root = Path::new("/v");
    let none: Vec<PathBuf> = vec![];
    // MUST_SCAN_SUBDIRS on the root (a burst the kernel coalesced).
    assert_eq!(classify_event(0x1, root, root, &none), Some(WatchEvent::EventsDropped));
    // KERNEL_DROPPED / USER_DROPPED.
    assert_eq!(classify_event(0x4, Path::new("/v/a"), root, &none), Some(WatchEvent::EventsDropped));
    assert_eq!(classify_event(0x2, Path::new("/v/a"), root, &none), Some(WatchEvent::EventsDropped));
    assert_eq!(
        classify_event(0x1, Path::new("/v/a"), root, &none),
        Some(WatchEvent::MustRescan(PathBuf::from("/v/a")))
    );
    assert_eq!(classify_event(0x8, root, root, &none), Some(WatchEvent::HistoryLost));
    assert_eq!(classify_event(0x20, root, root, &none), Some(WatchEvent::RootChanged));
}

fn tiny() -> Index<index::IndexData> {
    Index::new(IndexBuilder::new(PathBuf::from("/v")).finish(), 0)
}

#[test]
fn overlay_records_a_refresh_request_instead_of_a_rebuild() {
    let mut idx = tiny();
    assert_eq!(idx.refresh_wanted(), None);
    idx.apply(WatchEvent::EventsDropped);
    assert_eq!(idx.refresh_wanted(), Some(RefreshKind::Deferred));
    idx.apply(WatchEvent::HistoryLost);
    assert_eq!(idx.refresh_wanted(), Some(RefreshKind::HistoryLost));
    idx.apply(WatchEvent::EventsDropped);
    assert_eq!(idx.refresh_wanted(), Some(RefreshKind::HistoryLost), "never downgraded");
    let mut idx = tiny();
    idx.apply(WatchEvent::RootChanged);
    assert_eq!(idx.refresh_wanted(), Some(RefreshKind::HistoryLost));
}

#[test]
fn dedupe_keeps_dropped_marker() {
    let v = dedupe_events(vec![WatchEvent::EventsDropped, WatchEvent::EventsDropped]);
    assert_eq!(v, [WatchEvent::EventsDropped]);
}
