# Ferrite Milestone 3: Disk Tools Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Find what's filling the disk and clear it safely. M3 adds four tools (**Large Files**, **Free Up Space**, **Duplicates** and **Tidy Downloads**) plus **Empty Trash**. Every tool reads the M2 index instead of walking the disk. Each one previews before it acts, sends things only to the Trash, and can put them back.

**Architecture:**
- New crate `disktools`, as the spec's §5.5 layout describes. It has no AppKit.
  - Large-file queries and Free Up Space rules run over `index::Index<C: Columns>`, the same merged base + overlay view that search uses.
  - The duplicate finder runs in two phases. The index phase groups files by size and holds the index lock only briefly. The disk phase hashes with BLAKE3 outside the lock, then confirms byte for byte.
  - Also here: the Tidy Downloads planner, a checklist model (checkboxes, groups, "keep at least one copy", totals), the trash executor with pre-flight checks, a persistent cleanup history (500 items) and Empty Trash.
- In the app, a generic **tool window** shows any tool's result: an outline of groups with checkbox rows, a few tool-specific filters, and footer buttons. It's opened from a new **Tools** sidebar section. A window computes when it opens, on background threads, and frees everything when it closes.

**Tech Stack:** Rust 1.100, the existing workspace crates (`index`, `fs-core`), `blake3` 1.8 (new; the spec names it), rayon, libc (`getattrlist` with `ATTR_CMNEXT_PRIVATESIZE`), objc2-foundation (`NSMetadataItem` for the apps' last-used date), and objc2-app-kit 0.3.2 for the window.

**Spec:** `docs/superpowers/specs/2026-11-30-ferrite-design.md` §5.3 (disk tools, Empty Trash), §5.8 (cloud-aware behaviour, honest "reclaimable" numbers), §2 anti-goals (no destructive action without a preview and undo; cleanup only to Trash), and §6 (M3 = Large Files, Free Up Space, Duplicates, Tidy Downloads).

## Global Constraints

- **Zero idle cost.** Nothing in `disktools` runs, or holds memory, until a tool window opens. Closing the window drops every result and hands freed pages back (`malloc_zone_pressure_relief`). The idle footprint must stay within +2 MB of `bench-m2` (73 MB).
- **Index, not disk walks.** Candidates come from the index. The disk is touched only for the following:
  - the final list: an existence check, the private size, and a re-check before acting;
  - duplicate hashing;
  - the `~/Downloads` listing for Tidy (one folder, not a walk);
  - the Trash folders for Empty Trash.
- **Never lock out live updates.** Index work runs under the read lock in one short pass. Hashing, `getattrlist` and Spotlight lookups happen after the lock is released.
- **Trash only.**
  - Every cleanup goes through `Trasher` (`NSFileManager trashItemAtURL`, so "Put Back" works in Finder too).
  - Empty Trash is the only permanent delete. It always asks first and says the deletion is permanent.
  - In background (test) mode, the app trashes into `FERRITE_TRASH_DIR` and empties only that folder. Without that variable, background mode refuses to empty anything.
- **Re-check before acting.** Any item that has gone, changed size or modified date since the scan, or become cloud-only, is skipped and reported. A duplicate group is skipped when its kept copy is missing or changed.
- **Cloud-only files** (`SF_DATALESS`) are never hashed, never counted as reclaimable, and never moved by Tidy.
- **Honest numbers.**
  - For files, reclaimable space is the private size (`ATTR_CMNEXT_PRIVATESIZE`, which excludes APFS clone-shared bytes). For folders, it's the index's allocated rollup.
  - Cloud-only files count as 0.
  - A note appears when local APFS snapshots exist, since they keep space held until they expire.
- **Units:** decimal, as in M2 (1 MB = 1,000,000 bytes).
- **Background testing only:** `scripts/bgtest.sh` plus driver commands. Tests never activate the app or post input, and leave no windows behind. Every destructive test works on temp folders under `/private/tmp/claude-501/`, with `FERRITE_INDEX_ROOTS` / `FERRITE_INDEX_DIR` / `FERRITE_TRASH_DIR` / `FERRITE_DOWNLOADS` / `FERRITE_TOOLS_DIR` pointing there.
- **Must keep working:** all M1/M2 behaviour, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.

## Review Focus

1. **The list goes stale before the click.** A file is deleted, edited or replaced after the scan. Trash must skip it with a reason and never trash a different file at that path. Covered by Task 2 `trash_skips_changed_and_missing`.
2. **Duplicates.** Trashing every copy of a group must be impossible, both in the model and at execution time if the kept copy vanished. Hard links and same-size files with different content are never grouped. Covered by Task 3 `hardlinks_are_not_duplicates`, `same_size_different_content`, and Task 1 `keep_one_copy_enforced`.
3. **Tidy never overwrites:** "photo.jpg" goes to "Images/photo 2.jpg" when the name is taken. In-progress downloads and files touched in the last minute stay put. Undo restores every file and removes only the folders Tidy created that are still empty. Covered by Task 5.
4. **Empty Trash cannot run by accident.** It needs explicit confirmation. Its target folders are computed (or overridden in tests), never inferred from the selection. In background mode it only empties `FERRITE_TRASH_DIR`. Covered by Task 2 `empty_trash_only_given_dirs` and Task 7 driver checks.
5. **Memory:** opening and closing every tool returns the footprint to within a few MB of idle. Covered by the Task 8 memory check.

---

## File Structure

```
crates/disktools/src/
  lib.rs        pub API re-exports
  walk.rs       shared index walk: scope, exclusions, packages as single items, overlay, dead ids
  large.rs      Large Files query (top-k by local allocated bytes, kind/age/size filters)
  checklist.rs  Checklist/Group/Item: checkboxes, group state, keep-one rule, totals
  sizes.rs      private size (getattrlist), local-snapshot note, last-used date (NSMetadataItem)
  trash.rs      Trasher (system / folder), pre-flight verify, move_to_trash, CleanupHistory, Empty Trash
  dupes.rs      size candidates (index) → head/tail BLAKE3 → full BLAKE3 → byte compare
  freeup.rs     Free Up Space categories and rules
  tidy.rs       Tidy Downloads planner, apply, undo
crates/disktools/tests/  large.rs checklist.rs trash.rs dupes.rs freeup.rs tidy.rs
crates/app/src/ui/
  tool_window.rs   generic tool window (outline with checkboxes, filters, footer)
  disk_tools.rs    per-tool compute/apply glue, Empty Trash, cleanup history location
  index_service.rs + with_indexes() (read-locked access for tools)
  sidebar.rs / model/sidebar.rs   Tools section (Free Up Space, Large Files, Duplicates, Tidy Downloads)
  menu.rs          File ▸ Empty Trash… (⇧⌘⌫)
  testdriver.rs    tool / toolwait / tooldump / toolcheck / toolset / toolact / toolundo / toolclose / emptytrash
```

---

### Task 1: `disktools` crate, shared walk, Large Files query, checklist model

**Files:** Create `crates/disktools/{Cargo.toml,src/lib.rs,src/walk.rs,src/large.rs,src/checklist.rs}` and `tests/{large.rs,checklist.rs}`. Add the crate to the workspace.

**Interfaces — Produces:**
- `pub struct Found { path, name, kind, flags, size, alloc, mtime: u32, ctime: u32, added: u32 }`. Packages (e.g. `.app`, `.photoslibrary`) are single items, sized with their rollups.
- `pub struct WalkOptions { scope: Option<PathBuf>, excluded: Vec<PathBuf>, include_hidden: bool }`. `pub fn walk_files(idx, &WalkOptions, cancel, f: impl FnMut(Found))` walks live base entries plus overlay entries, skipping excluded subtrees by `subtree_end`.
- `pub fn default_excluded(home) -> Vec<PathBuf>` returns `/System`, `/usr`, `/private`, `/bin`, `/sbin`, `/dev`, `~/.Trash` and `/.Trashes`. *(Ruling: `~/Library` and `/Library` stay in, because that's where caches and simulators fill disks.)*
- `pub enum KindFilter { Any, Videos, Images, Audio, Documents, Archives, Installers, Apps, Other }`.
- `pub struct LargeOptions { walk: WalkOptions, min_bytes, kind: KindFilter, older_than_days: Option<u32>, now_unix, limit }` and `pub fn large_files(idx, &LargeOptions, cancel) -> Vec<Found>`. The result is sorted by allocated bytes, largest first. Cloud-only files are left out, since they hold no local space.
- `Checklist { groups: Vec<Group> }`, `Group { title, note, keep_one, items: Vec<Item> }`, `Item { path, name, kind, flags, bytes, size, mtime, detail, checked, dest: Option<PathBuf> }`. Operations:
  - `toggle(g, i) -> bool`: refuses to check the last unchecked item of a `keep_one` group.
  - `set_group(g, on)`: on a `keep_one` group, "on" leaves the default kept item unchecked.
  - `set_all(on)`, `group_state(g) -> Off|Mixed|On`, `checked() -> Vec<&Item>`, `checked_bytes()`, `total_bytes()`.
  - `remove_paths(&[PathBuf])`: drops emptied groups, and `keep_one` groups that are down to one item.

- [ ] **Step 1: Write failing tests** on a hand-built `IndexData` (via `IndexBuilder`):
  - `large_files_sorted_and_thresholded`
  - `packages_are_single_items`: a 3 GB `.app` appears once, with its contents hidden.
  - `excluded_and_hidden_skipped`
  - `kind_and_age_filters`
  - `scope_limits_to_subtree`
  - `dataless_files_not_listed`
  - `overlay_files_found_dead_ids_skipped`: on a scanned temp tree, after `refresh_dir`.
  - Checklist: `keep_one_copy_enforced`, `group_state_and_totals`, `remove_paths_prunes_groups`.
- [ ] **Step 2:** Run `cargo test -p disktools` and confirm FAIL. **Step 3:** Implement. **Step 4:** Confirm PASS, with clippy clean.
- [ ] **Step 5:** Commit `feat(disktools): index walk, Large Files query, checklist model`.

### Task 2: Honest sizes, trash executor, cleanup history, Empty Trash

**Files:** Create `src/sizes.rs`, `src/trash.rs` and `tests/trash.rs`.

**Interfaces — Produces:**
- `pub fn private_size(p) -> Option<u64>`: `getattrlist` with `FSOPT_ATTR_CMN_EXTENDED` and `ATTR_CMNEXT_PRIVATESIZE`. Returns None for folders and on error.
- `pub fn reclaimable(item) -> u64`: 0 for cloud-only files, the private size for files (falling back to allocated), and the rollup for folders and packages.
- `pub fn local_snapshot_note() -> Option<String>`: from `tmutil listlocalsnapshotdates /`.
- `pub fn last_used(p) -> Option<i64>`: `NSMetadataItem` `kMDItemLastUsedDate`.
- `pub trait Trasher { fn trash(&self, p) -> Result<PathBuf, FsError>; }`, implemented by `SystemTrash` (`fs_core::trash_item`) and `FolderTrash(dir)` (rename into `dir` under a unique name; used by tests and background runs).
- `pub fn verify(item) -> Result<(), String>`: checks the item still exists, has the same size and modified time (for files), and hasn't become cloud-only.
- `pub fn move_to_trash(items, &dyn Trasher) -> Outcome { trashed: Vec<Trashed{original,in_trash,bytes}>, skipped: Vec<(PathBuf,String)> }`.
- `pub struct CleanupHistory`: a list of batches, capped at 500 items in total (oldest dropped first). It persists as JSON with `load(path)` and `save(path)`, and offers:
  - `record(batch)`;
  - `put_back_last() -> Outcome`: restores via `fs_core::apply_undo(Trashed)`, so a taken name becomes "name 2";
  - `forget_under(dir)`;
  - `len()`.
- `pub fn trash_dirs(home, uid) -> Vec<PathBuf>` returns `~/.Trash` plus `/Volumes/*/.Trashes/<uid>`. `pub fn trash_usage(dirs) -> (items, bytes)`. `pub fn empty_trash(dirs) -> EmptyOutcome { freed, failed }` deletes only the *contents* of the given folders.

- [ ] **Step 1: Write failing tests** (temp folders, `FolderTrash`):
  - `trash_and_put_back_roundtrip`
  - `trash_skips_changed_and_missing` (Review Focus 1)
  - `put_back_onto_taken_name_keeps_both`
  - `history_caps_at_500_items`
  - `history_persists_json`
  - `empty_trash_only_given_dirs` (Review Focus 4): a sibling folder survives.
  - `private_size_of_clone_is_zero_ish`: `cp -c` clone on APFS; skipped when the temp dir isn't APFS.
  - `system_trash_roundtrip`: real Trash, put back immediately, so nothing is left in the owner's Trash.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5:** Commit `feat(disktools): trash executor with pre-flight checks, cleanup history, Empty Trash`.

### Task 3: Duplicates

**Files:** Create `src/dupes.rs` and `tests/dupes.rs`. Add `blake3` to the workspace deps.

**Interfaces — Produces:**
- `pub struct DupOptions { walk: WalkOptions, min_size: u64 }` and `pub fn size_candidates(idx, &DupOptions, cancel) -> Vec<Vec<Found>>`: groups of two or more same-size, local, non-package files.
- `pub struct DupProgress { files_hashed: AtomicU64, bytes_hashed: AtomicU64 }`.
- `pub fn find_duplicates(cands, &DupProgress, cancel) -> Vec<DupGroup { size, files: Vec<Found> }>`. It works in stages:
  1. Collapse hard links (same `dev`/`ino`).
  2. Hash the first and last 64 KB with BLAKE3.
  3. Full BLAKE3 hash for collisions.
  4. Byte-for-byte compare against the group's first file.
  
  Files that can't be read drop out. It runs in parallel over groups and checks `cancel` between files.
- `pub fn default_keep(&DupGroup) -> usize`: the oldest created copy, then the shortest path, then the name.

- [ ] **Step 1: Write failing tests** (temp folders):
  - `finds_identical_files`
  - `same_size_different_content`: differing only in the middle, past both 64 KB windows.
  - `hardlinks_are_not_duplicates`
  - `min_size_respected`
  - `default_keep_prefers_oldest_then_shortest`
  - `cancel_stops`
  - `unreadable_file_dropped`
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5:** Commit `feat(disktools): duplicate finder (size → partial hash → BLAKE3 → bytes)`.

### Task 4: Free Up Space rules

**Files:** Create `src/freeup.rs` and `tests/freeup.rs`.

**Interfaces — Produces:**
- `pub enum Category`. Each category has a `title()`, `safe()` and `default_on()`.

  | Category | Safe | Ticked | Rule (builder's thresholds) |
  |---|---|---|---|
  | Old installers | yes | yes | `.dmg/.pkg/.mpkg/.xip` under Home (not `~/Library`) untouched ≥ 7 days; installers/zips named after an installed app, optionally followed by a version ("Rectangle-0.75.zip"; not "safari-bookmarks.zip"): "X is already installed" |
  | Developer caches | yes | yes | fixed list: Xcode DerivedData, CoreSimulator Caches, Xcode iOS DeviceSupport, `~/.npm/_cacache`, `~/Library/Caches/{Homebrew,pip,Yarn,CocoaPods}`, `~/.cargo/registry/cache` |
  | Duplicates | yes | **no** (owner: the user ticks the copies to remove) | Task 3 over Home without `~/Library`, files ≥ 1 MB |
  | Rust build folders | yes | **no** (opt-in per item, spec) | `target/` next to a `Cargo.toml`, nothing inside modified for ≥ 30 days |
  | Large old files | no | no | ≥ 500 MB, untouched ≥ 1 year, under Home |
  | Old downloads | no | no | in `~/Downloads`, max(modified, added) older than 90 days |
  | Old screenshots & recordings | no | no | "Screenshot…", "Screen Shot…", "Screen Recording…" under Home, older than 30 days |
  | Unused apps | no | no | `/Applications/*.app` not opened for ≥ 180 days (`kMDItemLastUsedDate`); `com.apple.*` and apps with no date are left out |

- `pub struct Rules { home, apps_dir, downloads, now_unix }` and `pub fn index_phase(idx, &Rules, cancel) -> Vec<(Category, Vec<(Found, String /*reason*/)>)>`. Each item appears in one category only, the first that claims it, in the table's order.
- `pub fn unused_apps(found_apps, now, last_used: &dyn Fn(&Path) -> Option<i64>, bundle_id: &dyn Fn(&Path) -> Option<String>)`, which keeps the rule testable.

- [ ] **Step 1: Write failing tests** on a hand-built index with chosen dates:
  - `installers_old_and_app_zips`
  - `dev_caches_listed_with_rollup_size`
  - `cargo_target_needs_cargo_toml_and_age`
  - `large_old_and_old_downloads_and_screenshots`
  - `unused_apps_rule`
  - `item_in_one_category_only`
  - `cloud_only_never_counted`
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5:** Commit `feat(disktools): Free Up Space categories and rules`.

### Task 5: Tidy Downloads

**Files:** Create `src/tidy.rs` and `tests/tidy.rs`.

**Interfaces — Produces:**
- `pub fn folder_for(kind, name) -> &'static str`:
  - Images; Documents (PDF, document, text, code); Videos; Audio; Archives;
  - Installers (installers *and* apps, being things you install);
  - Other.
- `pub fn plan_tidy(downloads, now) -> io::Result<Vec<TidyMove { from, folder }>>` covers top-level files and packages only. It skips:
  - folders, including the kind folders themselves;
  - hidden files;
  - `.crdownload/.download/.part/.partial` and anything modified in the last 60 s;
  - cloud-only files.
- `pub fn apply_tidy(downloads, moves) -> TidyResult { moved: Vec<(from,to)>, created: Vec<PathBuf>, skipped }`. Each file is re-checked before it moves. Moves use `fs_core::move_item` with Keep Both, so nothing is overwritten.
- `pub fn undo_tidy(&TidyResult) -> Vec<String /*errors*/>` moves files back (Keep Both if the name was retaken) and `rmdir`s created folders only if they're empty.

- [ ] **Step 1: Write failing tests:**
  - `plan_sorts_by_kind`
  - `skips_partial_recent_hidden_and_folders`
  - `never_overwrites` (Review Focus 3)
  - `undo_restores_and_removes_only_empty_created_folders`
  - `apply_skips_file_changed_since_plan`
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5:** Commit `feat(disktools): Tidy Downloads planner with undo`.

### Task 6: Tool window, Tools sidebar section, Large Files in the app

**Files:** Create `crates/app/src/ui/tool_window.rs` and `crates/app/src/ui/disk_tools.rs`. Modify `model/sidebar.rs` (`SidebarSection::Tools`, `SidebarItem::Tool(ToolKind)`), `ui/sidebar.rs`, `ui/window.rs` (open tool on select), `ui/index_service.rs` (`with_indexes`) and `ui/testdriver.rs`.

**Interfaces:**
- `pub enum ToolKind { FreeUpSpace, LargeFiles, Duplicates, TidyDownloads }`.
- `ToolWindowController::open(mtm, kind, context_folder)`: one window per kind (re-opening brings it back and rescans). The window has:
  - a header (title plus a summary such as "3.2 GB selected of 7.9 GB");
  - a filter row (Large Files: scope This Mac / Home / current folder, kind, age, minimum size; Duplicates: scope and minimum size);
  - an outline (checkbox, Name with icon, Size, Detail with the reason, location or destination);
  - a footer (status, **Put Back**, **Empty Trash…**, **Show in Ferrite**, and the primary button **Move to Trash** or **Tidy**).
  
  In background mode it is ordered back and never made key. Closing it drops the controller and returns freed memory.
- `index_service::with_indexes(|vols: &[&Index<MappedIndex>]| …)` runs under the read lock, called only from background threads.
- Driver commands:
  - `tool <kind> [folder]`, `toolwait`;
  - `tooldump`, which writes groups, items as `[x]`/`[ ]` plus the name, and totals;
  - `toolcheck <name|all|none|group:<i>>`;
  - `toolset <minsize|kind|age|scope> <value>`;
  - `toolact`, which performs the primary action as if confirmed (background only);
  - `toolundo`, `toolclose`.

- [ ] **Step 1: Model test (RED):** `sidebar_has_tools_section`.
- [ ] **Step 2: Background check (RED):** index a temp root holding 1 MB, 30 MB and 200 MB sparse-free files. `tool large` then `toolset minsize 20000000` lists the 200 MB and 30 MB files in that order. `toolcheck all` + `toolact` moves both into `FERRITE_TRASH_DIR`, after which `toolundo` puts them back (checked with `ls`).
- [ ] **Step 3:** Implement until it passes, then run the full suite.
- [ ] **Step 4:** Commit `feat(app): Tools sidebar section and Large Files window`.

### Task 7: Free Up Space, Duplicates, Tidy Downloads and Empty Trash in the app

**Files:** Modify `ui/disk_tools.rs`, `ui/tool_window.rs`, `ui/menu.rs` (File ▸ Empty Trash…, ⇧⌘⌫), `ui/window.rs` (validate/route `emptyTrash:`) and `ui/testdriver.rs` (`emptytrash confirm`).

**Interfaces:**
- **Free Up Space:**
  - Categories appear as groups, titled "Developer caches — 2.1 GB". *Safe to clear* comes first, then *Your call*, with each category's default ticks.
  - The summary shows the reclaimable total, plus the snapshot note when there is one.
  - The disk phase fills in private sizes, duplicates, unused apps and existence checks.
- **Duplicates:** one group per set ("3 copies · 45 MB each"). The kept copy is unticked and marked "Keep" in Detail.
- **Tidy Downloads:**
  - Groups are destination folders, and Detail shows "→ Images".
  - The primary button is **Tidy** and needs no confirmation (it only moves files within Downloads). **Undo Tidy** reverses it.
  - `FERRITE_DOWNLOADS` overrides `~/Downloads` for tests.
- **Move to Trash:**
  - A confirmation names the count and reclaimable size ("Move 14 items (2.3 GB) to the Trash? You can put them back.").
  - The run is the Task 2 executor. Skipped items show in a follow-up alert.
  - The batch is recorded in the cleanup history (`FERRITE_TOOLS_DIR` or `~/Library/Application Support/Ferrite/cleanup-history.json`). ⌘Z in the tool window puts it back.
- **Empty Trash…:** a sheet shows the item count and the space it frees, and says "This can't be undone." It empties `trash_dirs`, or only `FERRITE_TRASH_DIR` in background mode, and drops history entries for emptied items.

- [ ] **Step 1: Background checks (RED):**
  - Free Up Space on a temp root lists a `.dmg` older than 7 days (ticked) and an old download (unticked). `toolact` trashes only the ticked item.
  - Duplicates on three identical files and one same-size different file gives one group of three, with one copy unticked. `toolact` leaves exactly one copy.
  - Tidy on a temp Downloads with `a.jpg`, `b.pdf`, `c.crdownload` and an existing `Images/a.jpg` moves `a.jpg` to `Images/a 2.jpg` and `b.pdf` to `Documents/`, and leaves `c.crdownload`. `toolundo` restores everything and removes the empty `Documents`.
  - `emptytrash confirm` with `FERRITE_TRASH_DIR` set empties only that folder.
- [ ] **Step 2:** Implement until the checks pass, then run the full suite.
- [ ] **Step 3:** Commit `feat(app): Free Up Space, Duplicates, Tidy Downloads, Empty Trash`.

### Task 8: Memory check and benchmark comparison (no snapshot branch)

- [ ] **Step 1:** Driver memory run: idle (60 s), then open and close every tool on a temp root, then idle again. Footprint after closing must be within 5 MB of idle.
- [ ] **Step 2:** Run `scripts/bench.sh` with `BENCH_OUT=/private/tmp/claude-501/…`. Use a scratch copy that skips the Finder-window timing, so no Finder windows open. Point `FERRITE_INDEX_DIR` at an APFS clone (`cp -c`) of the real index folder, so the real index is never rewritten. Compare idle memory and launch time with `docs/perf/bench-m2.md`, flagging idle growth over 20 MB or launch more than 25% slower. **Do not create `bench-m3`; the owner decides that.**
- [ ] **Step 3:** Commit any fixes. Record the numbers in the hand-back report.

---

## Calls the builder made (owner may override)

1. **One generic tool window per tool**, opened from a new sidebar **Tools** section that adds Duplicates to the spec's three items. Finder has no Tools menu, so there's no menu entry beyond File ▸ Empty Trash….
2. **Large Files** ranks by *local allocated* bytes (spec §5.8). Cloud-only files are left out. Packages (apps, photo libraries) count as single items. `/System`, `/usr`, `/private`, `/bin`, `/sbin`, `/dev` and the Trash folders are excluded, while `~/Library` and `/Library` are included. The default threshold is 100 MB, and the list is capped at 500 rows.
3. **Free Up Space thresholds** are in the table in Task 4. These are the builder's choices except where the spec gives them: 90 days for downloads, 6 months for apps, "opt-in per item" for Cargo `target/`.
4. **Reclaimable for folders** (caches, `target/`) is the index's allocated rollup. Clone-shared bytes *inside* a folder aren't subtracted, because that would mean a `getattrlist` per file. Files use the private size.
5. **Duplicates keep the oldest created copy by default**, then the shortest path. Hard links are collapsed. APFS clones are listed, but their reclaimable size is their (near-zero) private size.
6. **Cleanup history** is a separate, persistent 500-item list with **Put Back** (spec "restore from Trash"). ⌘Z inside a tool window is Put Back. *(Changed while building: cleanups don't also go on the browser's ⌘Z log, because two undo paths for the same items would restore twice and fail the second time.)*
7. **Tidy Downloads** moves top-level files and packages only, never folders. Apps go to Installers. Undo removes only kind folders that Tidy created and that are still empty.
8. **Empty Trash** is in File ▸ Empty Trash… (⇧⌘⌫, as in Finder) and in every tool window's footer. There's no Trash sidebar item: Finder doesn't have one, and the Dock's Trash covers browsing.
9. ~~Treemap: later.~~ **Owner chose v1:** see "Added after owner review" below.
10. **Background safety:** with `FERRITE_BACKGROUND=1`, trashing goes to `FERRITE_TRASH_DIR` when set, and Empty Trash refuses unless it's set.

## Open questions for the owner

- ~~Duplicates ticked by default in Free Up Space?~~ **Owner answered: they start unticked.** Done.
- ~~Treemap in v1?~~ **Owner answered: yes.** Done (below).

## Added after owner review

### Task 9: Large Files map (one ring; replaced the first treemap after owner review)
- **Pure, tested parts in disktools** (`ring_layout`, `ring_hit`, `ring_children`):
  - one arc per child, angle proportional to bytes on disk, largest first, clockwise from 12 o'clock;
  - 1.6° gaps between arcs;
  - children under 2% merge into a grey "Other (N items)" (only when two or more would);
  - zero sizes are ignored, and a single child gets the full ring;
  - hit-testing works by angle and radius, with exact boundaries.
- **Drawing:** one custom view with rounded ends and a soft glow, using system colors so it adapts to light and dark mode. Colors follow the name, bumped to a free color when two segments of one ring would match.
- **The center** shows the folder (name, size, its share of the disk). At a volume's top it shows statfs's Used instead of the summed folder sizes, which over-count APFS clones and hard links. Hovering a segment shows that item.
- **Clicks:**
  - a folder segment opens that folder, with a short sweep animation;
  - a file is picked for the main button and selected in the list;
  - "Other" lists its items beside the ring;
  - the center or Up goes up one level.
- **Stat cards:** Used / Free / Total at a volume's top; Size / Items / Largest item in a folder.
- **The segment list** has a color dot, middle-truncated name, size and %. Clicking a row does the same as clicking its segment; right-click offers Reveal in Ferrite and Move to Trash, through the same checks and Put Back as the list.
- **Driver:** `ringdump`, `ringclick <name|Other|center>`, `ringup`, `ringtrash`. `toolcellcheck` also covers the ring's list and cards.
- **Builder's call:** the segment list is always beside the ring, since the window's minimum width of 720 pt leaves room. It is never placed under it.

### Task 10: Text never overflows (owner bug)
- Name cells use Auto Layout with a middle-truncating label, and every cell clips.
- Dates have their own sortable Date Modified column.
- Driver `toolcellcheck <pt>` squeezes the window and its columns and reports anything outside its column or the window. It passes on 220-character names in all four tools.

### Task 11: No runaway indexer (owner bug)
- **Events vs. history.** Dropped FSEvents (must-scan on the root, kernel/user dropped) now mean a *deferred refresh*, not lost history. Nothing ever deletes the index to rebuild it.
- **When a refresh starts.** `decide_refresh` waits for 60 s of quiet and allows at most one refresh per 6 h (1 h after lost history). The last refresh time is kept in the meta sidecar.
- **How a refresh runs.** It builds a new file while the old index answers, then swaps it in.
- **The helper process:**
  - background CPU priority with utility-tier disk I/O;
  - threads capped at the efficiency-core count;
  - an exclusive `.lock`, so a second build reports busy and the app reuses the result;
  - it exits if Ferrite dies.
- `~/.Trash` and `/.Trashes` track sizes only.

### Task 12: Second owner review (progress, Move to Trash, permission errors)
- **Results stream in.** A spinner and "Scanning… N items · Ns" show while busy; when done, "Found N items in X s", timed from the first request.
- **The main button acts on the chosen items** (ticks, else the list selection, else the map pick). Its title carries the count, and it's disabled when nothing is chosen. Windows fit the screen; Large Files' minimum width is 720 pt.
- **Permission errors:** items in iCloud folders the File Provider ignores can't be moved by NSFileManager's fallback rename (EPERM). These go through Finder's own trash instead (Apple Events, one-time consent). Root-owned items offer Authenticate…. The failure alert is grouped and capped.

**Not in this milestone:** automatic Tidy rules ("tidy daily") and network volumes in disk tools (M4).
