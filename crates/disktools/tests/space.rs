use disktools::{DiskSpace, disk_space};

#[test]
fn matches_system_settings_on_the_owners_mac() {
    // Read-only figures from this Mac (2026-12-03): statfs says 840.96 GB used,
    // System Settings says ~727 GB.
    let s = disk_space(994_610_155_520, 153_652_387_840, Some(267_529_708_489));
    assert_eq!(
        s,
        DiskSpace {
            total: 994_610_155_520,
            used: 727_080_447_031,
            available: 267_529_708_489,
            purgeable: 113_877_320_649,
        }
    );
}

#[test]
fn no_purgeable_accounting_falls_back_to_statfs() {
    // External or non-APFS volumes report important == available, or nothing at all.
    let a = disk_space(1_000, 400, Some(400));
    let b = disk_space(1_000, 400, None);
    let want = DiskSpace { total: 1_000, used: 600, available: 400, purgeable: 0 };
    assert_eq!(a, want);
    assert_eq!(b, want);
}

#[test]
fn odd_values_are_clamped() {
    // Important below available (the two are sampled a moment apart): what's free now wins.
    let s = disk_space(1_000, 500, Some(450));
    assert_eq!((s.used, s.available, s.purgeable), (500, 500, 0));
    // Important above total: nothing used, never an underflow.
    let s = disk_space(1_000, 900, Some(1_200));
    assert_eq!((s.used, s.available, s.purgeable), (0, 1_000, 100));
}

#[test]
fn zero_important_figure_is_ignored() {
    // Some volumes report 0 for important usage: never below what is free right now.
    let s = disk_space(1_000, 400, Some(0));
    assert_eq!((s.used, s.available, s.purgeable), (600, 400, 0));
}
