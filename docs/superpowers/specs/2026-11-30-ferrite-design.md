# Ferrite — a fast, Finder-like file manager for macOS, written in Rust

*Design doc · 2026-11-30 · "Ferrite" is a working name (builder's call, rename freely)*

## 1. Intent and the why

The owner uses macOS Finder daily and is frustrated mainly by **search**: looking for a file by
name or by type takes too long to return results. They want a replacement that:

- looks and behaves like Finder, so there is nothing to relearn;
- responds faster overall and uses less memory when idle (the reason for Rust);
- finds files by name and type near-instantly;
- adds the disk-space and network tools they liked in MacEx (https://macex.app/).

Success, in the owner's terms: typing part of a file name or picking a file type shows results
immediately, across the whole disk, and the app feels at least as snappy as Finder everywhere else.

## 2. Goals, non-goals, anti-goals

**Goals (v1)**
1. Finder-like browser: windows, sidebar, toolbar, path bar, **icon / list / gallery** views,
   switchable per window (⌘1 / ⌘2 / ⌘3 as in Finder; ⌘4 reserved for a later column view).
2. **Show hidden files** toggle (⇧⌘. like Finder), per window, remembered.
3. **Multiple windows**, with drag and drop of files between them (and to/from other apps).
4. **Instant search** by name and type across the whole disk, with smart filters (§5.2).
5. **Disk tools** modelled on MacEx: folder sizes, large-file finder, Free Up Space,
   duplicates, Tidy Downloads (§5.3).
6. **Network servers**: Connect to Server, saved servers in the sidebar, discovered servers (§5.4).
7. A clean app icon (§5.6).
8. **Everyday Finder features the owner uses** (owner confirmed all of these):
   - **Recents**, a sidebar item. It's built from the index, ordered by date last opened
     (`kMDItemLastUsedDate` where available), then by date added or modified.
   - **iCloud Drive** in the sidebar, pointing at `~/Library/Mobile Documents/com~apple~CloudDocs`,
     with the cloud-aware behaviour in §5.8.
   - **AirDrop**, through the Share menu (`NSSharingService` AirDrop) plus an AirDrop sidebar item
     that opens the share picker for the selection.
   - **Tag colors** shown on items in every view and in the sidebar's Tags section. They're read
     from `com.apple.metadata:_kMDItemUserTags`, and the index includes tags so they can be
     searched as `tag:red`. Adding and removing tags through the context menu is included too,
     since it's the same xattr.
   - **Quick Actions and Services** in the right-click menu. That covers the system Services
     menu through `NSServicesMenuRequestor`, plus the share extensions. Third-party Finder Sync
     extension badges and menus can't be hosted, so they're out of scope.
   - **Compress** to `.zip` (Finder-compatible, the same as `ditto -c -k --sequesterRsrc
     --keepParent`), and double-click to expand a zip.
   - **Get Info editing**: rename, tags, comments, "Hide extension", **permissions** (POSIX
     owner, group and other, with an admin prompt when it's needed) and **Open with →
     Change All…**, which sets the default app for that type through
     `LSSetDefaultRoleHandlerForContentType`.

**Non-goals (v1; possible later)**
- Semantic / "meaning" search (e.g. EmbeddingGemma as DigUp does). Owner: "good enough for now,
  could add later" — the index design must leave room for it (§5.2, extension points).
- Content (inside-file) search and OCR.
- Column view, tabs, dual-pane split, batch rename, archive formats beyond zip, terminal/git
  integration, workspaces. (Seen in FileOctopus/FileOS/MacEx; nice, but not asked for.)
- Replacing Finder as the system default file browser; Desktop drawing.
- Mac App Store distribution (sandboxing would break Full Disk Access + whole-disk indexing).

**Anti-goals (would be failure even if it "works")**
- Search that is not clearly faster than Finder for name/type queries.
- Idle memory that rivals or exceeds Finder's.
- A look that feels like a web page or a non-native imitation of Finder.
- Any destructive action without a preview and an undo path. Cleanup always goes to **Trash**,
  and the only permanent delete is an explicit, confirmed Empty Trash. File moves never
  silently overwrite.

## 3. Constraints

- **Language: Rust.** UI: native AppKit driven from Rust via the `objc2` family of crates
  (`objc2`, `objc2-foundation`, `objc2-app-kit`, `objc2-quick-look-ui`, `block2`, etc.).
  Owner chose this over a GPU-drawn Rust UI (gpui) and over Swift/Tauri.
- **Platform:** owner runs macOS 27.2 on Apple Silicon. Target macOS 15+ (builder's call),
  built as a Universal binary (aarch64 + x86_64 targets are installed).
- **Toolchain on the machine:** rustup (stable 1.100.1, first on PATH via `~/.zshrc`; Homebrew
  `rust` also present because `pake` depends on it), Xcode, `cargo-bundle`, `samply`,
  `hyperfine`, `cargo-nextest`, `bacon`.
- **Permissions:** whole-disk indexing needs **Full Disk Access**; the app must detect its absence
  and guide the user to System Settings, and work (indexing only accessible areas) without it.
- **Distribution:** personal use, outside the App Store, not sandboxed.
- **Signing (checked on the machine):** an "Apple Development" certificate is in the login
  keychain. Sign every dev build with it, using a fixed bundle ID, from milestone 1 onward. That
  keeps the code signature's identity the same across rebuilds, so Full Disk Access and Keychain
  grants survive. Ad-hoc signing would lose them on each build. Developer ID and notarization are
  not needed for personal use.
- **Cloud storage is in use (checked):** iCloud Drive syncs Desktop and Documents
  (`~/Desktop` is a File Provider domain), and OneDrive is mounted under `~/Library/CloudStorage`.
  Everything must be cloud-aware (§5.8).
- **DigUp** is installed but has no CLI or URL scheme, so it cannot be integrated; at most a
  "Search in DigUp" menu item that launches it. Not required.

## 4. Approaches considered

| Approach | Trade-off | Outcome |
|---|---|---|
| **A. Native AppKit from Rust (objc2)** | Real Finder controls, Quick Look, system drag & drop, dark mode/accent/Liquid Glass for free, lowest idle memory. Cost: verbose `unsafe` bridging, slower to build each screen. | **Chosen by owner.** |
| B. GPU-drawn Rust UI (gpui) | All-Rust, quick to build, very smooth. But imitates Finder rather than being it; drag to/from other apps, Quick Look, VoiceOver are manual and may never be quite right; higher idle memory. | Rejected: undercuts "looks like Finder" and inter-app drag. |
| C. Swift UI shell + Rust core | Easiest native UI. | Dropped: owner explicitly wants Rust instead of Swift. |
| D. Tauri / web UI | Fast to build. | Dropped: works against low idle memory and native look. |

For search there was one sensible approach (own index + FSEvents, §5.2): Spotlight (`mdfind`/
`NSMetadataQuery`) is the slow thing being replaced, and DigUp can't be called.

## 5. Design

### 5.1 Browser core

- **Window:** `NSWindow` with unified toolbar, `NSSplitViewController` (sidebar | content |
  optional preview pane). Sidebar = `NSOutlineView` in source-list style, sections:
  Favorites (editable, drag to add), Locations (volumes, mounted network shares), Network
  (saved + discovered servers), Saved Searches, Tools (Free Up Space, Large Files, Tidy Downloads).
- **Toolbar:** back/forward, view switcher (segmented: icon/list/gallery), group/sort menu,
  hidden-files toggle, action menu, search field, "Connect to Server" button. Path bar at bottom
  (`NSPathControl`), status bar with item count and free space.
- **Views:**
  - *List*: `NSOutlineView` (expandable folders like Finder), columns Name, Date Modified, Size,
    Kind, plus optional Date Added / Created. **Size column shows folder sizes** from the index.
  - *Icon*: `NSCollectionView`, adjustable icon size slider.
  - *Gallery*: large preview (Quick Look thumbnail / `QLThumbnailGenerator`) + filmstrip
    `NSCollectionView` + metadata sidebar.
  - All views are virtualized (only visible rows/cells materialize) so 100k-entry folders open
    instantly. Thumbnails generated lazily, async, with a bounded LRU cache.
- **Hidden files:** per-window toggle; when off, hide dotfiles and items with `UF_HIDDEN`
  (as Finder does). Remembered per window and globally as default.
- **Multiple windows & drag/drop:** ⌘N new window; windows remember location/view. Drag uses
  `NSPasteboardItem` with file URLs so it works with Finder and every other app. Semantics match
  Finder: same volume → move, different volume → copy, ⌥ forces copy, ⌘ forces move,
  ⌥⌘ makes alias/symlink. Spring-loaded folders on hover.
- **File operations:** copy/move/duplicate/rename/new folder/move to Trash
  (`NSFileManager trashItemAtURL` so "Put Back" works), Get Info panel, Open / Open With,
  Quick Look on Space (`QLPreviewPanel`), Copy Path, Reveal. Long copies run on a background
  queue with a progress window, cancel, and **conflict prompt (Keep Both / Replace / Skip)** —
  never silent overwrite. Undo (⌘Z) for move/rename/trash/new folder.
- **Folder watching:** open folders update live from the same FSEvents stream the index uses.

### 5.2 Search (the headline feature)

**Index.**
- A dedicated indexer thread builds a whole-disk index of **file-system metadata only**:
  name, parent, kind (from extension + UTType), size, allocated size, dates (created, modified,
  added), flags (hidden, package, symlink). No file contents.
- **Initial scan** uses `getattrlistbulk(2)` (much faster than `readdir`+`stat`), parallelized
  across directories (e.g. rayon work-stealing), skipping volumes the user excludes and
  pseudo-filesystems. Excluded by default: `/System/Volumes/Data/.Spotlight-V100`, `/private/var/vm`,
  Time Machine snapshots, `/dev`, network mounts (opt-in).
- **Storage:** compact columnar layout — a single names arena (UTF-8, NFD-normalized as on APFS
  plus a lowercase folded copy for matching), parent indices, and fixed-width metadata columns.
  Persisted to an index file under `~/Library/Application Support/Ferrite/` and **memory-mapped**,
  so idle resident memory stays low (pages are file-backed and reclaimable by the OS).
  Target: ≤ ~60 bytes/entry on disk.
- **Live updates:** FSEvents stream with file-level events (`kFSEventStreamCreateFlagFileEvents`)
  on all indexed volumes; changes are applied to an in-memory delta and compacted into the
  mapped file periodically. On launch, resume from the stored FSEvents event ID (`sinceWhen`)
  so the app catches up without rescanning; full rescan only if the history was purged
  (`MustScanSubDirs` / `HistoryDone` flags) or the volume UUID changed.
- **Folder sizes** are aggregated bottom-up in the index and kept current on change, so the
  list view and Large Files view never need a fresh disk walk.

**Query.**
- Substring/prefix match on the folded name column, scanned in parallel with SIMD
  (`memchr::memmem`), results streamed to the UI as they arrive, ranked: exact name >
  prefix > word-boundary > substring; recent/modified-date and shallow paths as tiebreakers.
- **Smart search (plain English → editable chips)**, as in MacEx / FileOctopus: the search field
  parses phrases into filter tokens shown as chips under the field, each removable/editable:
  - **Kind:** "pdfs", "images", "videos", "music", "documents", "apps", "folders", "archives",
    "installers", or explicit `.ext` / `ext:dmg`.
  - **Size:** "over 5 mb", "under 100kb", "larger than 1gb", "between 10 and 50 mb"
    (decimal units, as MacEx uses).
  - **Date:** modified / created / added — "today", "yesterday", "last week", "this month",
    "in august", "before 2025", "last 30 days".
  - **Location scope:** "in downloads", "in ~/Projects", or the current folder (toggle:
    This Mac / current folder, like Finder).
  - **Source:** "from gmail", "downloaded from github.com" — uses the
    `com.apple.metadata:kMDItemWhereFroms` xattr; read lazily (only for candidates that pass the
    other filters, or indexed for `~/Downloads` and `~/Desktop` only) to keep the scan fast.
  - Remaining words are the name query. A "Filters" popover offers the same options by mouse.
- Results open in a normal browser view (list by default) with a Location column; all normal
  actions (open, Quick Look, drag out, reveal) work on results.
- **Saved searches:** save the chip set + query to the sidebar.
- **Global hotkey** (default ⌥Space, configurable; ⇧⌘Space may clash with system shortcuts)
  opens a quick-search panel from any app. This only works while Ferrite is running; v1 keeps the
  app running when its last window closes (like Finder), with a "launch at login" option.
- **Extension points (not built in v1):** the query layer takes a list of "matchers" so a later
  semantic matcher (EmbeddingGemma via llama.cpp, sqlite-vec) or content matcher can be added
  without changing the UI or chip model.

**Performance targets (to verify with `hyperfine` / `samply` / Instruments):**
- First results for a name query over ~2M entries: **< 50 ms**; full result set < 200 ms.
- Initial full-disk index: minutes, not hours, on an Apple Silicon SSD (report actual numbers);
  app is usable during indexing, with partial results labelled "Indexing… n files".
- Catch-up on relaunch: < 2 s typical.
- Compare against `mdfind -name` and Finder search on the same queries and record the results.

### 5.3 Disk tools (MacEx-style)

All tools read from the index (no extra disk walk), show a **preview before acting**, act by
moving to **Trash**, and keep an **undo history** (last 500 items, restore from Trash).

**Empty Trash (owner approved).** After a cleanup, and from the Trash sidebar item and the File
menu, there's an **Empty Trash** button:
- It shows the space that would actually be freed (§5.8) and a confirmation sheet that says
  the deletion is permanent.
- It empties the Trash folders on every volume, including the user's Trash on external
  volumes.
- Emptying the Trash is the only permanent delete in the app, and it always asks first.
  Undo history entries for emptied items are dropped.

- **Folder sizes:** list-view Size column for folders; "Sort by size" works on folders.
- **Large Files:** a view listing the largest files on a volume or in a folder, filterable by kind
  and age, with a size threshold slider. Optionally a treemap/sunburst of a folder (builder's
  call whether v1 or later).
- **Free Up Space:** categories, each showing total reclaimable space and an item list with a reason:
  - *Safe to clear:* old installers (`.dmg`, `.pkg`, `.xip`, zips of apps already installed),
    developer caches from a fixed known list (Xcode DerivedData, Simulator caches, npm, Homebrew,
    pip, Yarn, CocoaPods, Cargo `target/` dirs older than N days — opt-in per item), duplicates.
  - *Your call (unticked by default):* large old files, old downloads (untouched > 90 days),
    old screenshots / screen recordings, apps unused > 6 months (last-used date via
    `kMDItemLastUsedDate` where available).
- **Duplicates:** group by size → hash the first and last 64 KB → full BLAKE3 hash for
  collisions → byte-for-byte confirmed. Choose which copy to keep; others go to Trash.
- **Tidy Downloads:** on demand, build a plan that sorts `~/Downloads` into kind folders
  (Images, Documents, Videos, Audio, Archives, Installers, Other), skipping in-progress downloads
  (`.crdownload`, `.download`, `.part`, files modified in the last minute). Show the plan,
  apply on confirmation, never overwrite (append " 2"), one-click undo. Opt-in automatic rules
  (e.g. "tidy daily") are a later extra.

### 5.4 Network servers

- **Connect to Server (⌘K, as in Finder):** URL field + recent list. Protocols via the system's
  NetFS framework (`NetFSMountURLAsync`): **SMB, AFP, NFS, WebDAV, FTP (read-only, as macOS
  provides)**. Mounted shares appear under Locations and browse like any folder.
- **Saved servers** in the sidebar's Network section; credentials stored in the **Keychain**;
  optional "reconnect at launch".
- **Discovery:** Bonjour browse for `_smb._tcp` / `_afpovertcp._tcp` (NetService / `dns_sd`)
  shows nearby servers in Network.
- **SFTP:** macOS cannot mount SFTP natively; supporting it means a built-in SFTP client
  (e.g. `russh`/`russh-sftp`) presented as a virtual location. Deferred unless the owner says
  otherwise (see Open questions).
- Network volumes are not in the search index by default (opt-in per share), to avoid slow scans.

### 5.5 Architecture (Cargo workspace)

```
ferrite/
  crates/
    fs-core/     paths, entries, kinds (UTType), file operations, undo log, trash
    index/       scanner (getattrlistbulk), mmap store, FSEvents updater, folder-size rollup
    query/       chip parser (plain English → filters), matcher pipeline, ranking
    disktools/   large files, free-up-space rules, duplicates, tidy-downloads planner
    netfs/       NetFS mount, Bonjour discovery, Keychain, saved servers
    app/         AppKit UI via objc2 — windows, views, sidebar, toolbar, drag & drop, panels
  resources/     icon, Info.plist bits, asset catalog
```
- UI runs on the main thread; indexer, queries, thumbnails, and file ops on background threads,
  posting results back to the main queue. Non-UI crates have no AppKit dependency and are
  unit-tested with `cargo nextest`.
- Packaged with `cargo-bundle` (or a small `xtask` script with `lipo` for Universal + `codesign`).
- Settings in `NSUserDefaults`; index and undo history in Application Support.

### 5.6 App icon

Clean, modern macOS look: a rounded-square icon in the current macOS style (Icon Composer
`.icon` with light/dark/tinted variants where possible, plus a classic `.icns` fallback).
Motif proposal (builder's call, shown to owner before finalising): a simple folder silhouette
with a crisp magnifier or spark cut-out, in one cool gradient (blue/teal), no text, no clutter.

### 5.7 Testing and verification

- Unit tests per crate (query parser with a table of phrases → expected chips; index updater
  against a temp tree with scripted create/rename/delete; duplicate finder; tidy planner
  never overwrites; undo restores).
- Benchmarks: index build and query latency on a synthetic 2M-entry tree and on the real disk;
  idle memory measured with Activity Monitor / `footprint` vs Finder.
- Manual UI checklist per milestone (views, drag between two Ferrite windows and to/from Finder,
  hidden toggle, Quick Look, Connect to Server to a real SMB share).

### 5.8 Resolutions from the builder review

**Memory vs speed (designer's call).**
- Speed wins over memory. The folded name column and the live change log stay resident in RAM,
  which costs roughly 30–60 MB on a ~2M-entry disk. The rest of the index (metadata columns) is
  memory-mapped and can be reclaimed by the OS.
- "Idle" means one window open on a normal folder, no search running, 60 s after launch,
  measured with `footprint`.
- Finder's footprint on this Mac, measured 2026-11-30, is **209 MB** (peak 532 MB).
  Ferrite's target is **≤ 100 MB idle**, including the resident name column. Anything over
  209 MB counts as failing the anti-goal.

**Default search scope (designer's call).** The index covers the whole disk. What search shows
by default is closer to Finder's:
- Excluded from results: the insides of app and package bundles, `~/Library`, `/System`,
  `/Library`, `/private`, `/usr`, and build/dependency folders (`node_modules`, `target`,
  `.git`, `DerivedData`, `__pycache__`, `.venv`).
- Dotfiles and `UF_HIDDEN` items follow the window's hidden-files toggle (⇧⌘.).
- A search option, **"Include system & library files"**, removes all of these exclusions.
- Excluded paths are still indexed. Folder sizes and disk tools need them, and toggling the
  option shouldn't need a rescan.

**Cloud-aware behaviour (from what's installed).** Ferrite detects cloud-only ("dataless")
files from the `SF_DATALESS` flag and the File Provider attributes, then:
- shows them with a cloud badge in every view, as Finder does;
- **never reads their contents unless the user opens them**. That rules out hashing for
  duplicates, Quick Look thumbnails (a generic icon is used instead) and the `WhereFroms`
  lookup;
- counts only locally allocated bytes in Free Up Space, Large Files and folder sizes, and shows
  the cloud size separately;
- leaves Tidy Downloads to move only local files in `~/Downloads`. `~/Downloads` isn't synced
  here, but the rule still applies if it ever is.

**Honest "reclaimable" numbers (designer's call).** Free Up Space reports space that would
actually be freed:
- each file's private size from `getattrlist` `ATTR_CMNEXT_PRIVATESIZE`, which excludes bytes
  shared with APFS clones;
- minus anything that's cloud-only;
- with a note when local APFS snapshots (Time Machine) will keep the space held until they
  expire.

## 6. Build order (milestones)

1. **Browser core** — window, sidebar, three views, hidden toggle, multiple windows,
   drag & drop, file ops with undo, Quick Look. Icon draft.
2. **Index + search** — scanner, mmap store, FSEvents, plain-English chips, saved searches,
   global hotkey, folder sizes. Benchmarks vs Finder/`mdfind`.
3. **Disk tools** — Large Files, Free Up Space, Duplicates, Tidy Downloads.
4. **Network** — Connect to Server, saved servers, Keychain, Bonjour discovery.
5. **Polish** — final icon, settings window, performance pass, Universal signed build.

## 7. Decisions by whom

**Owner decided:** Rust; native AppKit via objc2 (option A); Finder-like look; icon/list/gallery
views; hidden files; multiple windows with drag between folders; macex-style folder sizes, large
files, free-up-space, tidy downloads, network servers; smart search by name/type/filters with
plain-English chips; semantic (EmbeddingGemma) search deferred; DigUp integration optional;
Recents, iCloud Drive, AirDrop, tag colors, Quick Actions/Services, Compress, Get Info editing
(permissions, Change All) all in v1; Empty Trash button with confirmation.

**Designer's calls (owner may override):** working name "Ferrite"; macOS 15+ target; own
mmap'd index + FSEvents + getattrlistbulk; whole-disk scope with default exclusions; network
shares not indexed by default; global hotkey ⌥Space; app stays running when windows close;
milestone order; tabs/column view/batch rename out of v1; SFTP deferred; duplicates included
in Free Up Space; trash-only cleanup with 500-item undo.

**Left to the builder:** module boundaries inside crates, exact data layout of the index file,
thread/queue structure, ranking weights, treemap in v1 or later, icon motif details, crate
choices beyond objc2 (e.g. `rayon`, `memchr`, `memmap2`, `blake3`, `fsevent-sys`).

## 8. Open questions

- SFTP support in v1 (requires a built-in client) — currently deferred.
