use disktools::{RingSeg, ring_hit, ring_layout};

const GAP: f64 = 1.5;

fn span(s: &RingSeg) -> f64 {
    s.end - s.start
}

#[test]
fn angles_sum_to_full_circle_minus_gaps() {
    let segs = ring_layout(&[500, 300, 200], GAP, 0.02);
    assert_eq!(segs.len(), 3);
    let total: f64 = segs.iter().map(span).sum();
    assert!((total - (360.0 - 3.0 * GAP)).abs() < 1e-9, "{total}");
    // Largest first, clockwise from 12 o'clock, proportional to size.
    assert_eq!(segs[0].child, Some(0));
    assert!(segs[0].start.abs() < 1e-9);
    assert!((span(&segs[0]) / span(&segs[1]) - 5.0 / 3.0).abs() < 1e-9);
    for w in segs.windows(2) {
        assert!((w[1].start - (w[0].end + GAP)).abs() < 1e-9, "a gap between segments");
    }
}

#[test]
fn sorted_by_size_regardless_of_input_order() {
    let segs = ring_layout(&[10, 70, 20], GAP, 0.02);
    let order: Vec<Option<usize>> = segs.iter().map(|s| s.child).collect();
    assert_eq!(order, [Some(1), Some(2), Some(0)]);
}

#[test]
fn small_children_merge_into_other() {
    // 1% + 0.5% + 0.5% are under 2%: one grey "Other" with 3 items at the end.
    let segs = ring_layout(&[900, 80, 10, 5, 5], GAP, 0.02);
    assert_eq!(segs.len(), 3);
    let other = segs.last().unwrap();
    assert_eq!(other.child, None);
    assert_eq!(other.count, 3);
    assert_eq!(other.bytes, 20);
    assert_eq!(other.members, [2, 3, 4]);
}

#[test]
fn zero_sizes_ignored_and_single_child_is_a_full_ring() {
    let segs = ring_layout(&[0, 42, 0], GAP, 0.02);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].child, Some(1));
    assert!((span(&segs[0]) - 360.0).abs() < 1e-9, "no gap with one segment");
    assert!(ring_layout(&[0, 0], GAP, 0.02).is_empty());
    assert!(ring_layout(&[], GAP, 0.02).is_empty());
}

#[test]
fn a_single_tiny_child_is_not_hidden_in_other() {
    // Only one small child: "Other (1 item)" would just rename it.
    let segs = ring_layout(&[990, 10], GAP, 0.02);
    assert_eq!(segs.iter().filter(|s| s.child.is_none()).count(), 0);
}

#[test]
fn hit_test_by_angle_and_radius() {
    let segs = ring_layout(&[1, 1, 1, 1], GAP, 0.02); // four quarters (minus gaps)
    let (inner, outer) = (50.0, 100.0);
    // dy grows downward (flipped view): 12 o'clock is up (negative dy).
    let at = |deg: f64, r: f64| {
        let a = deg.to_radians();
        (r * a.sin(), -r * a.cos())
    };
    let hit = |deg: f64, r: f64| {
        let (dx, dy) = at(deg, r);
        ring_hit(&segs, inner, outer, dx, dy)
    };
    assert_eq!(hit(10.0, 75.0), Some(0));
    assert_eq!(hit(100.0, 75.0), Some(1), "3 o'clock is the second quarter");
    assert_eq!(hit(190.0, 75.0), Some(2));
    assert_eq!(hit(280.0, 75.0), Some(3));
    assert_eq!(hit(10.0, 40.0), None, "the hole in the middle");
    assert_eq!(hit(10.0, 120.0), None, "outside the ring");
    // Boundaries: a segment owns its start, not its end; gaps belong to nobody.
    let s1 = segs[1].start;
    assert_eq!(hit(s1, 75.0), Some(1));
    assert_eq!(hit(s1 - GAP / 2.0, 75.0), None);
    assert_eq!(hit(segs[0].end - 1e-6, 75.0), Some(0));
    assert_eq!(hit(359.9, 75.0), None, "the gap before 12 o'clock");
}
