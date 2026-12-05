Ferrite is a native, Finder-like file manager for macOS, written in Rust. This is the first release. It covers milestones M1 to M4: the browser, whole-disk search, disk tools, and the preview pane with Ferrite Viewer.

## Highlights

- **Finder-like browser:** list, icon and gallery views, sidebar, path bar, multiple windows, drag and drop, tags, Get Info, and file operations with undo.
- **Whole-disk search:** a background indexer and FSEvents keep the index current. Plain-English queries become editable chips, and ⌥Space opens a quick-search panel.
- **Disk tools:** Large Files with a ring map, Free Up Space (with a quick look while the index builds), Duplicates, and Tidy Downloads. Used space matches System Settings.
- **Trash:** a sidebar item with Put Back, and Empty Trash with a confirmation.
- **Preview pane and Ferrite Viewer:** images, PDF, Word and PowerPoint as paged views, Markdown, highlighted text and code, CSV, archives, fonts, and 3D models (STL, 3MF, OBJ, PLY, glTF).
- **Small:** the app bundle is 8.5 MB (`bench-m4`). In `bench-m4`, idle memory with the preview pane visible was about 70 MB.

## Known limitations

- There is no network support yet (Connect to Server is planned for M5).
- There is no settings window or final icon yet (planned for M6).
- No column view, tabs or batch rename.
- Excel and the older Office formats open through Quick Look, not Ferrite's own page view.
- Word and PowerPoint pages are drawn by Ferrite's own renderer, so fidelity is below Microsoft Office. High-fidelity rendering (office2pdf) is a deferred, optional download.
- In `bench-m4`, text previews briefly raised memory by 80 MB or more, and previews left about +10 MB behind after the first round.
- Spotlight answered a plain name query like `invoice` faster than Ferrite in `bench-m3`.

## Install

Download **Ferrite-0.1.0.dmg** below, open it, and drag Ferrite to Applications. It is signed with a Developer ID, notarized by Apple, and runs on Apple silicon and Intel Macs with macOS 15 or later. To index the whole disk, grant Full Disk Access in System Settings › Privacy & Security.

SHA-256:
- `Ferrite-0.1.0.dmg`: `d7bcefd587c2da08106532e96017da519d8d22ba538071b43be1ee39de197442`
- `Ferrite-0.1.0.zip`: `2433f518d883f740442733e3fcf57d4becab815b3173c55655d025c774f6e026`

## Build from source

Requires macOS 15 or later, Rust stable, Xcode command line tools, `cargo-bundle`, and an "Apple Development" signing identity (or set `FERRITE_SIGN_IDENTITY`).

1. Clone the repository.
2. Run `scripts/bundle.sh`. Add `--universal` for an arm64 + x86_64 build.
3. Open `target/release/bundle/osx/Ferrite.app`.
4. Grant Full Disk Access in System Settings to index the whole disk.

## License

MIT. See LICENSE.
