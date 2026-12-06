use app::model::{
    Appearance, InstallWay, Version, check_due, install_way, parse_release,
    BrowserState, LruCache, SidebarItem, SidebarModel, SidebarSection, ViewMode, WindowPrefs,
    nearest_existing_ancestor, AIRDROP_ENTRY, RECENTS_ENTRY, SidebarDrop, cloud_drives, cloud_titles,
    Hotkey, NewWindowAt, SidebarShow, scan_progress,
};
use fs_core::SortKey;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

#[test]
fn history_back_forward() {
    let mut s = BrowserState::new(p("/A"));
    s.navigate(p("/B"));
    s.navigate(p("/C"));
    assert!(s.can_back());
    assert!(!s.can_forward());
    assert_eq!(s.back(), Some(Path::new("/B")));
    assert_eq!(s.location, p("/B"));
    assert_eq!(s.back(), Some(Path::new("/A")));
    assert_eq!(s.back(), None);
    assert_eq!(s.location, p("/A"));
    assert_eq!(s.forward(), Some(Path::new("/B")));
    s.navigate(p("/D"));
    assert!(!s.can_forward());
    assert_eq!(s.forward(), None);
    assert_eq!(s.back(), Some(Path::new("/B")));
}

#[test]
fn navigate_to_same_place_is_noop() {
    let mut s = BrowserState::new(p("/A"));
    s.navigate(p("/A"));
    assert!(!s.can_back());
}

#[test]
fn enclosing_folder() {
    let s = BrowserState::new(p("/Users/me/Documents"));
    assert_eq!(s.enclosing(), Some(p("/Users/me")));
    assert_eq!(BrowserState::new(p("/")).enclosing(), None);
}

#[test]
fn nearest_existing_ancestor_deleted_dir() {
    let t = TempDir::new().unwrap();
    let x = t.path().join("x");
    fs::create_dir(&x).unwrap();
    let home = p("/home-fallback");
    assert_eq!(nearest_existing_ancestor(&x.join("y/z"), &home), x);
    assert_eq!(nearest_existing_ancestor(&x, &home), x);
}

#[test]
fn nearest_existing_ancestor_unmounted_volume() {
    let home = p("/home-fallback");
    assert_eq!(
        nearest_existing_ancestor(Path::new("/Volumes/NopeNotMounted/dir"), &home),
        home
    );
}

#[test]
fn sidebar_defaults() {
    let t = TempDir::new().unwrap();
    let home = t.path();
    let m = SidebarModel::default_for(home);
    let favs = &m
        .sections()
        .iter()
        .find(|(s, _)| *s == SidebarSection::Favorites)
        .unwrap()
        .1;
    let expect = vec![
        SidebarItem::AirDrop,
        SidebarItem::Recents,
        SidebarItem::Folder(p("/Applications")),
        SidebarItem::Folder(home.join("Desktop")),
        SidebarItem::Folder(home.join("Documents")),
        SidebarItem::Folder(home.join("Downloads")),
        SidebarItem::Folder(home.to_path_buf()),
    ];
    assert_eq!(favs, &expect);
    assert!(
        m.sections()
            .iter()
            .all(|(s, _)| *s != SidebarSection::ICloud)
    );

    let icloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
    fs::create_dir_all(&icloud).unwrap();
    let m = SidebarModel::default_for(home);
    let ic = &m
        .sections()
        .iter()
        .find(|(s, _)| *s == SidebarSection::ICloud)
        .unwrap()
        .1;
    assert_eq!(ic, &vec![SidebarItem::ICloudDrive(icloud)]);
    // Tags section lists the seven color tags.
    let tags = &m
        .sections()
        .iter()
        .find(|(s, _)| *s == SidebarSection::Tags)
        .unwrap()
        .1;
    assert_eq!(tags.len(), 7);
}

#[test]
fn sidebar_add_remove_favorite() {
    let t = TempDir::new().unwrap();
    let mut m = SidebarModel::default_for(t.path());
    m.add_favorite(p("/tmp/proj"), 2);
    let favs = m.favorites();
    assert_eq!(favs[2], SidebarItem::Folder(p("/tmp/proj")));
    assert_eq!(favs.len(), 8);
    m.remove_favorite(2);
    assert_eq!(m.favorites().len(), 7);
    // Adding an existing favorite doesn't duplicate it.
    m.add_favorite(p("/Applications"), 0);
    assert_eq!(m.favorites().len(), 7);
}

#[test]
fn sidebar_volumes() {
    let t = TempDir::new().unwrap();
    let mut m = SidebarModel::default_for(t.path());
    let vol = SidebarItem::Volume {
        path: p("/Volumes/X"),
        name: "X".into(),
        ejectable: true,
    };
    m.set_volumes(vec![vol.clone()]);
    let locs = &m
        .sections()
        .iter()
        .find(|(s, _)| *s == SidebarSection::Locations)
        .unwrap()
        .1;
    // Trash always closes the Locations section, like Finder.
    assert_eq!(locs, &vec![vol, SidebarItem::Trash]);
}

#[test]
fn lru_evicts_oldest() {
    let mut c = LruCache::new(2);
    c.put("a", 1);
    c.put("b", 2);
    assert_eq!(c.get(&"a"), Some(&1));
    c.put("c", 3);
    assert_eq!(c.get(&"b"), None);
    assert_eq!(c.get(&"a"), Some(&1));
    assert_eq!(c.get(&"c"), Some(&3));
    c.put("a", 10);
    assert_eq!(c.get(&"a"), Some(&10));
    assert_eq!(c.len(), 2);
}

#[test]
fn prefs_roundtrip_json() {
    let prefs = WindowPrefs {
        view: ViewMode::Gallery,
        show_hidden: true,
        sort_key: SortKey::Size,
        ascending: false,
        icon_size: 128,
    };
    let s = serde_json::to_string(&prefs).unwrap();
    assert_eq!(serde_json::from_str::<WindowPrefs>(&s).unwrap(), prefs);
    let d = WindowPrefs::default();
    assert_eq!(d.view, ViewMode::List);
    assert_eq!(d.icon_size, 64);
    assert!(!d.show_hidden);
}

#[test]
fn prefs_icon_size_clamped() {
    let mut prefs = WindowPrefs::default();
    prefs.set_icon_size(4);
    assert_eq!(prefs.icon_size, 16);
    prefs.set_icon_size(9999);
    assert_eq!(prefs.icon_size, 512);
}

#[test]
fn lru_byte_budget_evicts_by_size() {
    let mut c = LruCache::with_budget(100);
    c.put_sized("a", 1, 40);
    c.put_sized("b", 2, 40);
    assert_eq!(c.get(&"a"), Some(&1)); // a is now most recent
    c.put_sized("c", 3, 40); // 120 > 100 → evict least recent (b)
    assert_eq!(c.get(&"b"), None);
    assert_eq!(c.get(&"a"), Some(&1));
    assert_eq!(c.get(&"c"), Some(&3));
    c.put_sized("huge", 9, 500); // bigger than the budget: kept alone
    assert_eq!(c.len(), 1);
}

#[test]
fn id_map_is_stable_per_path() {
    use app::model::IdMap;
    let mut m = IdMap::default();
    let a1 = m.id_for(&p("/x/a"));
    let b = m.id_for(&p("/x/b"));
    assert_ne!(a1, b);
    assert_eq!(
        m.id_for(&p("/x/a")),
        a1,
        "same path keeps its id across reloads"
    );
    assert_ne!(m.id_for(&p("/y/a")), a1);
}

#[test]
fn sidebar_saved_searches_section() {
    use app::model::{SavedSearch, saved_searches_from_json, saved_searches_to_json};
    let mut m = SidebarModel::default_for(Path::new("/Users/me"));
    let s = SavedSearch {
        name: "Big PDFs".into(),
        text: "pdfs over 5 mb".into(),
        folder: None,
        include_system: false,
    };
    m.add_saved_search(s.clone());
    m.add_saved_search(
        SavedSearch {
            folder: Some(p("/Users/me/Documents")),
            ..s.clone()
        }
        .renamed("Docs PDFs"),
    );
    // The same name replaces the old entry.
    m.add_saved_search(SavedSearch {
        text: "pdfs over 10 mb".into(),
        ..s.clone()
    });
    let order: Vec<SidebarSection> = m.sections().iter().map(|(k, _)| *k).collect();
    let saved_at = order
        .iter()
        .position(|k| *k == SidebarSection::SavedSearches)
        .expect("section");
    let tags_at = order
        .iter()
        .position(|k| *k == SidebarSection::Tags)
        .unwrap();
    assert!(saved_at < tags_at, "{order:?}");
    let names: Vec<String> = m.saved_searches().iter().map(|s| s.name.clone()).collect();
    assert_eq!(names, ["Big PDFs", "Docs PDFs"]);
    assert_eq!(m.saved_searches()[0].text, "pdfs over 10 mb");
    let items = &m.sections()[saved_at].1;
    assert!(matches!(&items[0], SidebarItem::SavedSearch(x) if x.name == "Big PDFs"));
    let json = saved_searches_to_json(&m.saved_searches());
    assert_eq!(saved_searches_from_json(&json), m.saved_searches());
    assert!(saved_searches_from_json("not json").is_empty());
    m.remove_saved_search("Big PDFs");
    assert_eq!(m.saved_searches().len(), 1);
    m.set_saved_searches(saved_searches_from_json(&json));
    assert_eq!(m.saved_searches().len(), 2);
}

#[test]
fn sidebar_has_tools_section() {
    use app::model::ToolKind;
    let m = SidebarModel::default_for(Path::new("/Users/me"));
    let order: Vec<SidebarSection> = m.sections().iter().map(|(k, _)| *k).collect();
    let tools_at = order
        .iter()
        .position(|k| *k == SidebarSection::Tools)
        .expect("Tools section");
    let tags_at = order.iter().position(|k| *k == SidebarSection::Tags).unwrap();
    assert!(tools_at < tags_at, "{order:?}");
    let tools: Vec<ToolKind> = m.sections()[tools_at]
        .1
        .iter()
        .filter_map(|i| match i {
            SidebarItem::Tool(k) => Some(*k),
            _ => None,
        })
        .collect();
    assert_eq!(
        tools,
        [
            ToolKind::FreeUpSpace,
            ToolKind::LargeFiles,
            ToolKind::Duplicates,
            ToolKind::TidyDownloads
        ]
    );
    assert_eq!(ToolKind::FreeUpSpace.title(), "Free Up Space");
}

// ---- preview pane visibility and divider grab zones (owner feedback, M4) ----

use app::model::{divider_grab_rect, pane_wanted};

#[test]
fn pane_stays_collapsed_with_nothing_selected() {
    assert!(!pane_wanted(true, false, 0, false));
    assert!(!pane_wanted(true, false, 0, true), "deselecting closes an open pane");
}

#[test]
fn pane_opens_for_one_item_and_keeps_showing_a_grown_selection() {
    assert!(pane_wanted(true, false, 1, false));
    assert!(pane_wanted(true, false, 1, true));
    // Extending the selection keeps the open pane (it shows the count); ⌘A on its own doesn't pop it open.
    assert!(pane_wanted(true, false, 3, true));
    assert!(!pane_wanted(true, false, 3, false));
}

#[test]
fn pane_counts_files_only_so_folders_never_open_it() {
    // `files` excludes folders: a lone folder (0 files) keeps it closed and closes an open one.
    assert!(!pane_wanted(true, false, 0, false), "a selected folder doesn't open the pane");
    assert!(!pane_wanted(true, false, 0, true), "selecting only folders closes it");
}

#[test]
fn pane_feature_off_or_gallery_never_shows_it() {
    assert!(!pane_wanted(false, false, 1, false));
    assert!(!pane_wanted(false, false, 1, true));
    assert!(!pane_wanted(true, true, 1, false));
    assert!(!pane_wanted(true, true, 1, true));
}

#[test]
fn thin_vertical_divider_gets_an_eight_point_grab_zone() {
    // A 1 pt line at x = 200 in a vertical split (side-by-side panes).
    let (x, y, w, h) = divider_grab_rect((200.0, 0.0, 1.0, 500.0), true, 8.0);
    assert!((w - 8.0).abs() < 1e-9, "width {w}");
    assert!((x + w / 2.0 - 200.5).abs() < 1e-9, "centred on the line");
    assert_eq!((y, h), (0.0, 500.0));
}

#[test]
fn wide_divider_is_left_alone_and_horizontal_split_grows_height() {
    assert_eq!(divider_grab_rect((10.0, 0.0, 9.0, 50.0), true, 8.0), (10.0, 0.0, 9.0, 50.0));
    let (x, y, w, h) = divider_grab_rect((0.0, 100.0, 300.0, 1.0), false, 8.0);
    assert_eq!((x, w), (0.0, 300.0));
    assert!((h - 8.0).abs() < 1e-9 && (y + h / 2.0 - 100.5).abs() < 1e-9);
}

use app::model::PaneMotion;

#[test]
fn a_stale_animation_end_does_not_unblock_width_saving() {
    // Close starts, open starts within 0.15 s, then the close's completion fires first.
    let mut m = PaneMotion::default();
    let close = m.begin();
    let open = m.begin();
    m.end(close);
    assert!(m.moving(), "the open is still running: its interim widths must not be saved");
    m.end(open);
    assert!(!m.moving());
}

#[test]
fn pane_motion_ends_normally() {
    let mut m = PaneMotion::default();
    assert!(!m.moving());
    let g = m.begin();
    assert!(m.moving());
    m.end(g);
    assert!(!m.moving());
    m.end(g); // a repeated end is harmless
    assert!(!m.moving());
}

fn titles(m: &SidebarModel, s: SidebarSection) -> Vec<SidebarItem> {
    m.section(s).to_vec()
}

#[test]
fn favorites_reorder_by_gap_like_a_drop() {
    let t = TempDir::new().unwrap();
    let home = t.path();
    let mut m = SidebarModel::default_for(home);
    // Drag Documents (index 4) to the top (gap 0).
    assert!(m.move_favorite(4, 0));
    assert_eq!(m.favorites()[0], SidebarItem::Folder(home.join("Documents")));
    assert_eq!(m.favorites()[1], SidebarItem::AirDrop);
    // Drag AirDrop (now 1) to the end: gap = len counts the list before the move.
    let n = m.favorites().len();
    assert!(m.move_favorite(1, n));
    assert_eq!(m.favorites()[n - 1], SidebarItem::AirDrop);
    // Dropping a row into the gap just above or below itself changes nothing.
    assert!(!m.move_favorite(2, 2));
    assert!(!m.move_favorite(2, 3));
    assert!(!m.move_favorite(99, 0));
    assert!(!m.move_favorite(0, 99));
    assert_eq!(m.favorites().len(), 7);
}

#[test]
fn favorites_order_round_trips_and_old_lists_still_load() {
    let t = TempDir::new().unwrap();
    let mut m = SidebarModel::default_for(t.path());
    m.move_favorite(0, 7); // AirDrop last
    m.move_favorite(0, 3); // Recents after two folders
    let saved = m.favorite_entries();
    assert_eq!(saved.last().map(String::as_str), Some(AIRDROP_ENTRY));
    let mut m2 = SidebarModel::default_for(t.path());
    m2.set_favorite_entries(&saved);
    assert_eq!(m2.favorites(), m.favorites());
    // A list saved before reordering existed: folders only → AirDrop, Recents, then folders.
    let mut old = SidebarModel::default_for(t.path());
    old.set_favorite_entries(&["/A".into(), "/B".into(), "/A".into()]);
    assert_eq!(
        old.favorites(),
        &[SidebarItem::AirDrop, SidebarItem::Recents, SidebarItem::Folder(p("/A")), SidebarItem::Folder(p("/B"))]
    );
    old.set_favorite_entries(&["/A".into(), RECENTS_ENTRY.into()]);
    assert_eq!(old.favorites(), &[SidebarItem::AirDrop, SidebarItem::Folder(p("/A")), SidebarItem::Recents]);
}

#[test]
fn cloud_storage_folders_get_finder_style_names() {
    let n = |v: &[&str]| cloud_titles(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(
        n(&["OneDrive-Personal", "GoogleDrive-me@example.com", "Dropbox", "Box-Box"]),
        vec![
            ("Box-Box".into(), "Box".into()),
            ("Dropbox".into(), "Dropbox".into()),
            ("GoogleDrive-me@example.com".into(), "Google Drive".into()),
            ("OneDrive-Personal".into(), "OneDrive".into()),
        ]
    );
    // Two accounts of one provider are told apart; a OneDrive work account is always named.
    assert_eq!(
        n(&["GoogleDrive-a@x.com", "GoogleDrive-b@y.com", "OneDrive-Contoso"]),
        vec![
            ("GoogleDrive-a@x.com".into(), "Google Drive – a@x.com".into()),
            ("GoogleDrive-b@y.com".into(), "Google Drive – b@y.com".into()),
            ("OneDrive-Contoso".into(), "OneDrive – Contoso".into()),
        ]
    );
}

#[test]
fn cloud_drives_list_provider_folders_in_locations() {
    let t = TempDir::new().unwrap();
    let home = t.path();
    let cs = home.join("Library/CloudStorage");
    for d in ["GoogleDrive-me@example.com", "OneDrive-Personal", ".hidden"] {
        fs::create_dir_all(cs.join(d)).unwrap();
    }
    fs::write(cs.join("stray-file"), "x").unwrap();
    let clouds = cloud_drives(&cs);
    assert_eq!(
        clouds,
        vec![
            SidebarItem::Cloud { path: cs.join("GoogleDrive-me@example.com"), name: "Google Drive".into() },
            SidebarItem::Cloud { path: cs.join("OneDrive-Personal"), name: "OneDrive".into() },
        ]
    );
    let mut m = SidebarModel::default_for(home);
    let vol = SidebarItem::Volume { path: p("/Volumes/X"), name: "X".into(), ejectable: true };
    m.set_volumes(vec![vol.clone()]);
    // Locations: volumes, cloud drives, the user's folders, then Trash.
    assert!(m.add_location(p("/Users/me/Work"), 0));
    let mut want = vec![vol];
    want.extend(clouds);
    want.push(SidebarItem::Folder(p("/Users/me/Work")));
    want.push(SidebarItem::Trash);
    assert_eq!(titles(&m, SidebarSection::Locations), want);
    // Folders Locations already shows aren't added twice.
    assert!(!m.add_location(cs.join("OneDrive-Personal"), 0));
    assert!(!m.add_location(p("/Volumes/X"), 0));
    assert!(!m.add_location(p("/Users/me/Work"), 0));
}

#[test]
fn drops_between_rows_reorder_or_add() {
    let t = TempDir::new().unwrap();
    let home = t.path();
    let icloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
    fs::create_dir_all(&icloud).unwrap();
    let mut m = SidebarModel::default_for(home);
    m.set_volumes(vec![SidebarItem::Volume { path: p("/"), name: "Macintosh HD".into(), ejectable: false }]);
    use SidebarSection::{Favorites, ICloud, Locations, Tags};
    // Within Favorites → move.
    assert_eq!(
        m.plan_row_drop((Favorites, 5), Favorites, 2),
        Some((SidebarDrop::MoveFavorite { from: 5, to: 2 }, 2))
    );
    // iCloud Drive into Locations → added among the user's rows (after the volume), not above it.
    let (d, gap) = m.plan_row_drop((ICloud, 0), Locations, 0).unwrap();
    assert_eq!((d.clone(), gap), (SidebarDrop::AddLocation { path: icloud.clone(), at: 0 }, 1));
    assert!(m.apply_drop(d));
    assert_eq!(m.section(Locations)[1], SidebarItem::Folder(icloud.clone()));
    // Again: already there → refused.
    assert_eq!(m.plan_row_drop((ICloud, 0), Locations, 1), None);
    // A favorite folder into Locations, below iCloud Drive; then reorder the two.
    let docs = home.join("Documents");
    let (d, _) = m.plan_row_drop((Favorites, 4), Locations, 9).unwrap();
    assert_eq!(d, SidebarDrop::AddLocation { path: docs.clone(), at: 1 });
    m.apply_drop(d);
    let (d, gap) = m.plan_row_drop((Locations, 2), Locations, 1).unwrap();
    assert_eq!((d.clone(), gap), (SidebarDrop::MoveLocation { from: 1, to: 0 }, 1));
    m.apply_drop(d);
    assert_eq!(m.user_locations(), &[docs.clone(), icloud.clone()]);
    // Volumes and the Trash can't be reordered; AirDrop can't go to Locations; Tags take nothing.
    assert_eq!(m.plan_row_drop((Locations, 0), Locations, 3), None);
    assert_eq!(m.plan_row_drop((Locations, 3), Locations, 1), None);
    assert_eq!(m.plan_row_drop((Favorites, 0), Locations, 1), None);
    assert_eq!(m.plan_row_drop((Favorites, 4), Tags, 0), None);
    // A Locations folder into Favorites → added there (Documents is already a favorite).
    assert_eq!(m.plan_row_drop((Locations, 1), Favorites, 0), None);
    assert_eq!(
        m.plan_row_drop((Locations, 2), Favorites, 0),
        Some((SidebarDrop::AddFavorite { path: icloud.clone(), at: 0 }, 0))
    );
    // Removing a user location leaves volumes and Trash.
    assert!(m.remove_location(&docs));
    assert!(m.remove_location(&icloud));
    assert_eq!(m.section(Locations).len(), 2);
}

#[test]
fn versions_parse_and_compare() {
    assert_eq!(Version::parse("v0.1.2"), Some(Version(0, 1, 2)));
    assert_eq!(Version::parse("0.2"), Some(Version(0, 2, 0)));
    assert_eq!(Version::parse(" 1.10.0\n"), Some(Version(1, 10, 0)));
    assert_eq!(Version::parse("latest"), None);
    assert!(Version(0, 1, 10) > Version(0, 1, 9));
    assert!(Version(0, 2, 0) > Version(0, 1, 99));
    assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
}

fn release_json(tag: &str, asset: &str, url: &str, digest: Option<&str>, body: &str) -> String {
    let mut a = serde_json::json!({"name": asset, "browser_download_url": url});
    if let Some(d) = digest {
        a["digest"] = d.into();
    }
    serde_json::json!({"tag_name": tag, "body": body, "draft": false, "prerelease": false,
        "assets": [{"name": "Ferrite-x.zip", "browser_download_url": "https://e/x.zip"}, a]})
    .to_string()
}

#[test]
fn releases_need_the_dmg_an_https_link_and_a_checksum() {
    let sha = "9dd3a67b15fede968072949ec7c0aaea3158e19cbc8e4557e5ea91319bbd6fa7";
    let url = "https://github.com/x/releases/download/v0.1.2/Ferrite-0.1.2.dmg";
    let r = parse_release(&release_json("v0.1.2", "Ferrite-0.1.2.dmg", url, Some(&format!("sha256:{sha}")), "notes"), false).unwrap();
    assert_eq!((r.version, r.dmg_url.as_str(), r.dmg_sha256.as_str(), r.notes.as_str()), (Version(0, 1, 2), url, sha, "notes"));
    // No digest: the checksum line in the notes is used.
    let body = format!("SHA-256:\n- `Ferrite-0.1.2.dmg`: `{}`\n- `Ferrite-0.1.2.zip`: `{}`", sha.to_uppercase(), "a".repeat(64));
    let r = parse_release(&release_json("v0.1.2", "Ferrite-0.1.2.dmg", url, None, &body), false).unwrap();
    assert_eq!(r.dmg_sha256, sha);
    // Refused: no checksum, a DMG for another version, plain http, file: outside tests.
    assert!(parse_release(&release_json("v0.1.2", "Ferrite-0.1.2.dmg", url, None, "none"), false).is_err());
    assert!(parse_release(&release_json("v0.1.2", "Ferrite-0.1.1.dmg", url, Some(&format!("sha256:{sha}")), ""), false).is_err());
    let http = url.replace("https", "http");
    assert!(parse_release(&release_json("v0.1.2", "Ferrite-0.1.2.dmg", &http, Some(&format!("sha256:{sha}")), ""), false).is_err());
    let file = "file:///tmp/Ferrite-0.1.2.dmg";
    assert!(parse_release(&release_json("v0.1.2", "Ferrite-0.1.2.dmg", file, Some(&format!("sha256:{sha}")), ""), false).is_err());
    assert!(parse_release(&release_json("v0.1.2", "Ferrite-0.1.2.dmg", file, Some(&format!("sha256:{sha}")), ""), true).is_ok());
    assert!(parse_release("<html>rate limited</html>", false).is_err());
    let draft = release_json("v0.1.2", "Ferrite-0.1.2.dmg", url, Some(&format!("sha256:{sha}")), "").replace("\"draft\":false", "\"draft\":true");
    assert!(parse_release(&draft, false).is_err());
}

#[test]
fn install_way_depends_on_where_ferrite_is() {
    let app = Path::new("/Applications/Ferrite.app");
    assert_eq!(install_way(app, false, true), InstallWay::Replace);
    assert_eq!(install_way(Path::new("/Users/me/Applications/Ferrite.app"), false, true), InstallWay::Replace);
    assert_eq!(install_way(app, true, true), InstallWay::Homebrew);
    assert!(matches!(install_way(app, false, false), InstallWay::OpenDmg(_)));
    assert!(matches!(install_way(Path::new("/Users/me/Projects/Ferrite/target/Ferrite.app"), false, true), InstallWay::OpenDmg(_)));
    assert!(matches!(install_way(Path::new("/usr/local/bin/ferrite"), false, true), InstallWay::OpenDmg(_)));
}

#[test]
fn daily_check_and_appearance_keys() {
    assert!(check_due(0, 1_000));
    assert!(!check_due(1_000, 1_000 + 3600));
    assert!(check_due(1_000, 1_000 + 24 * 3600));
    assert!(check_due(1_000_000, 10)); // clock went back
    for a in Appearance::ALL {
        assert_eq!(Appearance::from_key(a.key()), a);
    }
    assert_eq!(Appearance::from_key("purple"), Appearance::Auto);
}


// ---------- Settings: new windows, shortcut, sidebar items, scan progress ----------

#[test]
fn new_windows_open_where_settings_say_falling_back_to_home() {
    let t = TempDir::new().unwrap();
    let home = t.path();
    fs::create_dir(home.join("Desktop")).unwrap();
    assert_eq!(NewWindowAt::Home.folder(home, None), home);
    assert_eq!(NewWindowAt::Desktop.folder(home, None), home.join("Desktop"));
    // No Documents folder: Home.
    assert_eq!(NewWindowAt::Documents.folder(home, None), home);
    let last = home.join("Desktop");
    assert_eq!(NewWindowAt::Last.folder(home, Some(&last)), last);
    assert_eq!(NewWindowAt::Last.folder(home, None), home);
    assert_eq!(NewWindowAt::Last.folder(home, Some(&home.join("gone"))), home);
    for w in NewWindowAt::ALL {
        assert_eq!(NewWindowAt::from_key(w.key()), w);
    }
    assert_eq!(NewWindowAt::from_key("nonsense"), NewWindowAt::Home);
}

#[test]
fn shortcut_choices_round_trip_and_default_to_option_space() {
    assert_eq!(Hotkey::from_key("").title, "⌥Space");
    assert_eq!(Hotkey::from_key("off").combo, None);
    for h in Hotkey::ALL {
        assert_eq!(Hotkey::from_key(h.key), h);
    }
    assert_eq!(Hotkey::from_key("option-space").combo, Some((49, 1 << 11)));
}

#[test]
fn sidebar_items_saved_as_the_hidden_ones() {
    let mut s = SidebarShow::default();
    assert!(s.hidden_keys().is_empty());
    s.set("recents", false);
    s.set("tags", false);
    assert_eq!(s.hidden_keys(), vec!["recents", "tags"]);
    let back = SidebarShow::from_hidden(&["recents".into(), "tags".into(), "unknown".into()]);
    assert_eq!(back, s);
}

#[test]
fn hiding_sidebar_items_keeps_reordering_right() {
    let t = TempDir::new().unwrap();
    let home = t.path();
    let mut m = SidebarModel::default_for(home);
    let show = SidebarShow { recents: false, trash: false, tags: false, ..Default::default() };
    m.set_show(show);
    assert!(!m.favorites().contains(&SidebarItem::Recents));
    assert!(!m.section(SidebarSection::Locations).contains(&SidebarItem::Trash));
    assert!(!m.section_shown(SidebarSection::Tags));
    assert!(m.section_shown(SidebarSection::Favorites));
    // Shown: AirDrop, Applications, Desktop, Documents, Downloads, Home. Move Home (5) to the top.
    assert!(m.move_favorite(5, 0));
    assert_eq!(m.favorites()[0], SidebarItem::Folder(home.to_path_buf()));
    // Recents keeps its place in the saved order, and comes back there.
    let entries = m.favorite_entries();
    assert!(entries.contains(&RECENTS_ENTRY.to_string()), "{entries:?}");
    m.set_show(SidebarShow::default());
    assert_eq!(m.favorites()[0], SidebarItem::Folder(home.to_path_buf()));
    assert!(m.favorites().contains(&SidebarItem::Recents));
    assert_eq!(m.section(SidebarSection::Locations).last(), Some(&SidebarItem::Trash));
    // Removing a shown row while others are hidden removes that row.
    m.set_show(show);
    let before = m.favorites().to_vec();
    m.remove_favorite(1);
    assert_eq!(m.favorites().len(), before.len() - 1);
    assert!(!m.favorites().contains(&before[1]));
}

#[test]
fn hidden_cloud_drives_move_the_users_locations_up() {
    let t = TempDir::new().unwrap();
    let cs = t.path().join("Library/CloudStorage");
    fs::create_dir_all(cs.join("OneDrive-Personal")).unwrap();
    let mut m = SidebarModel::default_for(t.path());
    m.set_clouds(cloud_drives(&cs));
    let start = m.user_locations_start();
    let show = SidebarShow { cloud_drives: false, ..Default::default() };
    m.set_show(show);
    assert_eq!(m.user_locations_start(), start - 1);
    assert!(m.section(SidebarSection::Locations).iter().all(|i| !matches!(i, SidebarItem::Cloud { .. })));
}

#[test]
fn scan_progress_text() {
    let (f, text) = scan_progress(1_000, None, 30.0);
    assert_eq!(f, None);
    assert_eq!(text, "Indexing… 1,000 items");
    let (f, text) = scan_progress(2_500_000, Some(10_000_000), 5.0);
    assert_eq!(f, Some(0.25));
    assert_eq!(text, "Indexing your disk: 25% scanned, about 7.5 million items left");
    // A time estimate once it has run a while: 2.5M in 60 s, 7.5M left → 3 min.
    let (_, text) = scan_progress(2_500_000, Some(10_000_000), 60.0);
    assert!(text.ends_with("(about 3 min left)"), "{text}");
    // Past the estimate: stays at 99% with nothing "left".
    let (f, text) = scan_progress(12_000_000, Some(10_000_000), 60.0);
    assert_eq!(f, Some(0.99));
    assert_eq!(text, "Indexing your disk: 99% scanned");
    let (_, text) = scan_progress(10_000, Some(260_000), 1.0);
    assert!(text.contains("about 250,000 items left"), "{text}");
}
