# Ferrite Milestone 2 — Whole-Disk Index and Instant Search Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Type part of a file name, or a phrase like "pdfs over 5 mb from last week", and get results from the whole Mac in well under 100 ms. Also in this milestone: folder sizes, Recents, tag and saved searches, a ⌥Space quick-search panel, and Full Disk Access onboarding.

**Architecture:** Two new crates without AppKit.
- `index` scans every volume in parallel with `fs_core::read_dir_bulk` and writes a compact columnar file in depth-first order, so every folder's subtree is one contiguous range. It memory-maps that file read-only and keeps it current from a whole-volume FSEvents stream, using a small in-memory overlay of re-scanned folders.
- `query` parses plain English into filter chips and scans the mapped name column in parallel with SIMD substring search.

The app owns one `IndexService` on a background thread. The search UI, Recents, folder sizes and the quick panel all read from it.

**Tech Stack:** Rust 1.100, existing workspace crates, memmap2 0.9.12, rayon 1.12, memchr 2.8, unicode-normalization 0.1, objc2-core-services 0.3.2 (FSEvents), objc2 / objc2-app-kit 0.3.2, the Carbon `RegisterEventHotKey` API (FFI) for the hotkey.

**Spec:** `docs/superpowers/specs/2026-11-30-ferrite-design.md` §5.2, §5.8 ("Default search scope", "Memory vs speed", cloud-aware), and goals 4 and 8 (Recents).

**Measured, not assumed:** the data volume has about 18.1 M inodes (`df -i`, 2026-11-30), not the spec's ~2 M. That drives the storage decision below.

## Global Constraints

- **Memory:** idle footprint ≤ 100 MB (`footprint`, one window, 60 s after launch) **with the index loaded**. The index lives in a read-only memory-mapped file, so clean file pages don't count against the footprint. Nothing proportional to the file count is kept on the heap except the overlay and the result set. *(Ruling: this replaces the spec's "name column stays resident". At 18 M entries, a resident column would be hundreds of MB.)*
- **Speed:** a name query over the whole index returns its first ranked page in < 100 ms with a warm page cache, and < 500 ms right after launch (cold). Catch-up on relaunch < 2 s typical.
- **Index file:** `~/Library/Application Support/Ferrite/index-<volume-uuid>.fidx`, one per volume, little-endian, with a versioned header. A wrong magic, version or UUID, or a size mismatch, means discard and rescan. It must never crash.
- **What's indexed:** all metadata (name, parent, kind, size, allocated size, created/modified/added, flags), never file contents.
  - Excluded from indexing entirely: `/System/Volumes/Data/.Spotlight-V100`, `/private/var/vm`, `/dev`, `.MobileBackups`, Time Machine snapshots, and network volumes (opt-in comes in M4).
- **What search shows by default** (spec §5.8). Excluded unless "Include system & library files" is on:
  - package and app bundle contents, `~/Library`, `/System`, `/Library`, `/private`, `/usr`
  - folders named `node_modules`, `target`, `.git`, `DerivedData`, `__pycache__`, `.venv`
  - hidden items (dotfiles, `UF_HIDDEN`) unless the window's hidden-files toggle is on
- **Cloud-only files:** indexed and searchable, shown with the cloud badge. Their contents and xattrs are never read (the source filter skips them).
- **Units:** sizes are decimal (1 MB = 1,000,000 bytes), as MacEx does. "Last week" means the previous calendar week (Monday–Sunday, local time).
- **Background testing only:** use `scripts/bgtest.sh` and background screenshots, and never activate apps or leave windows on screen.
- **Main thread:** never scans, queries or rolls up sizes. Results arrive through `ui::content::in_background`.
- **Must keep working:** all M1 behaviour, `cargo clippy --workspace --all-targets -D warnings` clean, and the full test suite green.

## Review Focus

1. **A file in the results is renamed, moved or deleted before you open it.** Opening it must show "The item can't be found" and drop it from the results, not crash or open the wrong file. Covered by Task 6 `stale_result_open_reports_missing` (background driver).
2. **A volume is unmounted while its entries are in the index or the results.** Its results must disappear and its index must stop updating. Covered by Task 5 `unmount_drops_volume_results`.
3. **FSEvents history is lost**: event ID invalid after a reboot, `kFSEventStreamEventFlagMustScanSubDirs`, or `HistoryDone` with a UUID change. The index must rescan the affected subtree (or everything), never stay silently stale. Covered by Task 3 `must_scan_subdirs_rescans_subtree` and `uuid_change_forces_full_rescan`.
4. **A corrupt, truncated or older-version index file** must be discarded and rescanned with no crash. Covered by Task 1 `open_rejects_*`.
5. **Queries with odd input**: regex metacharacters (`a.b*`), emoji, NFD vs NFC accents ("cafe\u{301}" must match "café"), a 300-character query, an empty query with only chips, and whitespace-only. Covered by Task 4 `matcher_odd_inputs`.

---

## File Structure

```
crates/index/src/
  lib.rs        pub API: Index, IndexStatus, EntryId, Entry view, open/scan/update
  format.rs     on-disk header + column layout, writer, mmap reader, validation
  scan.rs       parallel DFS scanner (rayon over directories, read_dir_bulk), exclusions, size rollup
  overlay.rs    re-scanned folders, tombstones, size deltas; merged view helpers
  watch.rs      whole-volume FSEvents stream with event-id resume; produces DirChanged/MustRescan
  volumes.rs    local volume list with UUIDs (NSURLVolumeUUIDStringKey), mount/unmount tracking
crates/index/tests/  format.rs scan.rs overlay.rs (temp trees)
crates/query/src/
  lib.rs        Query, Chip, parse(), search()
  parse.rs      plain English → chips + name terms
  matcher.rs    parallel scan of folded names, filters, ranking, top-k
crates/query/tests/  parse.rs matcher.rs
crates/app/src/ui/
  index_service.rs  background owner of Index: load/scan/catch-up, status, query API, FDA check
  search_bar.rs     chip row + scope toggle ("This Mac" / folder) + "Include system & library files"
  results.rs        search results in the list view (Location column), stale handling
  quick_panel.rs    ⌥Space floating panel + Carbon hotkey FFI
  saved_searches.rs  persistence + sidebar section
scripts/bench.sh  extended with index and whole-disk search timings
```

---

### Task 1: Index file format, writer, validated mmap reader

**Files:** Create `crates/index/{Cargo.toml,src/lib.rs,src/format.rs}` and `crates/index/tests/format.rs`. Add `memmap2`, `unicode-normalization` and `rayon` to the workspace deps.

**Interfaces — Produces:**
- `pub type EntryId = u32;` The index of an entry in DFS preorder. Root is 0.
- Column layout (one `Vec` per column in memory, contiguous sections on disk, each 8-byte aligned):
  - `parent: u32`, `subtree_end: u32` (exclusive; for files = id+1), `flags: u8` (fs_core EntryFlags bits), `kind: u8`
  - `size: u64`, `alloc_kb: u32` (allocated size in 4 KiB units), `rollup_size: u64` (for folders: total logical size; files = size), `rollup_alloc_kb: u64`
  - `mtime: u32`, `ctime: u32`, `added: u32` (seconds since 2001-01-01 UTC, 0 = unknown)
  - `name_off: u32`, `name_len: u16` into `names` (original UTF-8 bytes)
  - `folded_off: u32` into `folded`. The folded name is NFC, then lowercase, then diacritics stripped, so "Café" → "cafe". A name whose folded form equals its original bytes points `folded_off` into `names` and sets a high bit.
- `pub struct Header { magic: [u8;8] = *b"FERRIDX1", version: u32 = 1, volume_uuid: [u8;16], root_path: String (len-prefixed), last_event_id: u64, created_unix: u64, count: u32, section offsets/lengths }`
- `pub struct IndexBuilder` with `fn push_dir_children(&mut self, …)`, used by the scanner, then `fn finish(self) -> IndexData`.
- `pub struct IndexData` (owned columns, used in tests and while scanning) and `pub struct MappedIndex` (`memmap2::Mmap` plus parsed header and typed column slices). Both implement `trait Columns { fn len(&self) -> u32; fn name(&self, id) -> &str; fn folded(&self, id) -> &[u8]; fn parent(&self, id) -> Option<EntryId>; fn subtree(&self, id) -> Range<u32>; fn flags(&self,id)->EntryFlags; fn kind(&self,id)->Kind; fn size/rollup_size/alloc/rollup_alloc/mtime/ctime/added(&self,id) }`.
- `pub fn write(data: &IndexData, header: &Header, path: &Path) -> io::Result<()>`. It writes to `path.tmp`, then renames it into place.
- `pub fn open(path: &Path, expected_uuid: [u8;16]) -> Result<MappedIndex, OpenError>`, with `OpenError::{Missing, BadMagic, Version(u32), UuidMismatch, Truncated, Io}`.
- `pub fn path_of(c: &impl Columns, id) -> PathBuf` (root path + parent walk), and `pub fn lookup(c: &impl Columns, path: &Path) -> Option<EntryId>`. `lookup` descends one component at a time, binary-searching each folder's children, which are stored sorted by raw name bytes.

- [ ] **Step 1: Write failing tests** in `tests/format.rs`. Each builds `IndexData` by hand for a small tree (`/r`, `/r/a/`, `/r/a/x.txt`, `/r/a/Café.PDF`, `/r/b/`):
  - `roundtrip_columns`: write, open, then every column is equal.
  - `subtree_ranges_are_contiguous`: `subtree(a)` covers exactly x.txt and Café.PDF.
  - `path_and_lookup_roundtrip` for every id.
  - `folded_name_strips_case_and_accents`: Café.PDF → "cafe.pdf". `x.txt` shares its bytes with `names`.
  - `rollup_sizes`: folder a has rollup = 7 + 9 when the files are 7 and 9 bytes.
  - `open_rejects_bad_magic`, `open_rejects_old_version`, `open_rejects_uuid_mismatch`, `open_rejects_truncated`: write a valid file, damage it, and get the matching `OpenError` with no panic.
  - `write_is_atomic`: a leftover `path.tmp` from a crashed write is ignored, and the old file stays readable.
- [ ] **Step 2:** Run `cargo nextest run -p index` and confirm it FAILS.
- [ ] **Step 3: Implement.** Use `bytemuck`-free manual `from_le_bytes` slicing over the mmap, with every section bounds-checked against the file length in `open`. Fold names with `unicode-normalization` (`nfd()`), drop `Mn` combining marks, then `to_lowercase()`.
- [ ] **Step 4:** Run the tests and confirm they PASS.
- [ ] **Step 5:** Commit `feat(index): columnar index file format with validated mmap reader`.

### Task 2: Parallel whole-volume scanner + memory/speed checkpoint

**Files:** Create `crates/index/src/scan.rs` and `crates/index/tests/scan.rs`. Create `crates/index/src/bin/ferrite-index-probe.rs`, a dev tool that scans a path, writes the file and prints stats.

**Interfaces:**
- Consumes `fs_core::read_dir_bulk` (M1), `IndexBuilder`, and `write`.
- Produces:
  - `pub struct ScanOptions { pub root: PathBuf, pub exclude: Vec<PathBuf>, pub one_volume: bool }` with `ScanOptions::for_volume(root) -> Self`, which fills in the Global Constraints exclusions.
  - `pub struct ScanProgress { pub entries: AtomicU64, pub cancelled: AtomicBool }`
  - `pub fn scan(opts: &ScanOptions, progress: &ScanProgress) -> Result<IndexData, ScanError>`:
    - Reads directories in parallel (rayon `scope`, with each directory a task).
    - Collects children per directory, then assembles DFS preorder in a single pass, sorting children by raw name bytes.
    - Computes `subtree_end` and the rollups bottom-up.
    - Doesn't cross into other volumes (compares `dev`) when `one_volume`.
    - Treats unreadable directories (`PermissionDenied`) as empty and counts them in `ScanStats.denied`.
    - Never follows symlinks.

- [ ] **Step 1: Write failing tests** (temp trees):
  - `scan_matches_tree`: 3 levels, about 50 entries. Names, parents, rollups and `subtree_end` are correct, and the result equals a sequential reference walk written in the test with `std::fs`.
  - `scan_skips_excluded_and_symlink_targets`.
  - `scan_counts_denied_dirs`: a mode-000 directory is listed with no children, and `denied` is 1.
  - `scan_cancel_returns_error`.
- [ ] **Step 2:** Run the tests and confirm FAIL. **Step 3:** Implement. **Step 4:** Run and confirm PASS.
- [ ] **Step 5: Checkpoint (real disk).** Run `cargo run --release -p index --bin ferrite-index-probe -- / /tmp/claude-501/probe.fidx` in the background. Record: entries, scan time, file size, the probe's own peak footprint during the scan, and the footprint after `open()` plus a cold and a warm full-name scan. Write all of it to `docs/perf/m2-index-probe.md`.
  - **Stop and ask the owner if** the scan takes more than 10 minutes, the file is over 2 GB, or the mapped-and-queried footprint (excluding clean file pages) is over 60 MB. The architecture would need rethinking, for example a narrower default scope.
- [ ] **Step 6:** Commit `feat(index): parallel scanner with size rollup; real-disk probe`.

### Task 3: Live updates — overlay, FSEvents watcher, resume, rescan rules

**Files:** Create `crates/index/src/{overlay.rs,watch.rs,volumes.rs}`, `crates/index/tests/overlay.rs`, and `crates/index/tests/watch.rs` (`#[ignore]`d live FSEvents tests, run in background).

**Interfaces — Produces:**
- `pub struct Overlay`, which holds:
  - `dirs: HashMap<EntryId /*base dir*/, Vec<OverlayEntry>>`, a fresh listing that replaces that folder's base children;
  - `new_dirs: HashMap<PathBuf, Vec<OverlayEntry>>`, folders that don't exist in the base;
  - `removed: RoaringBitmap`-like `Vec<u64>` bitset over base ids (whole subtree removed);
  - `size_delta: HashMap<EntryId, (i64 /*logical*/, i64 /*alloc kb*/)>`.
- `pub struct Index { base: MappedIndex, overlay: Overlay, status: IndexStatus }`, with:
  - `apply_dir_listing(&mut self, dir: &Path, listing: Vec<fs_core::Entry>)`: replaces the children, marks vanished subfolders removed, adds new subfolders to a `pending_scan` list, and propagates size deltas to every ancestor.
  - `fn rescan_subtree(&mut self, dir: &Path)`
  - `fn needs_compaction(&self) -> bool`: true when the overlay holds more than 200,000 entries or is more than 7 days old.
  - Merged accessors `children(dir_path) -> Vec<EntryView>` and `rollup_size(path) -> Option<(u64,u64)>`.
- `pub enum WatchEvent { DirChanged(PathBuf), MustRescan(PathBuf), HistoryLost, RootChanged }`
- `pub struct VolumeWatcher` with `fn start(root: &Path, since: u64 /*event id*/, tx: Sender<WatchEvent>) -> Self` and `fn last_event_id(&self) -> u64`.
  - It uses one FSEvents stream per volume with `FileEvents | NoDefer | WatchRoot` and 0.5 s latency, delivered on a serial dispatch queue.
  - Paths collapse to their parent folders and are de-duplicated per batch.
  - `kFSEventStreamEventFlagMustScanSubDirs` gives `MustRescan(path)`; `HistoryDone` together with `EventIdsWrapped` gives `HistoryLost`.
  - Drop drains the queue before freeing context (the M1 watcher lesson).
- `pub fn volume_uuid(root: &Path) -> Option<[u8;16]>`, from `NSURLVolumeUUIDStringKey`.

- [ ] **Step 1: Write failing tests:**
  - `apply_listing_adds_and_removes`: re-list a folder after adding y and deleting x. Merged children equal the new listing, and the parent rollup changes by the size delta all the way to the root.
  - `removed_subfolder_hidden_from_merged_view`.
  - `new_subfolder_queued_for_scan`.
  - `must_scan_subdirs_rescans_subtree` (pure: feed `MustRescan`, and `rescan_subtree` replaces the overlay for it).
  - `uuid_change_forces_full_rescan`: opening with a different UUID gives `OpenError::UuidMismatch` → scan.
  - `compaction_threshold`.
  - Live, `#[ignore]`: `live_event_reaches_overlay`, which creates a file in a temp folder under a watched root and sees `DirChanged` within 2 s.
- [ ] **Step 2–4:** Fail, then implement, then pass. Run the live tests with `--run-ignored only`.
- [ ] **Step 5:** Commit `feat(index): overlay, volume FSEvents watcher with resume`.

### Task 4: Query — plain-English chips and the parallel matcher

**Files:** Create `crates/query/{Cargo.toml,src/lib.rs,src/parse.rs,src/matcher.rs}` and `crates/query/tests/{parse.rs,matcher.rs}`.

**Interfaces — Produces:**
- `pub enum Chip`:
  - `Kind(fs_core::Kind)`, `Ext(String)`
  - `SizeOver(u64)`, `SizeUnder(u64)`, `SizeBetween(u64,u64)`
  - `Date { field: DateField /*Modified|Created|Added*/, range: (i64,i64) /*unix secs, half-open*/ }`
  - `Within(PathBuf)`, `Source(String)`, `Tag(String)`
- `pub struct Query { pub terms: Vec<String> /*folded*/, pub chips: Vec<Chip>, pub include_system: bool, pub show_hidden: bool, pub scope: Option<PathBuf> }`
- `pub fn parse(input: &str, now: chrono-free i64 unix, tz_offset_secs: i32, home: &Path) -> Query`. Words it recognizes become chips; everything else becomes name terms. A chip's text can be removed with `Query::remove_chip(i)`, and `Chip::label()` gives the text for the chip.
- `pub struct Hit { pub id: EntryId, pub score: u32 }` and `pub struct Results { pub hits: Vec<Hit> /*ranked, ≤ limit*/, pub total: usize, pub elapsed: Duration }`
- `pub fn search(index: &impl Columns, overlay: &Overlay, q: &Query, limit: usize, cancel: &AtomicBool) -> Results`:
  - Scans the scope's subtree range (or everything) in parallel chunks of 64 Ki ids.
  - Skips default-excluded subtrees by jumping straight to `subtree_end`.
  - Matches every term in the folded name with `memchr::memmem::Finder`.
  - Applies chips.
  - Keeps a per-chunk top-k with a ranking of exact name > prefix > word-boundary > substring. Ties go to the newer modified date, then the shallower path.
  - Includes overlay entries, and drops removed ids.

- [ ] **Step 1: Write failing tests.**
  - **`parse` table** (now = 2026-11-30 12:00 local, a Monday):
    - "pdfs over 5 mb" → `[Kind(Pdf), SizeOver(5_000_000)]`, terms `[]`
    - "invoice from last week" → terms `[invoice]` plus Modified in [2026-11-23 00:00, 2026-11-30 00:00)
    - "images in downloads" → `Kind(Image)` and `Within(~/Downloads)`
    - "budget .xlsx" and "ext:xlsx budget" → `Ext("xlsx")` plus terms `[budget]`
    - "between 10 and 50 mb" → `SizeBetween(10e6, 50e6)`
    - "added today", "created in august" (2026-08-01 to 2026-09-01), "before 2025"
    - "under 100kb" → `SizeUnder(100_000)`
    - "from github.com" → `Source("github.com")`
    - "tag:red" → `Tag("Red")`
    - "report 2024" stays plain terms: a bare year is ambiguous, so it isn't a date.
  - **`matcher` on a synthetic `IndexData`** of about 2,000 entries built in the test:
    - `ranks_exact_then_prefix_then_substring`
    - `scope_limits_to_subtree`
    - `default_excludes_library_node_modules_and_bundle_contents`
    - `include_system_shows_them`
    - `hidden_follow_toggle`
    - `size_and_date_chips_filter`
    - `overlay_entries_found_and_removed_ids_skipped`
    - `matcher_odd_inputs` (Review Focus 5)
    - `cancel_stops_early`
  - **Perf (`#[ignore]`)**: `search_2m_under_100ms`, a synthetic 2 M-entry `IndexData` with the query "file1234"; assert the warm query takes < 100 ms in release.
- [ ] **Step 2–4:** Fail, then implement, then pass (plus the perf test in release).
- [ ] **Step 5:** Commit `feat(query): plain-English chips and parallel ranked matcher`.

### Task 5: IndexService in the app; Full Disk Access onboarding; volumes

**Files:** Create `crates/app/src/ui/index_service.rs`. Modify `ui/app_delegate.rs`, `ui/pathbar.rs` (status text) and `ui/testdriver.rs` (`index` commands).

**Interfaces:**
- Consumes the `index` and `query` APIs.
- Produces `IndexService` (a singleton on a dedicated thread, which owns the `Index` per volume):
  - `fn start()`. On launch, for each local volume: `open` the file. If that works, resume FSEvents from `last_event_id` (catch-up). Otherwise run a full `scan` at `QOS_CLASS_UTILITY`, writing the file on completion.
  - Applies watcher events, compacting (rescan → write → swap mmap) when `needs_compaction`.
  - `fn status() -> IndexStatus { Ready{entries}, Indexing{entries_so_far}, Unavailable(reason) }`.
  - `fn query(q: Query, limit: usize, done: impl FnOnce(Vec<ResultRow>, usize /*total*/) + 'static)`. It runs off the main thread and cancels the previous query when a new one arrives. `ResultRow = fs_core::Entry`, materialized with its path.
  - `fn folder_size(path) -> Option<(u64 /*logical*/, u64 /*allocated*/)>`.
  - `fn recents(limit) -> Vec<Entry>`: files under Home outside the default exclusions, ordered by max(added, modified) newest first.
  - On `NSWorkspaceDidUnmountNotification`, drops that volume's index from queries. On mount, opens or scans it.
- Full Disk Access: `fn has_full_disk_access() -> bool` tries to open `~/Library/Containers/com.apple.stocks` or `/Library/Application Support/com.apple.TCC/TCC.db` for reading, and treats `EPERM` as no access. On first launch without access, a sheet says: "Ferrite needs Full Disk Access to search your whole Mac. Without it, some folders can't be indexed." Buttons are **Open System Settings** (`x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles`) and **Not Now**. The choice is remembered, and when access is granted later the protected folders are rescanned. In background mode the sheet is skipped and recorded instead.
- The status bar shows "Indexing… 1,234,567 items" while scanning.

- [ ] **Step 1: Background driver checks (RED first):**
  - `index status`, then `dump` → status present.
  - `search` in This Mac scope for a file created in a temp folder after launch → found within 2 s (live update).
  - `unmount_drops_volume_results`: mount a test DMG with a uniquely named file; search finds it; detach; search → gone.
- [ ] **Step 2:** Implement, then run the checks until they PASS. Run `cargo nextest run --workspace` and confirm PASS.
- [ ] **Step 3:** Commit `feat(app): index service, Full Disk Access onboarding, volume tracking`.

### Task 6: Search UI — chips, scope, results list, stale results

**Files:** Create `crates/app/src/ui/search_bar.rs` and `crates/app/src/ui/results.rs`. Modify `ui/window.rs` (search mode), `ui/list_view.rs` (flat results mode with Location column) and `ui/toolbar.rs`.

**Interfaces:**
- **Typing in the toolbar search field** (debounced 60 ms) runs `query::parse` and then `IndexService::query`. *(This replaces M1's current-folder filter.)*
- **A search bar appears under the toolbar** while searching:
  - scope buttons **This Mac** / **"<folder name>"** (Finder's layout; defaults to This Mac);
  - a chip row with one rounded button per `Chip`, each with an × that removes the chip and re-runs the query;
  - a **Filters** popover offering the same chips by mouse;
  - an **Include system & library files** checkbox;
  - result count text: "1,234 results in 23 ms".
- **Results show in the list view in flat mode:**
  - columns Name, Location (parent path, middle-truncated), Date Modified, Size, Kind;
  - icon and gallery views also work on results;
  - double-click or ⌘↓ opens; "Show in Enclosing Folder" (⌘R) leaves search and selects the item;
  - drag out, Quick Look and right-click all work as normal.
- **Stale results:** before opening, renaming or dragging a result, check it still exists. If it doesn't, show "The item “x” can't be found." and remove the row.
- **Escape, or clearing the field,** returns to the folder view with the previous selection.

- [ ] **Step 1: Background checks (RED first)**, using new driver commands `searchmac <text>`, `chips`, `removechip <i>`, `scope mac|folder`:
  - "pdfs over 5 mb" gives the chips [PDF, > 5 MB], and every result is a PDF over 5 MB (checked by `stat` from the shell).
  - Removing the size chip widens the results.
  - Folder scope limits results to the subtree.
  - `stale_result_open_reports_missing`: delete a result file from the shell, then open it → row removed, `opened` empty.
  - Screenshot: the chip row and results with the Location column.
- [ ] **Step 2:** Implement, run the checks until PASS, and run the full suite.
- [ ] **Step 3:** Commit `feat(app): whole-disk search UI with chips, scope and results`.

### Task 7: Folder sizes, Recents, tags, saved searches

**Files:** Modify `ui/cell_render.rs` (folder size), `ui/list_view.rs` (sort folders by size), `ui/get_info.rs`, `ui/sidebar.rs` and `model/sidebar.rs` (Recents enabled, Tags selectable, Saved Searches section). Create `ui/saved_searches.rs`.

**Interfaces:**
- **Folder sizes:** the Size column shows `IndexService::folder_size` for folders (logical), and "--" while indexing. Sorting by size includes folders. Get Info shows "1.2 GB on disk (34,567 items)" for folders, with item count = subtree length.
- **Recents:** the sidebar item is enabled and shows `recents(200)` as a results list.
- **Tags:** selecting a sidebar tag shows the items with that tag. This uses Spotlight's `mdfind "kMDItemUserTags == '<name>'"` on a background thread *(ruling: tags aren't in the index, because reading an xattr per file during the scan would multiply scan time; Spotlight already indexes tags)*. If Spotlight returns nothing for a tag, the sidebar shows "No items".
- **Saved searches:**
  - "Save" in the search bar stores `{name, text, scope, include_system}` in NSUserDefaults `savedSearches`.
  - A "Saved Searches" sidebar section lists them; selecting one runs it.
  - "Remove from Sidebar" deletes it.

- [ ] **Step 1: Write failing model tests:**
  - `sidebar_saved_searches_section` (add/remove/persist JSON roundtrip in `model/sidebar.rs`)
  - `recents_order_and_exclusions` (in `index`, on synthetic data)
- [ ] **Step 2:** Background checks: the folder Size column shows a value that matches `du -sk`-style logical totals within 1% for a test tree; Recents lists a just-created file first; the Red tag lists a file tagged Red in the test.
- [ ] **Step 3:** Implement; run the tests, checks and full suite until PASS.
- [ ] **Step 4:** Commit `feat(app): folder sizes, Recents, tag and saved searches`.

### Task 8: ⌥Space quick-search panel

**Files:** Create `crates/app/src/ui/quick_panel.rs`. Modify `ui/app_delegate.rs`.

**Interfaces:**
- `hotkey::register(keycode: u32 = 49 /*Space*/, mods: u32 = optionKey) -> Result<(), OSStatus>` through Carbon `RegisterEventHotKey` and `InstallEventHandler`, declared `extern "C"` and linked to the Carbon framework. On failure (e.g. the shortcut is already taken), log it and show a one-time notice: "⌥Space is used by another app; change it in Settings (M5)".
- `QuickPanel`: a floating, non-activating `NSPanel` centered near the top, with a search field and a 10-row results table.
  - Typing runs the same query (This Mac scope).
  - ↑ ↓ move the selection; Return opens; ⌘Return shows in a Ferrite window; Esc or clicking outside closes.
  - Works when no Ferrite window is open.
- In background mode, `register` is skipped. The panel can be opened by the driver command `quickpanel <text>`, which dumps the panel's results.

- [ ] **Step 1:** Background check (RED first): `quickpanel invoice` dumps ≥ 1 result for a test file named `ferrite-test-invoice.pdf` created in a temp folder.
- [ ] **Step 2:** Implement; run the check and full suite until PASS. Note in the ledger that the real ⌥Space press needs the owner to try it.
- [ ] **Step 3:** Commit `feat(app): ⌥Space quick-search panel`.

### Task 9: Benchmark snapshot `bench-m2` and comparison with `bench-m1`

**Files:** Modify `scripts/bench.sh` and create `docs/perf/bench-m2.md`.

- [ ] **Step 1:** Extend `bench.sh` with:
  - index entries and file size;
  - full-scan time (from the probe) and catch-up-on-relaunch time;
  - whole-disk search, measured in Ferrite through the driver `searchmac` from keystroke to results, for "invoice", "pdfs over 5 mb" and a 1-character query "a", versus `mdfind -name` / `mdfind 'kMDItemContentTypeTree == com.adobe.pdf && kMDItemFSSize > 5000000'`;
  - footprint idle (index loaded), after a whole-disk search, and with the quick panel open.
  
  Every run happens in the background, and Finder windows are counted before and after.
- [ ] **Step 2:** Run it and save `docs/perf/bench-m2.md` with an "M1 → M2" column for every row shared with `bench-m1`. **If idle memory grew more than 20 MB or any shared timing got more than 25% slower, flag it to the owner with the cause** (per the owner's snapshot rule).
- [ ] **Step 3:** Commit on `main` with `bench: M2 snapshot`, then create branch `bench-m2` at that commit. Never move `bench-m1`.

---

**Not in this milestone:**
- Searching inside file contents, OCR, and meaning-style search (the query has a matcher list so they can be added later).
- Disk tools (M3), network (M4), and a settings window for the hotkey (M5).
