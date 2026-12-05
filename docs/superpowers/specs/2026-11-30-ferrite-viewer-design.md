# Ferrite Preview Pane & Ferrite Viewer — Design

Date: 2026-11-30 · Status: draft for owner approval · Parent design:
`2026-11-30-ferrite-design.md` (browser, search, disk tools).

## 1. Intent

A quick, read-only way to look at almost any file without opening another app: **single-click** a
file and its preview appears inside the Ferrite window; **double-click** it (or press a
"View in Ferrite Viewer" button on the preview) and it opens in a full viewer built in Rust.
It should open Markdown, text and code, images including HEIC, PDFs, Office files, audio/video,
and 3D models including **.3mf and .stl**. The owner's reason: "this additional feature would
really set our app apart from others out there."

## 2. Goals, non-goals, anti-goals

**Goals**
- Single-click preview in the window (preview pane), double-click → Ferrite Viewer.
- A "View in Ferrite Viewer" button on the preview pane, plus "Open with ⟨default app⟩".
- Formats: Markdown, plain text, source code (highlighted), JSON, CSV/TSV, images (JPEG, PNG,
  GIF incl. animated, WebP, TIFF, BMP, HEIC/HEIF, AVIF, camera RAW, PSD), PDF, Office (Word,
  PowerPoint, Excel incl. legacy .doc/.ppt/.xls, Pages/Keynote/Numbers), audio/video, 3D (STL,
  3MF, OBJ, PLY, glTF/GLB, USDZ), archives (zip, tar, tar.gz — list contents), fonts.
- Fast: preview appears about as fast as Quick Look does today; viewer opens in well under a
  second for typical files.

**Non-goals (now)**
- Editing of any kind (owner: "It won't have to modify documents").
- **STEP/IGES.** Owner: "I think .step might be too difficult and add too much bulk." Agreed:
  showing STEP needs a CAD kernel (OpenCascade, ~50 MB C++), more than the whole app.
- **High-fidelity Office rendering via office2pdf** (deferred by owner: "keep the app as small as
  possible for now. we can look at the office2pdf later on"). See §8.
- 7z archives (needs +300 KB; later).

**Anti-goals (failure even if it works)**
- Ferrite's **idle memory grows** because of previews (M2 idle: 73 MB).
- The **app bundle bloats** (3.6 MB today; owner wants it "as small as possible").
- A malformed file **crashes a Ferrite window**.
- A preview that is slower or uglier than Quick Look for the same file.
- A non-native look (web-page feel) in the pane or viewer.

## 3. Constraints

- Rust + AppKit via `objc2` (same stack as Ferrite). Viewer UI is native AppKit too.
- Size budget: everything added (pane + viewer, total bundle growth) ≤ **~4 MB** on top of
  today's 3.6 MB. If exceeded, cut in this order: syntect extra syntaxes, glTF, PLY, office_oxide
  (Office then falls back to Quick Look only).
- Memory: idle baseline = pane visible with nothing selected, which must equal today's idle
  (pane hidden). With a typical file showing, target ≤ +30 MB (soft target, measured in the
  bench), returning to baseline after deselecting: thumbnails are decoded at pane pixel size,
  and players/3D views attach only when needed (AVKit on Play). Viewer memory lives in its own
  process and is freed when it quits.
- Permissive licenses only (MIT / Apache-2.0 / BSD / Zlib / ISC / Unlicense). No AGPL — this is
  why Prism (AGPL, also a converter rather than a viewer, no 3D) is inspiration only.
- Testing in the background only (owner rule): test-driver commands, never stealing focus.
- macOS 15+, Apple Silicon (owner on macOS 27.2).

## 4. Approaches considered

| Approach | Trade-off | Outcome |
|---|---|---|
| A. Quick Look everywhere, own code only for gaps | Smallest, quickest to build. Looks exactly like Finder's Space-bar preview — works against "sets us apart"; Markdown shows as plain text, 3MF not at all. | Rejected |
| **B. Own viewer; per format, the measured-best decoder (Apple or Rust)** | Rust where we own the logic (Markdown, code, CSV, 3D, archives); Apple frameworks where they win (hardware photo/video decode, PDF text selection, low memory, color management). Separate viewer process. | **Chosen by owner ("the mixed version")** |
| C. Pure Rust for everything | Benchmarked: not faster overall — faster on full-size HEIC (heifer, 12 vs 56 ms) and PDF pages (hayro, ~2×), but 5–9× more memory for previews, 3–5× more CPU (battery), no color management, no pure-Rust video, ~+10 MB. | Rejected after benchmark |

**Benchmark summary (2026-11-30, owner's files, scratch project `viewer-bench`):**
- 48 MP JPEG preview: Apple 46 ms / 40 MB vs Rust 133 ms / 347 MB.
- 12 MP HEIC full: Apple 56 ms (122 first) / 105 MB vs heifer 12 ms / 200 MB, 4× the CPU.
- PDF 10 pages: CoreGraphics 47 ms vs hayro 21 ms, same memory; renders identical.
- Office first page/slide: Quick Look 160–245 ms with ~4 MB in our process (work runs in the
  system's Quick Look helpers) but poor fidelity (font substitution, broken rotated text, Word
  flattened to one page). rdocx/rpptx: better fidelity, Word ~same speed, PowerPoint 0.9–1.9 s.
  office2pdf: best fidelity, ~230 ms per slide, **+~60 MB** (Typst) → deferred. office_oxide:
  10 ms to structured text/HTML, no page layout.

**Decoder calls inside B (designer's call, owner to check):** because size now ranks first, use
Apple decoders for HEIC and PDF *for now*. heifer (faster full-size HEIC) and hayro (faster PDF
thumbnails) stay candidates behind the renderer interface (§6.3), to be swapped in only if
their added size is small (to be measured) or the owner asks.

## 5. Interaction

### 5.1 Preview pane (single click)
- A third pane on the right of the window's split view (the parent design already reserves an
  "optional preview pane"). Toggle with **View ▸ Show Preview (⇧⌘P)**, as in Finder. **On by
  default** in list and icon views; remembered per window. Gallery view keeps its large preview
  but uses the same renderers.
- Selecting one file shows its preview (debounced ~80 ms so arrowing through a folder is cheap;
  the previous preview is cancelled and freed). Below it: name, kind, size, dates, and
  type-specific facts (pixel size, page count, duration, triangle count + bounding box in mm for
  3D, row/column count for CSV, entry count for archives).
- Buttons: **View in Ferrite Viewer** (only for supported types) and **Open with ⟨app⟩**.
- A folder shows its size (from the index), item count and a few largest items. Several selected
  items show a count and total size.
- **Cloud-only (dataless) files are never downloaded by a single click** (parent design rule):
  the pane shows the icon and facts plus a **Download and Preview** button. Files on network
  mounts preview normally but with the smaller pane limits and cancel on selection change.

### 5.2 Double-click
- Supported file type → opens in Ferrite Viewer.
- **Archives (zip, tar, tar.gz) keep expanding on double-click** as the parent design says
  (owner's choice); their contents are viewable from the pane's "View in Ferrite Viewer" button.
- Folders, apps, packages (including iWork documents such as .pages/.key/.numbers — these are
  previewed in the pane but double-click opens them in their app), aliases (resolved), and
  unsupported types → exactly as today.
- **⌘O / File ▸ Open** still opens in the default app; Open With unchanged.
- A preference "Double-click opens: Ferrite Viewer / Default app" (default: Ferrite Viewer).
  Until the Settings window exists (Polish milestone) it is a checkable item in the View menu.
- Space / ⌘Y keep opening the system Quick Look panel (Finder habit). (Designer's call.)

### 5.3 Ferrite Viewer
- One window per file; ← → step through the other files of the same folder; ⌘W closes; the
  viewer quits when its last window closes (freeing all its memory).
- Toolbar: zoom (images/PDF/3D), **Zoom to Fit** (⌘9; images, PDF, pages: back to fitting the
  window after zooming), page thumbnails (PDF), Find (text/code/Markdown/PDF), Copy, Share,
  **Open with ⟨app⟩**, **Show in Ferrite**.
- Office files: Word (.docx) and PowerPoint (.pptx) open on a **Pages** tab (owner: "broken up
  by page and show the preview on the left hand side", "get bigger when you increase the
  preview window size"): Ferrite's own renderer draws them into an in-memory PDF shown like a
  PDF (thumbnail strip, fit to width, zoom, find). Page 1 appears first; the rest are inserted
  as they are drawn. The **Reading view** (document text → the Markdown renderer) is the second
  tab. Excel and legacy .doc/.ppt/.xls keep Quick Look's page view plus the Reading view.
- 3D: orbit/zoom/pan with mouse and trackpad, reset view, fit to window, wireframe toggle,
  bounding-box dimensions in mm (useful for 3D printing), per-object list for multi-object 3MF.

## 6. Design

### 6.1 Per-format renderers

| Format | Preview pane | Viewer |
|---|---|---|
| Images (JPEG, PNG, GIF, WebP, TIFF, BMP, HEIC, AVIF, RAW, PSD) | ImageIO thumbnail at pane size (decodes straight to small size — 26–40 MB vs 200–350 MB) | ImageIO full image, zoomable; animated GIF plays |
| SVG | Quick Look thumbnail | `NSImage` if it renders SVG on macOS 15 (builder to verify), else Quick Look view |
| PDF | CoreGraphics first page | PDFKit `PDFView` (text selection, search, links, thumbnails) |
| Markdown | Own renderer (first ~256 KB) | Own renderer: pulldown-cmark (GFM: tables, task lists, footnotes, strikethrough) → `NSAttributedString` in `NSTextView`; code blocks highlighted; local images inline. No WebKit (memory). |
| Text / code | First ~1 MB, highlighted | Highlighted with syntect (bundled syntaxes + extras for TypeScript/TOML/Swift/Kotlin), line numbers, encoding detection, up to ~50 MB then "Open with app" |
| JSON | Pretty-printed + highlighted | Same, full file |
| CSV/TSV | First 200 rows in a table | First 10,000 rows in `NSTableView`, streaming (csv crate) |
| Word / PowerPoint | Page 1 (own renderer), at the pane's width | Pages (own renderer → in-memory PDF in PDFKit, thumbnails, fit to width) + Reading view |
| Excel, legacy Office, iWork | Quick Look thumbnail | Quick Look view + Reading view |
| Audio / video | AVKit player (poster frame, play) | AVKit player |
| STL, OBJ, PLY, glTF/GLB | Static SceneKit snapshot | SceneKit view with camera control |
| 3MF | **Embedded thumbnail** (`Metadata/thumbnail.png`, present in Bambu/Prusa files) if any, else snapshot | SceneKit view; objects, build-item transforms and colors |
| USDZ | Quick Look thumbnail | SceneKit / ModelIO native |
| Archives (zip, tar, tar.gz) | Contents list | Contents tree with sizes/dates (no extraction) |
| Fonts | Sample text | Sample text + character grid |
| Anything else | Quick Look thumbnail, else icon + facts | Quick Look view |

### 6.2 Libraries (from the survey; added stripped size measured in scratch builds)

| Need | Crate | License | Added size |
|---|---|---|---|
| Markdown | pulldown-cmark 0.13 | MIT | ~0.3 MB |
| Highlighting | syntect 5.3 (`regex-onig`, bundled dumps) + `two-face` extras (size to measure) | MIT | ~1.0 MB + extras |
| STL / OBJ / PLY / glTF | stl_io / tobj / ply-rs / gltf (parse-only) | MIT / MIT / MIT / MIT-Apache | ~0.6 MB |
| 3MF | own code on `zip` + `quick-xml`, incl. production-extension (`p:path`) merging used by Bambu/Prusa | – | ~0.2 MB |
| CSV | csv 1.4 | MIT/Unlicense | ~0.02 MB |
| Encoding | `NSString` detection first (0 MB); chardetng + encoding_rs only if it fails tests | MIT/Apache | 0 / ~0.25 MB |
| Archives | zip (deflate), tar + flate2 | MIT / MIT-Apache | ~0.17 MB |
| Office reading view | office_oxide 0.1 | MIT/Apache | **to measure** (flag if > 1 MB) |

Estimated total ≈ 2.5–3.5 MB of Rust code.

### 6.3 Architecture

- **`crates/preview`** (new, pure Rust, no AppKit): file-kind detection (UTType from extension,
  confirmed by magic bytes), and parsers that turn a file into plain data models: Markdown
  events → a styled-text model, decoded text + highlight spans, CSV rows, archive listings,
  meshes (vertices, triangles, colors, transforms; 3MF merging). Every parser takes size limits
  and a cancel flag. Fully unit-tested with fixtures.
- **`crates/preview_ui`** (new): AppKit renderers behind one interface —
  `Renderer { fn supports(kind) -> bool; fn make_view(file, purpose: Pane|Viewer, mtm) }` — and
  a registry mapping kind → renderer. Swapping a decoder (e.g. heifer for HEIC) touches one
  registry entry.
- **One executable, two modes.** Ferrite links `preview_ui` once. The viewer is the same
  `Ferrite` executable started by Ferrite as a **child process** in viewer mode
  (`Ferrite --viewer`), the way `ferrite-indexer` is started today. Why:
  - **Full Disk Access is inherited** from Ferrite as the responsible process (the indexer
    already relies on this), so no second permission grant, and iCloud Desktop/Documents read
    normally. A separately bundled helper app would have its own TCC identity.
  - **No duplicated code** in the bundle (a second binary would add ~3 MB).
  - Still its own process: a crash on a malformed file never takes down a Ferrite window, and
    all viewer memory is released when it quits.
- Ferrite keeps one viewer process at a time and hands it further files over a small local
  channel (e.g. a pipe or Unix socket owned by Ferrite); if the viewer has quit, the next
  double-click starts a new one.
- The viewer is not registered for document types (it does not appear in Finder's Open With)
  and is only started from Ferrite. It runs as a regular app so its windows get a menu bar and
  ⌘-Tab; it may show as a second Ferrite icon in the Dock while open (window titles say
  "Ferrite Viewer"). Background testing: viewer mode honours `FERRITE_BACKGROUND` and the
  test-driver variables like the main app.
- Pane parsing runs off the main thread, wrapped so a parser panic shows "Can't preview this
  file" instead of crashing. Heavy parsers enforce limits (e.g. ≤ 5 M triangles, ≤ 100k
  archive entries, text ≤ 1 MB in the pane).
- **Gallery view** switches its large preview to the Ferrite renderers, keeping `QLPreviewView`
  as the fallback for formats without one (same rule as the "Anything else" row in §6.1).

### 6.4 Testing and benchmarks
- Unit tests in `crates/preview` with small generated fixtures (STL ASCII/binary, a synthetic
  3MF with production-extension parts and build transforms, Markdown GFM cases, CSV edge cases,
  zip/tar listings, encodings incl. UTF-16 and Shift-JIS).
- Read-only manual checks against the owner's real files (copies in a temp folder), including
  real Bambu/Prusa 3MF files if present on disk.
- Test-driver commands (background): `preview <file>` dumps the chosen renderer, time-to-first-
  pixel and the facts shown; `viewer <file>` opens the viewer in background mode and dumps the
  same; memory marks before/after previews.
- `scripts/bench.sh` gains a section: pane time-to-preview and memory per format, viewer open
  time, app bundle size. Snapshot `bench-m4` at the end and compare with `bench-m3`.

## 7. Milestone placement (designer's call)

The viewer becomes **M4 · Preview & Viewer**, after M3 (disk tools, in progress). Network moves
to M5 and Polish (settings window, final icon, performance, signed Universal build) to M6.

## 8. Later

- office2pdf as an optional "high-fidelity Office rendering" download (~60 MB).
- Pages renderer fidelity: floating images and text wrap, first/even-page headers, multiple
  sections and columns, footnotes, gradients, the other ~180 preset shapes, charts and
  SmartArt (their fallback images), shrink-on-overflow autofit.
- heifer / hayro swaps if their measured size is small.
- 7z listing; STEP only via an external converter if one is installed.
- Folding Ferrite's own `QLPreviewPanel` Space-bar preview into the Ferrite renderers.

## 9. Decisions by whom

**Owner decided:** single-click preview in the window; double-click opens Ferrite Viewer for
supported types (others behave as today) with "Open with ⟨app⟩" and ⌘O still available; a
"View in Ferrite Viewer" button on the preview; read-only; .3mf and .stl included; .step
excluded; approach B, the mixed version (measured-best decoder per format); app kept as small as
possible; office2pdf deferred; archives keep expanding on double-click.

**Designer's calls (owner may override):** Apple decoders for HEIC and PDF for now; preview
pane on by default, ⇧⌘P; Space stays system Quick Look; "Double-click opens" preference
defaulting to the viewer (one global switch); viewer = the Ferrite executable in viewer mode as
a child process (inherits Full Disk Access, no duplicated code), quitting after its last window;
cloud-only files need a click to download before previewing; size cut order (§3); Office
in the viewer = own Pages view for Word/PowerPoint (Quick Look for the rest) + Reading view; Markdown via `NSAttributedString`
(no WebKit); 3MF pane uses the embedded thumbnail; extra formats beyond the owner's list
(OBJ, PLY, glTF, USDZ, archives, fonts, CSV); milestone placement M4.

**Left to the builder:** module layout inside the two new crates, debounce and cache numbers,
exact size limits, SceneKit vs Metal details, how siblings are ordered in the viewer (default:
the same sort as the Ferrite window if it can be passed, else by name), styling of the
Markdown renderer within the native look.
