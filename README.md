# Ferrite

A fast, native, Finder-like file manager for macOS, written in Rust.

Finder is slow when you search by name or file type, and it keeps a lot of memory. Ferrite looks and behaves like Finder, so there is nothing to relearn. It aims to find files near-instantly across the whole disk, stay light on memory, and stay small. The UI is real AppKit (through `objc2`), not a web view or a custom-drawn imitation.

Status: milestones M1 to M4 are done. Network support and polish are still planned (see [Roadmap](#roadmap)). A signed, notarized download (Apple silicon and Intel, macOS 15+) is on the [Releases](https://github.com/connor-brooks98/ferrite/releases) page.

## Install

With [Homebrew](https://brew.sh):

```sh
brew tap connor-brooks98/ferrite
brew trust connor-brooks98/ferrite   # once; Homebrew 7 and later only load taps you trust
brew install --cask ferrite
```

Or download the DMG from [Releases](https://github.com/connor-brooks98/ferrite/releases), open it, and drag Ferrite to Applications. Then turn on Ferrite in System Settings › Privacy & Security › Full Disk Access: macOS needs it before Ferrite can show the Trash or index the whole disk.

## How the name came about

"Ferrite" is a working name. It fits a Rust project, since rust is iron oxide. It comes from the Latin *ferrum*, iron, and it names an iron phase in steel and the iron-oxide ceramics used in magnet and transformer cores. So it is a hard, practical, iron-based material for a hard, practical tool. It also starts with F, like the app it replaces.

The same Latin root names Ferrite's mascot, the ferruginous pygmy-owl, a small rust-coloured owl of the Americas. It's barely bigger than a sparrow, quick, and hunts by sight in daylight. Small, fast, and good at spotting things is what Ferrite aims for when it finds your files.

## Features available now

### Browsing
- Windows, sidebar, toolbar and path bar in the Finder style, with multiple windows and drag and drop between them and other apps.
- List, icon and gallery views. There is no column view yet.
- Show hidden files toggle, folder sizes in the list view, Recents, iCloud Drive and AirDrop in the sidebar.
- Drag sidebar Favorites into any order. Locations lists cloud drives (Google Drive, OneDrive, Dropbox, Box) automatically, and takes any folder you drop on it, iCloud Drive included.
- Tags (colors and a Tags submenu), Get Info with editing, Compress, Quick Look, Share and Services.

### Settings and updates
- Settings (⌘,), General: Light, Dark or Automatic appearance; where new windows open (Home, Desktop, Documents or the last folder); the view folders open in; hidden files and the preview pane in new windows; whether double-click opens files in Ferrite Viewer; Full Disk Access status.
- Sidebar: show or hide Recents, AirDrop, iCloud Drive, cloud drives, Trash, Saved Searches, Tools and Tags.
- Search: change or turn off the quick-search shortcut, see the index's size, rebuild it, and leave folders out of search results.
- Updates from GitHub Releases: check now or once a day, then Install and Relaunch. An update is installed only if its checksum matches, it is signed by Ferrite's Developer ID and notarized by Apple, and it is the version promised. The old version goes to the Trash. Homebrew installs are pointed at `brew upgrade`.

### File operations
- Copy, move, rename, new folder and Move to Trash, with undo.
- Long operations run in the background, with a conflict prompt rather than silent overwrite.

### Search
- Whole-disk search by name and type, backed by Ferrite's own index. A background helper process (`ferrite-indexer`) builds it.
- The index stays current through FSEvents, and resumes after relaunch without a full rescan.
- Plain-English queries become editable chips, such as `pdfs over 5 mb`.
- Saved searches, and a global quick-search panel on ⌥Space (changeable in Settings).
- The first scan shows its progress in the status bar: how much of the disk is scanned, about how many items are left, and about how long.

### Disk tools
- **Large Files**, with a ring map you can click through.
- **Free Up Space**, with a quick look at known heavy folders while the index builds.
- **Duplicates**, confirmed byte for byte. Nothing is ticked by default.
- **Tidy Downloads**, with a plan you review first and an undo.
- Used space is counted the way System Settings counts it.
- Cleanup goes to the Trash. The Trash is in the sidebar, with Put Back and Empty Trash. Empty Trash asks first, and it is the only permanent delete.

### Preview pane and Ferrite Viewer
- Single-click a file to preview it in the window (⇧⌘P toggles the pane). Double-click opens it in Ferrite Viewer, which is the same executable run as a child process.
- Images (including HEIC), PDF, Word and PowerPoint as paged views, Markdown, text and code with syntax highlighting, JSON, CSV, archive listings, fonts, and audio and video.
- 3D models: STL, 3MF, OBJ, PLY and glTF are loaded by Ferrite's own code and shown with SceneKit. USDZ goes through Quick Look.
- Excel and the older Office formats fall back to Quick Look.

### Size
The app bundle is about 9 MB (9016 KB, `scripts/size.sh`), inside a 9304 KB budget.

## Roadmap

Planned, not built yet.

- **M5, Network:** Connect to Server (⌘K), saved servers with Keychain storage, and Bonjour discovery. The menu item exists, but the feature does not.
- **M6, Polish:** final icon, settings window, performance pass, and a signed Universal build.
- **Later:** office2pdf as an optional high-fidelity Office download (about 60 MB, deferred to keep the app small), better page rendering for Word and PowerPoint, SFTP, semantic and content search, column view, tabs and batch rename.

## Build and run

Requirements:
- macOS 15 or later. The bundle script sets the minimum system version to 15.0.
- Rust stable. `rust-toolchain.toml` pins the `stable` channel with the `aarch64-apple-darwin` and `x86_64-apple-darwin` targets.
- Xcode command line tools and [`cargo-bundle`](https://github.com/burtonageo/cargo-bundle).
- A code-signing identity named "Apple Development" in your keychain. Override it with `FERRITE_SIGN_IDENTITY`.

```sh
scripts/bundle.sh              # release build for this Mac's architecture
scripts/bundle.sh --universal  # arm64 + x86_64 in one binary
```

The app lands at `target/release/bundle/osx/Ferrite.app`. Grant it Full Disk Access in System Settings to index the whole disk. Without it, Ferrite indexes only the areas it can read.

### Signed release builds

`scripts/release.sh` builds a universal app, signs it with a Developer ID certificate (hardened
runtime, secure timestamp), notarizes and staples it, and makes a DMG and a zip in
`target/dist.noindex/`. `--upload` attaches them to the matching GitHub release; `--dry-run` signs
with a development certificate and skips notarization. One-time setup is in the script's header.

## Architecture

A Cargo workspace:

- `crates/fs-core`: listings, entries, file operations, undo, Trash, tags.
- `crates/index`: the scanner, memory-mapped index file, FSEvents watcher and folder-size rollup. It also builds the `ferrite-indexer` helper, which runs as its own process so its large scan heap goes back to macOS when it exits.
- `crates/query`: the plain-English chip parser and the ranked matcher.
- `crates/disktools`: Large Files, Free Up Space, Duplicates, Tidy Downloads, the ring map and Trash handling.
- `crates/preview`: pure-Rust parsers for Markdown, text, CSV, archives, meshes and Office files.
- `crates/preview_ui`: the AppKit renderers for the pane and the viewer.
- `crates/app`: the AppKit UI.

Designs and plans are in `docs/superpowers/`.

## Performance

These are measured numbers from `docs/perf/`, on a macOS 27.2 Apple M5 Pro, release builds, median of 5 runs. Read them as one machine's results, not a general claim.

- Whole-disk search (`bench-m3`, 11.0M entries): "invoice" took 78 ms from keystroke to results, with the engine at 16 ms. Spotlight's `mdfind -name invoice` took 23 ms, so Spotlight is faster on that query.
- On the broad query "a", Ferrite took 87 ms (1.28M hits). `mdfind -name a` took 19,191 ms.
- Launch to first folder listed: 297 ms (`bench-m4`).
- Idle memory (`bench-m4`): about 70 MB with the preview pane visible and the whole-disk index loaded. At M1, one window idle was 47 MB against Finder's 202 MB on the same day.
- Memory over time: the live heap stayed flat over 30 rounds of previews (`bench-m4`).

Benchmark scripts are in `scripts/` (`bench.sh`, `size.sh`, `pane_mem.sh`, `viewer_mem.sh`).

## License

MIT. See [LICENSE](LICENSE). Third-party crates keep their own permissive licences (MIT, Apache-2.0, BSD, Zlib and similar).
