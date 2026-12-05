use disktools::{Checklist, Group, GroupState, Item};
use std::path::PathBuf;

fn item(name: &str, bytes: u64, checked: bool) -> Item {
    Item {
        path: PathBuf::from(format!("/t/{name}")),
        name: name.into(),
        bytes,
        checked,
        ..Default::default()
    }
}

fn dupes() -> Checklist {
    Checklist {
        groups: vec![
            Group {
                title: "dup".into(),
                keep_one: true,
                items: vec![item("a", 10, false), item("b", 10, true), item("c", 10, true)],
                ..Default::default()
            },
            Group {
                title: "plain".into(),
                items: vec![item("x", 5, true), item("y", 7, false)],
                ..Default::default()
            },
        ],
    }
}

#[test]
fn keep_one_copy_enforced() {
    let mut c = dupes();
    assert!(!c.toggle(0, 0), "checking the last kept copy is refused");
    assert!(!c.groups[0].items[0].checked);
    assert!(c.toggle(0, 1), "unchecking is fine");
    assert!(c.toggle(0, 0), "now another copy is kept, so a can be checked");
    assert!(!c.toggle(0, 2) || !c.groups[0].items.iter().all(|i| i.checked));
    // Select all never checks every copy of a keep-one group.
    c.set_all(true);
    assert!(c.groups[0].items.iter().any(|i| !i.checked));
    assert!(c.groups[1].items.iter().all(|i| i.checked));
    c.set_group(0, true);
    assert_eq!(c.groups[0].items.iter().filter(|i| !i.checked).count(), 1);
}

#[test]
fn group_state_and_totals() {
    let mut c = dupes();
    // Every copy but the kept one is ticked: the group counts as fully on.
    assert_eq!(c.group_state(0), GroupState::On);
    assert_eq!(c.group_state(1), GroupState::Mixed);
    assert_eq!(c.checked_bytes(), 25);
    assert_eq!(c.total_bytes(), 42);
    c.set_group(1, false);
    assert_eq!(c.group_state(1), GroupState::Off);
    assert_eq!(c.checked().len(), 2);
    c.set_group(1, true);
    assert_eq!(c.group_state(1), GroupState::On);
    c.set_all(false);
    assert_eq!(c.checked_bytes(), 0);
}

#[test]
fn remove_paths_prunes_groups() {
    let mut c = dupes();
    c.remove_paths(&[PathBuf::from("/t/b"), PathBuf::from("/t/c")]);
    assert_eq!(c.groups.len(), 1, "a duplicate group with one copy left is gone");
    assert_eq!(c.groups[0].title, "plain");
    c.remove_paths(&[PathBuf::from("/t/x"), PathBuf::from("/t/y")]);
    assert!(c.groups.is_empty());
}

fn with_view_only() -> Checklist {
    Checklist {
        groups: vec![
            Group {
                title: "caches".into(),
                items: vec![item("x", 5, true)],
                ..Default::default()
            },
            Group {
                title: "big".into(),
                view_only: true,
                items: vec![item("docker", 100, false), item("archives", 50, false)],
                ..Default::default()
            },
        ],
    }
}

#[test]
fn view_only_group_can_never_be_ticked_or_trashed() {
    let mut l = with_view_only();
    assert!(!l.toggle(1, 0), "toggling a view-only item is refused");
    l.set_group(1, true);
    l.set_all(true);
    assert!(l.groups[1].items.iter().all(|i| !i.checked));
    assert_eq!(l.group_state(1), GroupState::Off);
    // Even if a tick slips in, nothing from the group is handed to the Trash.
    l.groups[1].items[0].checked = true;
    let names: Vec<&str> = l.checked().iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["x"]);
    assert_eq!(l.checked_bytes(), 5);
    // "Can be freed" counts only what can be acted on; the group still shows its size.
    assert_eq!(l.total_bytes(), 5);
    assert_eq!(l.group_bytes(1), 150);
}

#[test]
fn carry_ticks_keeps_the_users_ticks_and_unticks() {
    // The quick look: the user unticked x (ticked by default) and ticked y.
    let old = Checklist {
        groups: vec![Group {
            title: "caches".into(),
            items: vec![item("x", 5, false), item("y", 7, true)],
            ..Default::default()
        }],
    };
    // The full list: x and y come back with their default ticks, z is new.
    let mut new = Checklist {
        groups: vec![Group {
            title: "caches".into(),
            items: vec![item("x", 5, true), item("y", 7, false), item("z", 9, true)],
            ..Default::default()
        }],
    };
    new.carry_ticks(&old);
    let state: Vec<(&str, bool)> = new.groups[0].items.iter().map(|i| (i.name.as_str(), i.checked)).collect();
    assert_eq!(state, [("x", false), ("y", true), ("z", true)]);
}

#[test]
fn carry_ticks_respects_keep_one_and_view_only() {
    let mut old = dupes();
    old.set_all(false);
    for it in &mut old.groups[0].items {
        it.checked = true; // impossible through toggle; carry must not copy it into keep-one
    }
    let mut new = dupes();
    new.carry_ticks(&old);
    assert_eq!(new.groups[0].items.iter().filter(|i| !i.checked).count(), 1);
    assert!(!new.groups[1].items[0].checked, "plain x carried as unticked");

    let mut v = with_view_only();
    let mut ticked = with_view_only();
    ticked.groups[1].items[0].checked = true;
    v.carry_ticks(&ticked);
    assert!(!v.groups[1].items[0].checked);
}

#[test]
fn view_only_paths_are_known() {
    let l = with_view_only();
    assert!(l.is_view_only(std::path::Path::new("/t/docker")));
    assert!(!l.is_view_only(std::path::Path::new("/t/x")));
    assert!(!l.is_view_only(std::path::Path::new("/t/elsewhere")));
}
