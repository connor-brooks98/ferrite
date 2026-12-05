# Ferrite Milestone 1 — Browser Core Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A signed, launchable Ferrite.app that browses the file system like Finder. It has a
sidebar; icon, list and gallery views; a hidden-files toggle; multiple windows with drag and drop;
file operations with undo; Quick Look; tags; Compress; AirDrop/Services; and Get Info editing.

**Architecture:** A Cargo workspace. `fs-core` holds every file-system rule as plain, testable
Rust with no AppKit. `app` is a lib + bin: `app::model` holds pure UI state (tested), and
`app::ui` wraps AppKit through objc2 and only translates between AppKit and `model`/`fs-core`.
Directory listing and file operations run off the main thread and post results back on the
main queue through `dispatch2`.

**Tech Stack:** Rust stable 1.100 (rustup), objc2 0.6.5, objc2-foundation / objc2-app-kit /
objc2-quick-look-ui / objc2-uniform-type-identifiers / objc2-core-services 0.3.2, block2 0.6.2,
dispatch2 0.3.1, fsevent-sys 5.2.0, libc, plist, thiserror 2, tempfile 3 (dev), cargo-nextest,
cargo-bundle.

**Spec:** `docs/superpowers/specs/2026-11-30-ferrite-design.md` (§5.1, §5.6, §5.8, goals 1–3, 7, 8)

**Not in this milestone:**
- Recents and folder sizes need the index, so they come in M2.
- Empty Trash belongs to M3.
- Connect to Server belongs to M4.
- In M1 the sidebar shows a disabled "Recents" item and the Size column shows "--" for folders.

## Global Constraints

- Minimum OS: macOS 15 (`LSMinimumSystemVersion` = `15.0`). Universal binary (aarch64 + x86_64) in the bundle script.
- Bundle ID: `com.ferrite.Ferrite`. App name: `Ferrite`.
- Every dev build is signed with the login-keychain identity matching `"Apple Development"` (never ad-hoc), so Full Disk Access survives rebuilds.
- `fs-core` and `app::model` must not depend on `objc2-app-kit`.
- Never silently overwrite. Every name collision goes through `ConflictChoice` (Keep Both / Replace / Skip). Keep Both appends `" 2"`, `" 3"`… before the extension, as Finder does.
- Cleanup and Delete always go to Trash through `NSFileManager trashItemAtURL:resultingItemURL:error:` (so "Put Back" works). M1 has no permanent delete.
- Cloud-only ("dataless", `st_flags & SF_DATALESS` = `0x40000000`) files: never read contents automatically. No thumbnails (generic icon plus cloud badge). Quick Look only on an explicit Space or Open.
- Keyboard shortcuts match Finder:
  - ⌘1/⌘2/⌘3 for icon/list/gallery
  - ⇧⌘. hidden files, ⌘N new window, ⇧⌘N new folder
  - ⌘[ / ⌘] back/forward, ⌘↑ enclosing folder, ⌘↓ / ⌘O open
  - ⌘⌫ move to Trash, ⌘D duplicate, ⌘I Get Info, Space Quick Look
  - Return rename, ⌘Z undo, ⌥⌘C copy path
- Drop semantics: same volume → move, different volume → copy, ⌥ → copy, ⌘ → move, ⌥⌘ → symlink.
- Idle footprint (one window, normal folder, 60 s after launch, `footprint -p Ferrite`) ≤ 100 MB.
- Listing a 100,000-entry folder in `fs-core` takes < 400 ms in a release build, and listing never runs on the main thread.

## Review Focus

1. **A dropped or pasted item whose name already exists at the destination** must give a conflict prompt, never an overwrite. Covered by Task 3 `copy_conflict_keep_both_appends_2` and `move_conflict_skip_leaves_both`.
2. **Moving a folder into itself or one of its descendants** must be refused with a clear error, as Finder does. Covered by Task 3 `refuses_move_into_descendant`.
3. **A folder that can't be read** (permission denied, e.g. `~/Library/Mail` without Full Disk Access) must show an empty view with "You don't have permission to see this folder's contents", not crash or hang. Covered by Task 1 `list_dir_permission_denied_is_error_kind` and the Task 8 manual check.
4. **The open folder is deleted, renamed away, or its volume is ejected** → the window moves to the nearest existing ancestor (or Home). Covered by Task 2 `nearest_existing_ancestor_*` and Task 12.
5. **Names with Unicode (NFD vs NFC, emoji), leading dots, a `:` in the name, and 255-byte names** must list, sort, rename and round-trip correctly. Covered by Task 1 `lists_unicode_and_odd_names` and Task 3 `rename_validates_names`.

---

## File Structure

```
Ferrite/
  Cargo.toml                      workspace
  rust-toolchain.toml             channel = "stable", targets aarch64/x86_64-apple-darwin
  scripts/bundle.sh               build universal, cargo-bundle, codesign "Apple Development"
  resources/AppIcon.icns          icon (Task 16)
  resources/icon/                 icon sources (SVG / .icon)
  crates/fs-core/src/
    lib.rs        re-exports, FsError
    bulk.rs       getattrlistbulk directory reader (reused by M2 scanner)
    entry.rs      Entry, EntryFlags, from bulk records
    kind.rs       Kind classification from extension / dir flags
    listing.rs    list_dir, ListOptions, sort_entries, SortKey
    names.rs      unique_name, validate_name, untitled_folder_name
    ops.rs        DropOp, plan_drop, copy_item, move_item, link_item, ConflictChoice
    trash.rs      trash_item (NSFileManager via objc2-foundation)
    undo.rs       UndoRecord, UndoLog
    tags.rs       Tag, TagColor, read_tags, write_tags
    archive.rs    compress, expand (ditto)
    info.rs       set_permissions, set_hidden_extension, set_comment
  crates/fs-core/tests/           integration tests per module
  crates/app/src/
    lib.rs        pub mod model; pub mod ui;
    main.rs       fn main() { app::ui::run() }
    model/
      browser.rs  BrowserState (location, history, view mode, hidden, sort)
      sidebar.rs  SidebarModel, SidebarSection, SidebarItem
      lru.rs      LruCache<K,V> for thumbnails/icons
      prefs.rs    WindowPrefs (serde), defaults
    ui/
      mod.rs           run(): NSApplication + delegate
      app_delegate.rs  FerriteAppDelegate (windows list, reopen, menu actions)
      menu.rs          build_main_menu()
      window.rs        BrowserWindowController (owns BrowserState, split view, swaps views)
      toolbar.rs       NSToolbar delegate: back/fwd, view switcher, hidden toggle, action, search placeholder
      sidebar.rs       NSOutlineView source list bound to SidebarModel
      list_view.rs     NSOutlineView list mode
      icon_view.rs     NSCollectionView icon mode
      gallery_view.rs  preview + filmstrip
      cell_render.rs   shared: icon lookup, tag dots, cloud badge
      thumbnails.rs    QLThumbnailGenerator + LruCache
      pathbar.rs       NSPathControl + status text
      dragdrop.rs      pasteboard write/read, drop validation, spring-loading
      ops_queue.rs     background file ops, progress window, conflict sheet
      context_menu.rs  item/background menus, Open With, Share, Services, Tags, Compress
      quicklook.rs     QLPreviewPanel data source/delegate
      get_info.rs      Get Info window
      watcher.rs       FSEvents stream for the shown folder
```

---

### Task 1: Workspace, bulk directory reader, Entry, listing

**Files:**
- Create: `Cargo.toml`, `rust-toolchain.toml`, `.gitignore`, `crates/fs-core/Cargo.toml`, `crates/fs-core/src/{lib,bulk,entry,kind,listing}.rs`
- Test: `crates/fs-core/tests/listing.rs`

**Interfaces:**
- Produces:
  - `pub struct Entry { pub path: PathBuf, pub name: String, pub kind: Kind, pub flags: EntryFlags, pub size: u64, pub alloc_size: u64, pub modified: SystemTime, pub created: SystemTime, pub added: Option<SystemTime>, pub dev: u64, pub inode: u64 }`
  - `bitflags`-style `pub struct EntryFlags(u32)` with `DIR, PACKAGE, SYMLINK, HIDDEN /*UF_HIDDEN*/, DOTFILE, DATALESS, ALIAS`, plus `is_dir()`, `is_package()`, `is_hidden()` (DOTFILE or HIDDEN) and `is_dataless()`
  - `pub enum Kind { Folder, Application, Package, Image, Video, Audio, Pdf, Document, Text, Code, Archive, Installer, Other }` with `pub fn kind_for(name: &str, flags: EntryFlags) -> Kind`
  - `pub fn read_dir_bulk(dir: &Path) -> Result<Vec<Entry>, FsError>`, which uses `getattrlistbulk` with `ATTR_CMN_NAME | OBJTYPE | FLAGS | DEVID | FILEID | CRTIME | MODTIME | ADDEDTIME` and `ATTR_FILE_DATALENGTH | ALLOCSIZE`
  - `pub struct ListOptions { pub show_hidden: bool }`
  - `pub fn list_dir(dir: &Path, opts: &ListOptions) -> Result<Vec<Entry>, FsError>`
  - `pub enum FsError { PermissionDenied(PathBuf), NotFound(PathBuf), Conflict(PathBuf), IntoItself, InvalidName(String), Io(std::io::Error) }`

- [ ] **Step 1: Create the workspace.** Set up `git init` and members `crates/fs-core`, `crates/app`. Leave `app` as an empty lib stub for now. Add `rust-toolchain.toml` with both Apple targets and `resolver = "3"`. Run `cargo nextest run` and expect "0 tests run".
- [ ] **Step 2: Write failing tests** in `tests/listing.rs`, each using a `tempfile::TempDir`:
  - `lists_files_and_dirs`: create `a.txt` (5 bytes) and dir `b/`. Assert 2 entries: `a.txt` with size 5 and `Kind::Text`; `b` with `is_dir()` and `Kind::Folder`.
  - `hides_dotfiles_unless_show_hidden`: with `.secret`, `show_hidden:false` gives 0 entries and `true` gives 1 entry with `is_hidden()`.
  - `hides_uf_hidden_flag`: create `x`, run `chflags hidden x`, then assert the same as the test above.
  - `flags_symlink_and_package`: `ln -s a.txt link` is SYMLINK; dir `Foo.app/` is PACKAGE with `Kind::Application`.
  - `lists_unicode_and_odd_names`: create `café.txt` (NFC), `é` (NFD), `🚀.md`, a name containing `:` and a 255-byte name. All 5 are listed, and each `name` round-trips: `entry.path.exists()`.
  - `list_dir_permission_denied_is_error_kind`: dir with mode `000` gives `Err(FsError::PermissionDenied(_))`.
  - `added_time_present`: a freshly created file has `added.is_some()`.
  - `kind_table`: `kind_for` maps pdf→Pdf, png/heic→Image, mov/mp4→Video, mp3/m4a→Audio, zip/tar.gz→Archive, dmg/pkg→Installer, rs/py→Code, docx/pages→Document, ABC→Other.
- [ ] **Step 3:** Run `cargo nextest run -p fs-core`. Expected: FAIL (unresolved items).
- [ ] **Step 4: Implement** `read_dir_bulk` with `libc::getattrlistbulk` and a 256 KB buffer, parsing records by the attribute order in `attrreference`. Keep `ATTR_CMN_RETURNED_ATTRS` so missing attributes (e.g. ADDEDTIME) come back as `None`. `list_dir` filters on `opts.show_hidden`, and `EACCES` maps to `PermissionDenied`.
- [ ] **Step 5:** Run `cargo nextest run -p fs-core`. Expected: all PASS.
- [ ] **Step 6: Perf check.** Add an `#[ignore]` test `list_100k_under_400ms` that creates 100,000 empty files and times `list_dir`. Run `cargo nextest run -p fs-core --release --run-ignored only list_100k`. Expected: PASS (< 400 ms).
- [ ] **Step 7: Commit** with `git add -A && git commit -m "feat(fs-core): bulk directory listing with flags and kinds"`.

### Task 2: Sorting, browser state, sidebar model, LRU

**Files:**
- Create: `crates/fs-core/src/listing.rs` (add sort), `crates/app/src/{lib.rs,model/mod.rs,model/browser.rs,model/sidebar.rs,model/lru.rs,model/prefs.rs}`
- Test: `crates/fs-core/tests/sort.rs`, `crates/app/tests/model.rs`

**Interfaces:**
- Consumes: `Entry`, `list_dir` (Task 1)
- Produces:
  - `pub enum SortKey { Name, Modified, Created, Added, Size, Kind }` and `pub fn sort_entries(v: &mut [Entry], key: SortKey, ascending: bool)`. Name uses Finder ordering: case-insensitive, numeric-aware ("file2" < "file10"), via `localizedStandardCompare` semantics implemented in Rust. Ties fall back to name.
  - `pub enum ViewMode { Icon, List, Gallery }`
  - `pub struct BrowserState { pub location: PathBuf, pub view: ViewMode, pub show_hidden: bool, pub sort: (SortKey, bool) /* private back/forward stacks */ }` with `navigate(&mut self, to: PathBuf)` (pushes to back, clears forward), `back() -> Option<&Path>`, `forward() -> Option<&Path>`, `can_back()`, `can_forward()`, `enclosing() -> Option<PathBuf>`
  - `pub fn nearest_existing_ancestor(p: &Path, home: &Path) -> PathBuf`
  - `pub enum SidebarSection { Favorites, ICloud, Locations, Network, Tags }`
  - `pub enum SidebarItem { AirDrop, Recents /*disabled in M1*/, Folder(PathBuf), ICloudDrive(PathBuf), Volume { path: PathBuf, name: String, ejectable: bool }, Tag(Tag) }`
  - `pub struct SidebarModel` with `default_for(home: &Path) -> Self` (Favorites = AirDrop, Recents, Applications, Desktop, Documents, Downloads, Home; iCloud Drive if `~/Library/Mobile Documents/com~apple~CloudDocs` exists), `set_volumes(Vec<SidebarItem>)`, `add_favorite(PathBuf, index)`, `remove_favorite(index)`, `sections() -> &[(SidebarSection, Vec<SidebarItem>)]`
  - `pub struct LruCache<K: Hash+Eq+Clone, V> { new(cap) , get, put }`
  - `#[derive(Serialize, Deserialize)] pub struct WindowPrefs { view: ViewMode, show_hidden: bool, sort_key: SortKey, ascending: bool, icon_size: u16 /*16..=512, default 64*/ }`

- [ ] **Step 1: Write failing tests.**
  - `sort_name_numeric_case_insensitive`: [`file10`, `File2`, `file1`] sorts to [`file1`, `File2`, `file10`].
  - `sort_size_desc_ties_by_name`.
  - `history_back_forward`: navigate A→B→C, then back→B, back→A, forward→B; navigating to D clears forward.
  - `nearest_existing_ancestor_deleted_dir`: for `tmp/x/y/z` where only `tmp/x` exists, the result is `tmp/x`.
  - `nearest_existing_ancestor_unmounted_volume`: for `/Volumes/Nope/dir`, the result is `home`. Any path not under an existing mount falls back to `home` once it reaches `/Volumes`.
  - `sidebar_defaults`: Favorites order as listed above; iCloud only when the directory exists.
  - `sidebar_add_remove_favorite`.
  - `lru_evicts_oldest`: with cap 2, put a, b, get a, put c, then b is evicted.
  - `prefs_roundtrip_json`.
- [ ] **Step 2:** Run `cargo nextest run`. Expected: FAIL.
- [ ] **Step 3: Implement** the interfaces above.
- [ ] **Step 4:** Run `cargo nextest run`. Expected: PASS.
- [ ] **Step 5:** Commit with `feat(model): browser state, sidebar model, sort, lru`.

### Task 3: Names and file operations

**Files:**
- Create: `crates/fs-core/src/{names,ops}.rs`
- Test: `crates/fs-core/tests/ops.rs`

**Interfaces:**
- Produces:
  - `pub fn unique_name(dir: &Path, name: &str) -> String`, giving `"a.txt"` → `"a 2.txt"` → `"a 3.txt"`. Folders and extension-less names get `"x 2"`. Packages like `Foo.app` become `"Foo 2.app"`.
  - `pub fn untitled_folder_name(dir: &Path) -> String`, giving `"untitled folder"`, then `"untitled folder 2"`, and so on.
  - `pub fn validate_name(name: &str) -> Result<(), FsError>`. It rejects empty names, names containing `/`, `.` and `..`, and names over 255 UTF-8 bytes. `:` is allowed.
  - `pub enum DropOp { Move, Copy, Link }`
  - `pub struct Modifiers { pub option: bool, pub command: bool }`
  - `pub fn plan_drop(src: &Path, dest_dir: &Path, m: Modifiers) -> Result<DropOp, FsError>`, which compares `st_dev` and returns `Err(IntoItself)` if `dest_dir` is `src` or lies inside it.
  - `pub enum ConflictChoice { KeepBoth, Replace, Skip }`
  - `pub fn copy_item(src, dest_dir, on_conflict: &mut dyn FnMut(&Path) -> ConflictChoice) -> Result<Option<PathBuf>, FsError>`. It returns `None` when skipped. Copies use `clonefile` on APFS, falling back to `copyfile(COPYFILE_ALL | COPYFILE_RECURSIVE)`, and preserve xattrs, tags and dates.
  - `move_item` and `link_item` have the same signature. `move_item` uses `rename(2)` on the same volume. Across volumes it copies, verifies that the copy's total size matches, and only then removes the source, as Finder does. A Replace choice moves the existing destination item to Trash rather than deleting it.
  - `pub fn rename_item(p: &Path, new_name: &str) -> Result<PathBuf, FsError>`. It returns `Conflict` if the target exists, except for a case-only rename of the same inode, which is allowed.
  - `pub fn new_folder(dir: &Path) -> Result<PathBuf, FsError>`
  - `pub fn duplicate(p: &Path) -> Result<PathBuf, FsError>`, giving `"a copy.txt"`, then `"a copy 2.txt"`, as Finder does.

- [ ] **Step 1: Write failing tests.**
  - `unique_name_*` for file, folder and package.
  - `untitled_folder_sequence`.
  - `rename_validates_names`: `""`, `"a/b"`, `".."` and a 256-byte name are rejected; `"a:b"` and `"🚀"` are accepted.
  - `rename_case_only_allowed`.
  - `rename_conflict_errors`.
  - `plan_drop_same_volume_moves` and `plan_drop_option_copies`, `plan_drop_command_moves`, `plan_drop_option_command_links`.
  - `refuses_move_into_descendant`: `plan_drop(a, a/b)` gives `IntoItself`.
  - `copy_conflict_keep_both_appends_2`.
  - `copy_conflict_replace_trashes_existing_only_when_chosen`.
  - `move_conflict_skip_leaves_both`: both the source and the destination file are unchanged.
  - `copy_preserves_xattr_and_mtime`.
  - `duplicate_naming`.
  - `copy_dir_recursive`.
  - `cross_volume_move_keeps_source_if_copy_short`: uses the test hook below.
- [ ] **Step 2:** Run `cargo nextest run -p fs-core ops`. Expected: FAIL.
- [ ] **Step 3: Implement.** Cross-volume behaviour is tested by injecting a `same_volume: bool` override and a copy-failure override through a `#[cfg(test)]` hook. Implement exactly the conflict callback contract above.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit with `feat(fs-core): names and file operations with conflict handling`.

### Task 4: Trash and undo log

**Files:**
- Create: `crates/fs-core/src/{trash,undo}.rs`
- Test: `crates/fs-core/tests/undo.rs`

**Interfaces:**
- Consumes: `move_item`, `rename_item`, `new_folder` (Task 3)
- Produces:
  - `pub fn trash_item(p: &Path) -> Result<PathBuf /*location in Trash*/, FsError>`, using `NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error`
  - `pub enum UndoRecord { Moved { from: PathBuf, to: PathBuf }, Copied { created: PathBuf }, Renamed { from: PathBuf, to: PathBuf }, Created { path: PathBuf }, Trashed { original: PathBuf, in_trash: PathBuf }, Batch(Vec<UndoRecord>) }`
  - `pub struct UndoLog { push(UndoRecord), undo() -> Result<Option<UndoRecord>, FsError> }`, capped at 500 records. Undoing Copied/Created moves the item to Trash; undoing Trashed moves it back to `original` (with `unique_name` if `original` is now taken); Batch undoes in reverse order.

- [ ] **Step 1: Write failing tests.**
  - `trash_then_undo_restores`: create a file, trash it, assert it's gone from its original location and that `in_trash` exists, then undo and assert it's back with the same contents.
  - `undo_rename`.
  - `undo_move`.
  - `undo_created_folder_trashes_it`.
  - `undo_batch_reverse_order`.
  - `undo_restore_conflict_uses_unique_name`.
  - `cap_500`.
  
  Tests clean up after themselves, so nothing is left in the user's Trash.
- [ ] **Step 2:** Run the tests and confirm FAIL. **Step 3:** Implement. **Step 4:** Run and confirm PASS.
- [ ] **Step 5:** Commit with `feat(fs-core): trash and undo log`.

### Task 5: Tags, Compress/Expand, Get Info setters

**Files:**
- Create: `crates/fs-core/src/{tags,archive,info}.rs`
- Test: `crates/fs-core/tests/{tags,archive,info}.rs`

**Interfaces:**
- Produces:
  - `pub enum TagColor { None=0, Gray=1, Green=2, Purple=3, Blue=4, Yellow=5, Red=6, Orange=7 }`
  - `pub struct Tag { pub name: String, pub color: TagColor }`
  - `pub fn read_tags(p: &Path) -> Vec<Tag>` and `pub fn write_tags(p: &Path, tags: &[Tag]) -> Result<(), FsError>`. Both use the xattr `com.apple.metadata:_kMDItemUserTags`, a binary plist array of `"Name\nN"` strings.
  - `pub fn compress(items: &[PathBuf]) -> Result<PathBuf, FsError>`. One item gives `"<name>.zip"`; several give `"Archive.zip"` in the shared parent, made unique. It shells out to `/usr/bin/ditto -c -k --sequesterRsrc --keepParent`; for several items, ditto works on a temporary staging folder of clones.
  - `pub fn expand(zip: &Path) -> Result<PathBuf, FsError>`, using `ditto -x -k` into a unique folder name.
  - `pub fn set_permissions(p: &Path, mode: u32) -> Result<(), FsError>`, `pub fn set_hidden_extension(p: &Path, hidden: bool)` (via `NSURLHasHiddenExtensionKey`), and `pub fn set_comment(p: &Path, text: &str)`. Comments write the xattr `com.apple.metadata:kMDItemFinderComment` (bplist string). Note in a doc comment that Finder also keeps comments in `.DS_Store`, so Finder may not show Ferrite's comment.

- [ ] **Step 1: Write failing tests.**
  - `tags_roundtrip`: write Red and "Work"/None, then read them back equal.
  - `reads_finder_written_tag`: in the test, set the tag with `xattr -wx` from a fixture hex captured from Finder.
  - `compress_single_and_multi`: zip names as specified, and expanding the archive reproduces the file bytes.
  - `expand_unique_name`.
  - `set_permissions_mode`.
  - `hidden_extension_roundtrip`.
- [ ] **Step 2–4:** Fail, then implement, then pass.
- [ ] **Step 5:** Commit with `feat(fs-core): tags, archive, info setters`.

### Task 6: App shell, menu, signed bundle

**Files:**
- Create: `crates/app/Cargo.toml` (lib + bin `Ferrite`, `[package.metadata.bundle]` with name `Ferrite`, identifier `com.ferrite.Ferrite`, `osx_minimum_system_version = "15.0"`, icon), `crates/app/src/main.rs`, `ui/{mod,app_delegate,menu,window}.rs`, `scripts/bundle.sh`

**Interfaces:**
- Consumes: `BrowserState`, `WindowPrefs` (Task 2)
- Produces:
  - `pub fn run()`
  - `FerriteAppDelegate` (an objc2 `define_class!`, main-thread-only) with `new_window(at: Option<PathBuf>)`. Windows live in `RefCell<Vec<Retained<BrowserWindowController>>>`. `applicationShouldTerminateAfterLastWindowClosed` returns NO, per the spec. Reopen with no windows opens Home.
  - `BrowserWindowController::new(mtm, state: BrowserState) -> Retained<Self>`, with `fn navigate(&self, to: PathBuf)`, `fn set_view(&self, ViewMode)`, `fn toggle_hidden(&self)`, `fn reload(&self)`. Content is a `NSSplitViewController` with the sidebar item (source-list style) and a content item that hosts whichever view is current.
  - `build_main_menu(mtm) -> Retained<NSMenu>`, with Ferrite, File, Edit, View, Go, Window and Help menus carrying every Global Constraints shortcut. Each item targets the first responder with selectors implemented in Tasks 8–15. Items whose actions don't exist yet are disabled through `validateMenuItem`.
  - `scripts/bundle.sh [--universal]`: `cargo build --release` for one or both targets, `lipo` into a universal binary, `cargo bundle --release`, then `codesign --force --deep --options runtime -s "Apple Development" target/release/bundle/osx/Ferrite.app`.

- [ ] **Step 1:** Implement the shell with a placeholder content view. The window title is the folder name, and the frame is autosaved as `"FerriteBrowser"`.
- [ ] **Step 2:** Run `scripts/bundle.sh && open target/release/bundle/osx/Ferrite.app`. Expected: a window titled with your home folder name, with a sidebar pane and the full menu bar; ⌘N opens a second window, and closing all windows leaves the app running.
- [ ] **Step 3:** Run `codesign -dv target/release/bundle/osx/Ferrite.app 2>&1 | grep Authority`. Expected: `Authority=Apple Development: …`.
- [ ] **Step 4:** Commit with `feat(app): app shell, menus, signed bundle`.

### Task 7: Sidebar

**Files:**
- Create: `crates/app/src/ui/sidebar.rs`

**Interfaces:**
- Consumes: `SidebarModel`, `SidebarItem` (Task 2), `read_tags` (Task 5)
- Produces:
  - `SidebarController::new(mtm, model, on_select: Box<dyn Fn(SidebarItem)>)`, which uses NSOutlineView with `NSTableViewStyle::SourceList`, group rows for sections, and SF Symbols: `dot.radiowaves.left.and.right` (AirDrop), `clock` (Recents), `folder`, `icloud`, `externaldrive`, and `circle.fill` tinted per tag.
  - Volumes come from `NSFileManager mountedVolumeURLsIncludingResourceValuesForKeys` with `NSURLVolumeIsBrowsableKey`, and refresh on `NSWorkspaceDidMountNotification`/`DidUnmountNotification`. Eject buttons call `NSWorkspace unmountAndEjectDeviceAtURL`.
  - Favorites accept drag-to-add and drag-out-to-remove, and persist to `NSUserDefaults` key `"favorites"` as a list of paths.
  - The AirDrop item opens `NSSharingServiceNamedSendViaAirDrop` with the current selection, or shows a hint if nothing is selected.
  - The Tags section lists the 7 color tags.

- [ ] **Step 1:** Implement.
- [ ] **Step 2: Manual check** after `scripts/bundle.sh` and launch:
  - Favorites appear in the specified order, and clicking Downloads changes the window title to "Downloads".
  - iCloud Drive appears.
  - Plugging in or mounting a DMG makes it appear under Locations, and the eject button unmounts it.
  - Dragging a folder into Favorites adds it, and it's still there after relaunch.
- [ ] **Step 3:** Commit with `feat(app): sidebar`.

### Task 8: List view with background loading

**Files:**
- Create: `crates/app/src/ui/{list_view,cell_render}.rs`; Modify: `ui/window.rs`

**Interfaces:**
- Consumes: `list_dir`, `sort_entries`, `Entry` (Tasks 1–2)
- Produces:
  - `trait ContentView { fn view(&self) -> &NSView; fn show(&self, entries: Arc<Vec<Entry>>); fn selection(&self) -> Vec<PathBuf>; fn select(&self, paths: &[PathBuf]); }`, implemented by List, Icon and Gallery.
  - `BrowserWindowController::load(&self)`: run `list_dir` on `dispatch2::Queue::global_queue(QualityOfService::UserInitiated)`, then `show` on the main queue. A request generation counter drops stale results.
  - `ListView`: an NSOutlineView with columns Name (icon + name + tag dots + cloud badge), Date Modified, Size, Kind; Date Added and Date Created can be turned on from the header menu. Clicking a header sorts and updates `BrowserState.sort`. Disclosure triangles expand folders lazily with the same background `list_dir`. Sizes are formatted with `NSByteCountFormatter` (file style, decimal); folders show "--". The Kind column uses `UTType(filenameExtension:).localizedDescription`. Rows are view-based and reused (`makeViewWithIdentifier`).
  - `cell_render::icon_for(&Entry) -> Retained<NSImage>`, using `NSWorkspace iconForFile` with the `LruCache` (cap 2,000) keyed by extension for plain files and by path for folders, packages and apps.
  - Double-click or ⌘↓ opens: folders and packages-that-are-not-apps navigate; everything else goes to `NSWorkspace openURL`.
  - Empty and error states as an overlay label: "Folder is empty", or "You don't have permission to see this folder's contents" for `PermissionDenied`.

- [ ] **Step 1:** Implement.
- [ ] **Step 2: Manual check:**
  - `/Applications` lists with icons, and sorting by each column works.
  - Expanding a folder triangle shows its children.
  - Opening a folder with 100,000 files (made with a script in `/tmp`) never shows the spinning beachball, and its first rows appear quickly.
  - `~/Library/Mail` without Full Disk Access shows the permission message.
- [ ] **Step 3:** Commit with `feat(app): list view with background loading`.

### Task 9: Icon view and thumbnails

**Files:**
- Create: `crates/app/src/ui/{icon_view,thumbnails}.rs`

**Interfaces:**
- Consumes: `ContentView`, `LruCache`, `Entry::flags.is_dataless()`
- Produces:
  - `IconView`: an `NSCollectionView` with a flow layout, item size driven by the `WindowPrefs.icon_size` slider at the bottom right (16–512), multi-select, and inline rename on Return.
  - `Thumbnails::request(path, size, is_dataless, done: Box<dyn FnOnce(Retained<NSImage>)>)`. It uses `QLThumbnailGenerator.sharedGenerator` with `QLThumbnailGenerationRequest` (representation types `.thumbnail`). For dataless files it returns the icon immediately. Thumbnails are cached in `LruCache` (cap 500, key = path + mtime + size bucket), and requests for cells scrolled away are cancelled.

- [ ] **Step 1:** Implement.
- [ ] **Step 2: Manual check:**
  - ⌘1 on `~/Pictures` shows image thumbnails, and the slider resizes them smoothly.
  - A cloud-only file in iCloud Drive shows its icon with a cloud badge, and its "Downloaded" status in Finder stays unchanged.
- [ ] **Step 3:** Commit with `feat(app): icon view and thumbnails`.

### Task 10: Gallery view

**Files:**
- Create: `crates/app/src/ui/gallery_view.rs`

**Interfaces:**
- Consumes: `ContentView`, `Thumbnails`
- Produces: `GalleryView`, laid out as:
  - a large preview area (a `QLPreviewView` from objc2-quick-look-ui, skipped for dataless files, which show the large icon plus "Stored in iCloud");
  - a horizontal filmstrip `NSCollectionView` along the bottom;
  - a right-hand metadata panel showing name, kind, size, created, modified and tags.
  
  ← and → move the selection.

- [ ] **Step 1:** Implement.
- [ ] **Step 2: Manual check:** ⌘3 on `~/Pictures` shows a large preview, the arrow keys step through files, and PDFs and videos preview.
- [ ] **Step 3:** Commit with `feat(app): gallery view`.

### Task 11: Toolbar, view switching, hidden toggle, path bar, per-window prefs

**Files:**
- Create: `crates/app/src/ui/{toolbar,pathbar}.rs`; Modify: `ui/window.rs`

**Interfaces:**
- Consumes: `BrowserState`, `WindowPrefs`, the three `ContentView`s
- Produces:
  - Toolbar items: back/forward (a segmented control that enables from `can_back`/`can_forward`), a view switcher (segmented, SF Symbols `square.grid.2x2`, `list.bullet`, `rectangle.split.3x1`), a sort/group menu, a hidden-files toggle (`eye` / `eye.slash`), an action menu (the same items as the background context menu), and a search field (disabled placeholder until M2).
  - `NSPathControl` along the bottom (clicking a segment navigates) plus a status label reading "N items, X available" (`NSURLVolumeAvailableCapacityForImportantUsageKey`).
  - Prefs are remembered per folder in `NSUserDefaults` `"prefs.<path>"` (`WindowPrefs` JSON), falling back to the global default `"prefs.default"`, so view and hidden state persist across relaunch.

- [ ] **Step 1:** Implement.
- [ ] **Step 2: Manual check:**
  - ⌘1/⌘2/⌘3 and the segmented control switch views and keep the selection.
  - ⇧⌘. shows dotfiles in your home folder, and the setting survives a relaunch.
  - ⌘[ and ⌘] follow history, and ⌘↑ goes to the parent folder.
  - The status bar shows free space.
- [ ] **Step 3:** Commit with `feat(app): toolbar, path bar, view switching, prefs`.

### Task 12: Live folder updates

**Files:**
- Create: `crates/app/src/ui/watcher.rs`

**Interfaces:**
- Consumes: `nearest_existing_ancestor` (Task 2)
- Produces: `FolderWatcher::watch(path, on_change: Box<dyn Fn()>) -> FolderWatcher` (dropped = stopped).
  - It uses an FSEvents stream through `fsevent-sys` on that one directory with `kFSEventStreamCreateFlagFileEvents | NoDefer` and 0.1 s latency, delivered on a dispatch queue and coalesced into one `reload` on the main queue.
  - If the root's own path is removed or renamed (the `RootChanged` flag), or the window gets `NSWorkspaceDidUnmountNotification` for its volume, it navigates to `nearest_existing_ancestor`.
  - Reloading keeps the selection and scroll position.

- [ ] **Step 1:** Implement.
- [ ] **Step 2: Manual check:**
  - `touch ~/Desktop/x` in Terminal makes `x` appear within 0.5 s, and `rm` makes it disappear.
  - Deleting the open folder from Terminal moves the window to its parent.
  - Ejecting a DMG you're viewing goes to Home.
- [ ] **Step 3:** Commit with `feat(app): live folder updates`.

### Task 13: Drag and drop between windows and apps; background ops with progress and conflicts

**Files:**
- Create: `crates/app/src/ui/{dragdrop,ops_queue}.rs`

**Interfaces:**
- Consumes: `plan_drop`, `copy_item`, `move_item`, `link_item`, `ConflictChoice`, `UndoLog` (Tasks 3–4)
- Produces:
  - Drag source: every view writes `NSURL`s (file URLs) to the pasteboard. Allowed operations are copy, move and link, both local and external.
  - Drop targets:
    - folder rows and items in all views, the view background (the current folder), and sidebar folders and volumes.
    - `validateDrop` maps `plan_drop` to `NSDragOperation` with the Global Constraints modifiers, and rejects IntoItself.
    - Spring-loaded folders open after 0.7 s hover (`springLoadingActivated`).
  - `OpsQueue::submit(op: DropOp, sources: Vec<PathBuf>, dest: PathBuf, window: &NSWindow)` runs on a serial background queue.
    - After 1 s it shows a progress window with a bar, "Copying N items to <dest>" and a Cancel button.
    - On a conflict it blocks the worker and shows a sheet on the main thread ("An item named 'x' already exists in this location." Keep Both / Stop / Replace, with an "Apply to all" checkbox), returning the `ConflictChoice`.
    - On completion it pushes one `UndoRecord::Batch` and reloads the affected windows.
  - The same `OpsQueue` serves Copy/Paste (⌘C / ⌘V, ⌥⌘V = move) through the general pasteboard.

- [ ] **Step 1:** Implement.
- [ ] **Step 2: Manual check:**
  - Open two Ferrite windows and drag a file from one to the other on the same disk; it moves, and ⌘Z puts it back.
  - ⌥-drag copies.
  - Dragging onto a DMG volume copies.
  - Dragging a folder onto its own subfolder shows a refusal cursor.
  - Dropping onto a name that exists shows the conflict sheet; Keep Both gives "name 2".
  - Dragging from Ferrite to Finder, and from Finder to Ferrite, both work.
  - Dragging into Mail attaches the file.
  - Copying a 5 GB file shows progress, and Cancel stops it without leaving a partial file.
- [ ] **Step 3:** Commit with `feat(app): drag and drop, background ops, conflict sheet`.

### Task 14: Context menus and file commands; Quick Look; Share/AirDrop; Services

**Files:**
- Create: `crates/app/src/ui/{context_menu,quicklook}.rs`; Modify: `ui/window.rs`, `ui/menu.rs`

**Interfaces:**
- Consumes: `new_folder`, `rename_item`, `duplicate`, `trash_item`, `UndoLog`, `compress`, `expand`, `read_tags`/`write_tags` (Tasks 3–5)
- Produces:
  - Item menu:
    - Open, Open With ▸ (`NSWorkspace URLsForApplicationsToOpenURL`, default marked, plus "Other…" via an NSOpenPanel on /Applications)
    - Move to Trash, Get Info, Rename, Compress "<name>" / "N Items", Duplicate, Make Alias (symlink)
    - Quick Look, Copy, Copy Path (⌥⌘C, POSIX path), Share ▸ (`NSSharingServicePicker` with AirDrop first)
    - Tags (7 color dots, toggled through `write_tags`)
    - Quick Actions / Services ▸ (`NSMenu.servicesMenu` behaviour, with the window implementing `NSServicesMenuRequestor` `writeSelectionToPasteboard:types:` with file URLs)
    - Show in Enclosing Folder (in search results; wired in M2)
  - Background menu: New Folder, Get Info, View options, Paste, Show/Hide Hidden Files.
  - Double-clicking a `.zip` calls `expand`.
  - `QuickLookController`, the `QLPreviewPanel` data source and delegate, toggled by Space. It previews the selection and its arrow keys follow the view's selection.
  - Every mutating command pushes an `UndoRecord`, and ⌘Z calls `UndoLog::undo` and reloads.

- [ ] **Step 1:** Implement.
- [ ] **Step 2: Manual check:**
  - Every menu item works on a test folder.
  - Space previews a PDF.
  - Share → AirDrop opens the AirDrop sheet.
  - Services lists system services such as "New Terminal at Folder".
  - Compressing 2 items makes `Archive.zip`, and double-clicking it expands to `Archive`.
  - A red tag shows a red dot in all three views and in Finder.
  - ⌘⌫ then ⌘Z restores the file.
- [ ] **Step 3:** Commit with `feat(app): context menus, quick look, share, services`.

### Task 15: Get Info window

**Files:**
- Create: `crates/app/src/ui/get_info.rs`

**Interfaces:**
- Consumes: `rename_item`, `read_tags`/`write_tags`, `set_permissions`, `set_hidden_extension`, `set_comment` (Tasks 3, 5)
- Produces: `GetInfoWindow::show(path)`, one window per item (⌘I). It contains:
  - icon, editable name, kind, size (on-disk `alloc_size` plus logical size; folders show "--" until M2), where, created, modified, added
  - a tags field, a comments text view, and a "Hide extension" checkbox
  - **Open with**: an app popup, plus a **Change All…** button that calls `LSSetDefaultRoleHandlerForContentType(UTI, kLSRolesAll, bundleID)` after a confirmation alert. The binding comes from `objc2-core-services`, or a small `extern "C"` if that symbol is missing.
  - **Sharing & Permissions**: owner, group and everyone, each with a Read & Write / Read only / No Access popup mapped to POSIX bits. When `chmod` fails with `EPERM`, it retries through `osascript -e 'do shell script "chmod <mode> <quoted path>" with administrator privileges'`, which shows the standard macOS admin password prompt. The path is shell-quoted.

- [ ] **Step 1:** Implement.
- [ ] **Step 2: Manual check:**
  - Renaming in Get Info renames the file.
  - Change All for `.md` to another editor makes Finder open `.md` with that editor.
  - Setting Everyone to "No Access" gives `ls -l` showing `------` for others.
  - Changing a root-owned file prompts for an admin password.
- [ ] **Step 3:** Commit with `feat(app): get info window with permissions and change all`.

### Task 16: App icon (draft) and performance gate

**Files:**
- Create: `resources/icon/ferrite.svg`, `resources/AppIcon.icns`, `scripts/make_icon.sh`; Modify: `crates/app/Cargo.toml` bundle icon

**Interfaces:**
- Produces: the icon (spec §5.6):
  - a rounded-square macOS icon with a simple folder silhouette and a crisp magnifier cut-out
  - one cool blue→teal gradient, no text
  - `make_icon.sh` renders the SVG to the 16–1024 px sizes (`rsvg-convert` or `sips`) and runs `iconutil -c icns`

- [ ] **Step 1:** Draw the SVG, generate `.icns` and bundle. **Show the owner the 512 px PNG and the Dock at 64 px, and get their OK before moving on.**
- [ ] **Step 2: Performance gate.** Launch, open one window on `~/Documents`, wait 60 s, then run `footprint -p Ferrite | grep phys_footprint:`. Expected: ≤ 100 MB. Record the number with Finder's in `docs/perf/m1.md`.
- [ ] **Step 3:** Run `cargo nextest run --workspace` and `cargo clippy --workspace -- -D warnings`. Expected: all pass and clean.
- [ ] **Step 4:** Run `scripts/bundle.sh --universal && lipo -archs target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite`. Expected: `x86_64 arm64`.
- [ ] **Step 5:** Commit with `feat: app icon draft, M1 perf record`.

---

## Later milestone plans (separate documents, written when M1 lands)

- **M2 Index + search:** `crates/index` (reuses `fs_core::bulk::read_dir_bulk`), mmap store, FSEvents updater, folder sizes, Recents, `crates/query` chips, saved searches, ⌥Space panel, Full Disk Access onboarding, benchmarks vs `mdfind`.
- **M3 Disk tools:** Large Files, Free Up Space (private-size accounting), Duplicates, Tidy Downloads, Empty Trash.
- **M4 Network:** NetFS Connect to Server (⌘K), saved servers + Keychain, Bonjour.
- **M5 Polish:** final icon (`.icon` variants), settings window, perf pass.
