# M4 · Preview Pane & Ferrite Viewer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Single-click a file → its preview appears in a pane in the Ferrite window; double-click
(or the pane's "View in Ferrite Viewer" button) → a read-only viewer process shows it full size.

**Architecture:** A pure-Rust `preview` crate detects file kinds and parses Markdown, text, CSV,
archives, meshes (incl. 3MF) and Office reading text into plain data models. A `preview_ui`
crate turns those models (or Apple frameworks: ImageIO, PDFKit, AVKit, SceneKit, Quick Look)
into AppKit views behind one `Renderer` registry. The Ferrite executable links `preview_ui` once:
the window uses it for the pane, and the same executable started as a child with `--viewer`
is the Ferrite Viewer (inherits Full Disk Access, no duplicated code).

**Tech Stack:** Rust 2024, objc2 0.6 / objc2-* 0.3.2 (app-kit, foundation, quick-look-ui,
quick-look-thumbnailing, pdf-kit, av-kit, scene-kit, image-io, core-graphics), pulldown-cmark
0.13, syntect 5.3 (`regex-onig`) + two-face 0.5, stl_io 0.11, tobj 4, ply-rs 0.1, gltf 1.4
(no default features), zip 9 (deflate), quick-xml, tar 0.4, flate2 1, csv 1.4, office_oxide 0.1.

**Spec:** `docs/superpowers/specs/2026-11-30-ferrite-viewer-design.md` (parent:
`docs/superpowers/specs/2026-11-30-ferrite-design.md`). Read both before starting.

## Global Constraints

- Start from `main` **after M3 is merged**, including M3's indexer CPU fix (background priority,
  no delete-then-rebuild, one build at a time) — owner merges M3 after hand checks. Branch:
  `m4-preview-viewer`. Never touch `bench-m1`/`bench-m2`/`bench-m3`; never rebase or amend; no push.
- Size budget: total app bundle growth ≤ **~4 MB** over 3.6 MB (measure stripped; `scripts/size.sh`,
  Task 1). If exceeded, cut in this order: two-face extra syntaxes, glTF, PLY, office_oxide.
- Memory: idle with pane visible and nothing selected = idle with pane hidden (M2: 73 MB);
  typical file showing ≤ +30 MB (soft), back to baseline after deselecting.
- Licenses: MIT / Apache-2.0 / BSD / Zlib / ISC / Unlicense only.
- Read-only: nothing in this milestone writes to a user file.
- Background-only testing: `FERRITE_BACKGROUND=1` + test driver; never activate apps, steal
  focus, or open Finder windows. Viewer mode honours the same variables.
- Cloud-only (`SF_DATALESS`) files are never read on single click.
- Pane limits: text 1 MB, Markdown 256 KB, CSV 200 rows. Viewer limits: text 50 MB, CSV 10,000
  rows. All: ≤ 5,000,000 triangles, ≤ 100,000 archive entries.
- All text in cells/labels is single-line and truncates (middle for paths/names, tail otherwise),
  never overflows its column (owner bug report on M3 tool windows).
- Commit per task; message ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Arrowing fast through a folder of large photos** → each previous preview is cancelled and
   freed; memory settles at ≤ baseline + 30 MB. Test: Task 13 step "rapid-select".
2. **A file deleted or replaced while it is previewed / open in the viewer** → pane shows
   "No longer available", viewer window shows the same message; no crash. Tests: Task 13, Task 14.
3. **Wrong or misleading extension, huge single-line files** (binary named `.txt`/`.md`, 20 MB
   minified JSON) → detected as binary or truncated at the limit, no hang. Tests: Task 1, Task 2.
4. **Truncated / malformed files** (half an STL, a 3MF with a missing part, a corrupt zip) →
   "Can't preview this file", never a panic or crash. Tests: Tasks 4, 5, 6 (truncation loops),
   Task 8 (panic guard).
5. **Very long names / unicode paths** in the pane header, facts, buttons and viewer title →
   truncate, never overflow. Test: Task 13 step "long-name layout".

---

## File structure

```
crates/preview/                  (new, pure Rust, no AppKit)
  Cargo.toml
  src/lib.rs        Kind, detect(), Limits, Cancel, Error, routing predicates
  src/text.rs       read_text(), pretty_json(), highlight()
  src/markdown.rs   Block/Inline model, markdown()
  src/table.rs      csv_preview()
  src/archive.rs    list_archive()
  src/mesh.rs       Mesh model, load_mesh() for STL/OBJ/PLY/glTF
  src/threemf.rs    load_3mf(), thumbnail_3mf()
  src/office.rs     office_reading_markdown()
  tests/*.rs        one file per module; fixtures generated in code
crates/preview_ui/               (new, AppKit)
  Cargo.toml
  src/lib.rs        Purpose, Request, Rendered, Renderer trait, registry, render()
  src/apple.rs      image, svg, pdf, media, Quick Look fallback renderers
  src/textview.rs   text/code/JSON + Markdown → NSAttributedString renderers
  src/tables.rs     CSV, archive listing, font sample renderers
  src/scene.rs      mesh/3MF/USDZ → SceneKit renderers
crates/app/src/ui/preview_pane.rs   (new) the pane controller
crates/app/src/ui/viewer.rs         (new) viewer-mode app (windows, toolbar, channel client)
crates/app/src/ui/viewer_link.rs    (new) Ferrite side: spawn/keep the viewer child, send files
crates/app/src/main.rs              --viewer switch
crates/app/src/ui/window.rs         split item, ⇧⌘P, activate vs open, preference
crates/app/src/ui/menu.rs           View menu items
crates/app/src/ui/gallery_view.rs   use renderers, QL fallback
crates/app/src/ui/testdriver.rs     preview/viewer commands
scripts/size.sh                     (new) stripped size report + budget check
scripts/bench.sh                    section 5 (preview/viewer)
docs/perf/bench-m4.md               snapshot
```

---

### Task 1: `preview` crate, kind detection, size gate

**Files:**
- Create: `crates/preview/Cargo.toml`, `crates/preview/src/lib.rs`, `crates/preview/tests/detect.rs`, `scripts/size.sh`
- Modify: `Cargo.toml` (workspace members + deps)

**Interfaces:**
- Produces:
  - `pub enum Kind { Image, Svg, Pdf, Markdown, Text, Code(String /* syntax token, e.g. "rs" */), Json, Csv(u8 /* delimiter */), Office, IWork, Media, Mesh(MeshFormat), Usdz, Archive(ArchiveFormat), Font, Binary }`
  - `pub enum MeshFormat { Stl, Obj, Ply, Gltf, ThreeMf }`, `pub enum ArchiveFormat { Zip, Tar, TarGz }`
  - `pub fn detect(path: &Path, head: &[u8]) -> Kind` (head = first ≤ 8 KiB)
  - `pub fn viewer_supports(k: &Kind) -> bool` (false only for `Binary`)
  - `pub fn double_click_to_viewer(k: &Kind) -> bool` (false for `Archive`, `IWork`, `Binary`)
  - `pub struct Limits { pub text_bytes: usize, pub markdown_bytes: usize, pub csv_rows: usize, pub triangles: usize, pub archive_entries: usize }` with `Limits::PANE` / `Limits::VIEWER` consts holding the Global Constraints values
  - `pub type Cancel = std::sync::Arc<std::sync::atomic::AtomicBool>`
  - `pub enum Error { Io(std::io::Error), TooLarge, Malformed(String), Cancelled, Unsupported }` (thiserror)

- [ ] **Step 1: Write failing tests** in `tests/detect.rs`:
  - `ext_mapping`: `detect("a.md")==Markdown`, `"a.markdown"==Markdown`, `"a.rs"==Code("rs")`, `"a.json"==Json`, `"a.csv"==Csv(b',')`, `"a.tsv"==Csv(b'\t')`, `"a.heic"==Image`, `"a.svg"==Svg`, `"a.pdf"==Pdf`, `"a.docx"/"a.pptx"/"a.xlsx"/"a.doc"==Office`, `"a.pages"==IWork`, `"a.mp4"/"a.mp3"==Media`, `"a.stl"==Mesh(Stl)`, `"a.3mf"==Mesh(ThreeMf)`, `"a.glb"==Mesh(Gltf)`, `"a.usdz"==Usdz`, `"a.zip"==Archive(Zip)`, `"a.tar.gz"/"a.tgz"==Archive(TarGz)`, `"a.ttf"==Font`, with `head` = matching plausible bytes.
  - `unknown_text_ext_is_text`: `detect("notes.log", b"hello\n")==Text`; `detect("Makefile", b"all:\n")==Code("make")` .
  - `binary_named_txt_is_binary`: `detect("x.txt", &[0u8, 159, 146, 150, 0, 0])==Binary` (Review Focus 3).
  - `magic_beats_ext`: `detect("x.txt", b"%PDF-1.7...")==Pdf`.
  - `routing`: `!double_click_to_viewer(&Archive(Zip))`, `!double_click_to_viewer(&IWork)`, `double_click_to_viewer(&Mesh(ThreeMf))`, `viewer_supports(&Archive(Zip))`.
- [ ] **Step 2:** `cargo test -p preview` → FAIL (crate missing).
- [ ] **Step 3: Implement** `detect` (lowercased extension table; `head` checks: `%PDF` → Pdf, NUL byte in the first 8 KiB of a non-media/non-image kind → Binary, UTF-16 BOM counts as text). Add the crate to workspace members; deps: `thiserror` only.
- [ ] **Step 4:** `cargo test -p preview` → PASS.
- [ ] **Step 5: Write `scripts/size.sh`**: builds release, `strip -o` copies of `Ferrite` and `ferrite-indexer` into `$TMPDIR`, prints each size and the bundle total (`du -sk`), and exits 1 if the bundle total exceeds `${FERRITE_SIZE_BUDGET_KB:-7800}` (3.6 MB + 4 MB ≈ 7.8 MB). Run it now and record the baseline in the task's commit message.
- [ ] **Step 6: Commit** `feat(preview): file kind detection and size gate`.

### Task 2: Text, JSON and syntax highlighting

**Files:** Create `crates/preview/src/text.rs`, `crates/preview/tests/text.rs`.

**Interfaces:**
- Consumes: `Limits`, `Cancel`, `Error` (Task 1).
- Produces:
  - `pub struct TextDoc { pub text: String, pub encoding: &'static str, pub truncated: bool }`
  - `pub fn read_text(path: &Path, limit: usize, cancel: &Cancel) -> Result<TextDoc, Error>` — UTF-8 (with/without BOM), UTF-16 LE/BE (BOM); other bytes → `Err(Error::Unsupported)` so `preview_ui` can try `NSString` detection.
  - `pub fn decode_utf(bytes: &[u8]) -> Option<(String, &'static str)>`
  - `pub fn pretty_json(text: &str) -> Option<String>` (serde_json; `None` if invalid)
  - `pub enum Theme { Light, Dark }`; `pub struct Span { pub range: std::ops::Range<usize>, pub rgb: [u8; 3], pub bold: bool, pub italic: bool }`
  - `pub fn highlight(text: &str, syntax: &str, theme: Theme, max_lines: usize, cancel: &Cancel) -> Vec<Span>` — byte ranges into `text`; plain text (no spans) when the syntax is unknown.

- [ ] **Step 1: Failing tests:**
  - `utf8_and_bom`: file with `EF BB BF` + "héllo" → text "héllo", encoding "UTF-8".
  - `utf16le_bom`: `FF FE` + UTF-16LE "hi" → "hi", "UTF-16LE".
  - `truncates_at_limit`: 3 MB file, limit 1 MB → `truncated == true`, `text.len() <= 1_048_576`, ends on a char boundary.
  - `latin1_is_unsupported`: bytes `[0x63, 0x61, 0x66, 0xE9]` → `Err(Unsupported)`.
  - `huge_single_line_json`: a 20 MB one-line JSON with limit 1 MB returns in < 1 s and `truncated` (Review Focus 3).
  - `pretty_json_formats`: `pretty_json("{\"a\":1}") == Some("{\n  \"a\": 1\n}")`; invalid → `None`.
  - `highlight_rust_has_keyword_span`: `highlight("fn main() {}", "rs", Light, 1000, …)` contains a bold-or-colored span covering bytes `0..2`.
  - `highlight_extras_present`: `"ts"`, `"toml"`, `"swift"`, `"kt"` each return ≥ 1 span for a one-line sample (two-face).
  - `highlight_unknown_is_empty`: syntax `"zzz"` → empty vec.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement.** syntect `SyntaxSet` from `two_face::syntax::extra_newlines()`, themes: light `InspiredGitHub`, dark `base16-ocean.dark` from syntect defaults; load lazily once (`OnceLock`). Highlight line by line, stop at `max_lines` or cancel. deps: `syntect = { version = "5.3", default-features = false, features = ["regex-onig", "default-themes", "parsing"] }`, `two-face = { version = "0.5", default-features = false, features = ["syntect-onig"] }`, `serde_json`.
- [ ] **Step 4:** run → PASS. Run `scripts/size.sh`; if two-face pushes the projected total over budget, switch to syntect's bundled syntaxes and drop `highlight_extras_present` (first item in the cut order) and say so in the commit.
- [ ] **Step 5: Commit** `feat(preview): text decoding, JSON pretty-print, syntax highlighting`.

### Task 3: Markdown model

**Files:** Create `crates/preview/src/markdown.rs`, `crates/preview/tests/markdown.rs`.

**Interfaces:**
- Produces:
  - `pub enum Inline { Text { s: String, bold: bool, italic: bool, strike: bool, code: bool, link: Option<String> }, FootnoteRef(String), Break }`
  - `pub enum Block { Heading { level: u8, content: Vec<Inline> }, Paragraph(Vec<Inline>), Code { lang: Option<String>, text: String }, Quote(Vec<Block>), List { ordered: bool, start: u64, items: Vec<ListItem> }, Table { align: Vec<Align>, header: Vec<Vec<Inline>>, rows: Vec<Vec<Vec<Inline>>> }, Rule, Image { src: String, resolved: Option<PathBuf>, alt: String }, FootnoteDef { label: String, blocks: Vec<Block> } }`
  - `pub struct ListItem { pub task: Option<bool>, pub blocks: Vec<Block> }`; `pub enum Align { None, Left, Center, Right }`
  - `pub fn markdown(text: &str, base_dir: &Path) -> Vec<Block>`

- [ ] **Step 1: Failing tests** (one GFM sample string):
  - `headings_and_emphasis`: `"# T\n\n**b** _i_ ~~s~~ `c`"` → `[Heading{1,[Text "T"]}, Paragraph[bold "b", " ", italic "i", " ", strike "s", " ", code "c"]]`.
  - `task_list`: `"- [x] done\n- [ ] todo"` → List items with `task == Some(true)` / `Some(false)`.
  - `table_alignment`: `"|a|b|\n|:-|-:|\n|1|2|"` → `Table{align:[Left,Right], header 2 cells, rows 1}`.
  - `footnote`: `"x[^1]\n\n[^1]: note"` → contains `FootnoteRef("1")` and `FootnoteDef{label:"1"}`.
  - `code_block_lang`: fenced ```` ```rust ```` → `Code{lang:Some("rust")}`.
  - `relative_image_resolves`: `"![a](img/p.png)"` with base `/tmp/x` → `Image{resolved:Some("/tmp/x/img/p.png")}`; `http://` src → `resolved: None`.
  - `link_kept`: `"[t](https://e.com)"` → `Text{link:Some("https://e.com")}`.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** with `pulldown-cmark = { version = "0.13", default-features = false }`, options: tables, tasklists, footnotes, strikethrough. Walk events with a block stack.
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5: Commit** `feat(preview): Markdown model (GFM)`.

### Task 4: CSV and archive listings

**Files:** Create `crates/preview/src/table.rs`, `crates/preview/src/archive.rs`, tests `crates/preview/tests/table.rs`, `crates/preview/tests/archive.rs`.

**Interfaces:**
- Produces:
  - `pub struct Table { pub header: Vec<String>, pub rows: Vec<Vec<String>>, pub truncated: bool }`
  - `pub fn csv_preview(path: &Path, delim: u8, max_rows: usize, cancel: &Cancel) -> Result<Table, Error>` (header = first record; flexible row lengths; invalid UTF-8 replaced lossily)
  - `pub struct ArchiveEntry { pub path: String, pub size: u64, pub modified: Option<std::time::SystemTime>, pub is_dir: bool }`
  - `pub struct Listing { pub entries: Vec<ArchiveEntry>, pub total_size: u64, pub truncated: bool }`
  - `pub fn list_archive(path: &Path, fmt: ArchiveFormat, max_entries: usize, cancel: &Cancel) -> Result<Listing, Error>` (never extracts)

- [ ] **Step 1: Failing tests:**
  - `csv_basic`: `"a,b\n1,2\n3,4\n"` → header `["a","b"]`, 2 rows.
  - `csv_quoted_newline`: `"a\n\"x\ny\"\n"` → row `["x\ny"]`.
  - `csv_row_cap`: 1,000 rows, max 200 → 200 rows, `truncated`.
  - `csv_ragged_rows_ok`: rows of 1 and 3 fields → no error.
  - `zip_lists_entries`: zip (written in-test with `zip::ZipWriter`) with `a.txt` (5 bytes) and `d/` → 2 entries, sizes right, `is_dir` right.
  - `tar_gz_lists_entries`: tar.gz written in-test (tar + flate2) → entries match.
  - `entry_cap`: zip with 150 entries, max 100 → 100 entries, `truncated`.
  - `truncated_zip_is_error_not_panic`: for every cut length `n` in 0..len step 7 of a valid zip, `list_archive` returns `Ok` or `Err`, never panics (Review Focus 4).
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** with `csv = "1.4"`, `zip = { version = "9", default-features = false, features = ["deflate"] }`, `tar = "0.4"`, `flate2 = "1"` (miniz_oxide backend).
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5: Commit** `feat(preview): CSV preview and archive listings`.

### Task 5: Mesh model and STL / OBJ / PLY / glTF loaders

**Files:** Create `crates/preview/src/mesh.rs`, `crates/preview/tests/mesh.rs`.

**Interfaces:**
- Produces:
  - `pub struct MeshObject { pub name: String, pub positions: Vec<[f32; 3]>, pub indices: Vec<u32>, pub color: Option<[f32; 4]>, pub transform: [f32; 16] /* column-major, applied at draw time */ }`
  - `pub struct Mesh { pub objects: Vec<MeshObject>, pub unit_mm: f32 /* 1.0 = millimetres; STL/OBJ/PLY assumed mm, glTF metres → 1000.0 */ }`
  - `impl Mesh { pub fn triangle_count(&self) -> usize; pub fn bounds(&self) -> ([f32; 3], [f32; 3]) /* after transforms, in mm */ }`
  - `pub fn load_mesh(path: &Path, fmt: MeshFormat, limits: &Limits, cancel: &Cancel) -> Result<Mesh, Error>` (dispatches `ThreeMf` to Task 6's `load_3mf`)

- [ ] **Step 1: Failing tests** (fixtures generated in code):
  - `stl_ascii_one_triangle`: ASCII STL with one facet → 1 object, 3 positions, 1 triangle, bounds `([0,0,0],[1,1,0])`.
  - `stl_binary_two_triangles`: binary STL (80-byte header, count 2) → `triangle_count()==2`.
  - `obj_two_objects`: OBJ with `o A` and `o B` → 2 objects named A, B.
  - `ply_ascii_quad`: ASCII PLY, 4 vertices, 1 quad face → 2 triangles (fan).
  - `gltf_minimal`: minimal glTF JSON with an embedded base64 buffer for one triangle → 1 triangle, `unit_mm == 1000.0`.
  - `triangle_limit`: binary STL claiming 6,000,000 triangles with `Limits{triangles: 5_000_000, ..}` → `Err(TooLarge)` without allocating them all.
  - `truncated_stl_no_panic`: every cut length of a valid binary STL → `Ok` or `Err`, no panic.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** with `stl_io = "0.11"`, `tobj = "4"`, `ply-rs = "0.1"`, `gltf = { version = "1.4", default-features = false }` (`Gltf::from_slice`; only embedded/`.glb` buffers and sibling `.bin` files; no image decoding). Check the binary STL triangle count against the limit before reading.
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5: Commit** `feat(preview): mesh model with STL, OBJ, PLY, glTF loaders`.

### Task 6: 3MF loader (incl. Bambu/Prusa production extension) and embedded thumbnail

**Files:** Create `crates/preview/src/threemf.rs`, `crates/preview/tests/threemf.rs`.

**Interfaces:**
- Consumes: `Mesh`, `MeshObject` (Task 5); `zip` (Task 4).
- Produces:
  - `pub fn load_3mf(path: &Path, limits: &Limits, cancel: &Cancel) -> Result<Mesh, Error>`
  - `pub fn thumbnail_3mf(path: &Path) -> Option<Vec<u8>>` — PNG bytes: the package thumbnail named in `_rels/.rels` (relationship type ending `/thumbnail`), else `Metadata/thumbnail.png`, else `Metadata/plate_1.png`.

Rules (3MF core + production extension): start at the root model named in `_rels/.rels`
(usually `3D/3dmodel.model`); `<object>` holds either a `<mesh>` or `<components>`; a
`<component objectid=.. p:path=".." transform="..">` refers to an object in another model part
(`p:path`) or the same part; `<build><item objectid transform>` places top-level objects.
Resolve recursively (depth ≤ 16, detect cycles), multiplying 3×4 transforms; each build item
becomes one `MeshObject` with transforms baked into `transform`. Colors: `<basematerials>`
`displaycolor` (and `pid/pindex` on object or triangle — use the object-level color only).
Units: `unit` attribute on `<model>` (millimeter default; micron, centimeter, inch, foot, meter).

- [ ] **Step 1: Failing tests** (packages written in-test with `zip::ZipWriter` + XML strings):
  - `single_mesh_package`: one object with a tetrahedron, one build item, no transform → 4 triangles, 1 object.
  - `production_extension_merge`: root `3D/3dmodel.model` has object 2 with `<component p:path="/3D/Objects/object_1.model" objectid="1" transform="1 0 0 0 1 0 0 0 1 10 0 0"/>`, build item for object 2 with transform translating y by 5; `3D/Objects/object_1.model` holds object 1 (unit cube) → bounds min `[10,5,0]`, max `[11,6,1]`.
  - `two_build_items_two_objects`: same object placed twice → 2 `MeshObject`s, triangle_count doubles.
  - `display_color`: basematerials `displaycolor="#FF0000FF"` referenced by the object → `color == Some([1,0,0,1])`.
  - `unit_inch`: `<model unit="inch">` → `unit_mm == 25.4`.
  - `thumbnail_from_rels` and `thumbnail_fallback_plate`: returns the PNG bytes written into the package.
  - `missing_part_is_malformed`: `p:path` to a part not in the zip → `Err(Malformed(_))` (Review Focus 4).
  - `component_cycle_is_malformed`: object 1 → component object 1 → `Err(Malformed(_))`.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** with `quick-xml` (streaming reader; namespace-agnostic local names; `p:path` matched by local name `path` in the production namespace).
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5: Real-file check (read-only):** `mdfind -onlyin ~ "kMDItemFSName == '*.3mf'"`; copy up to 3 into a temp dir; a throwaway test binary (or `#[ignore]` test reading `FERRITE_3MF_SAMPLES`) prints object count, triangles, bounds and whether a thumbnail was found. Note results in the commit message; fix any parse failure with a new synthetic test first.
- [ ] **Step 6: Commit** `feat(preview): 3MF loader with production extension and thumbnails`.

### Task 7: Office reading view text

**Files:** Create `crates/preview/src/office.rs`, `crates/preview/tests/office.rs`.

**Interfaces:**
- Produces: `pub fn office_reading_markdown(path: &Path, limit: usize) -> Result<String, Error>` (office_oxide `Document::open(path)?.to_markdown()`, truncated to `limit` bytes on a char boundary).

- [ ] **Step 1: Failing tests:** `docx_to_markdown`: a minimal .docx written in-test (zip with `[Content_Types].xml`, `word/document.xml` containing a heading-styled paragraph "Title" and a paragraph "Body") → output contains "Title" and "Body"; `not_office_is_error`: a text file → `Err`.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** with `office_oxide = { version = "0.1", default-features = false }`.
- [ ] **Step 4:** run → PASS. Run `scripts/size.sh`: if office_oxide adds > 1 MB stripped, stop and report the number to the owner before continuing (spec: "flag if > 1 MB").
- [ ] **Step 5: Commit** `feat(preview): Office reading-view text via office_oxide`.

### Task 8: `preview_ui` crate — renderer registry, async render, panic guard

**Files:** Create `crates/preview_ui/Cargo.toml`, `crates/preview_ui/src/lib.rs`, `crates/preview_ui/tests/registry.rs`. Modify workspace `Cargo.toml`, `crates/app/Cargo.toml` (depend on `preview_ui`).

**Interfaces:**
- Consumes: `preview::{Kind, detect, Limits, Cancel, Error}`.
- Produces:
  - `pub enum Purpose { Pane, Viewer }`
  - `pub struct Request { pub path: PathBuf, pub kind: Kind, pub purpose: Purpose, pub size: (f64, f64) /* points available */, pub dark: bool }`
  - `pub struct Facts(pub Vec<(String, String)>)` — label/value pairs shown under the pane preview (e.g. ("Dimensions", "4032 × 3024"), ("Triangles", "12,480"), ("Size (mm)", "42.0 × 18.5 × 7.2")).
  - `pub trait Prepared: Send { fn facts(&self) -> Facts; fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView>; }`
  - `pub trait Renderer: Sync { fn name(&self) -> &'static str; fn supports(&self, kind: &Kind, purpose: Purpose) -> bool; fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error>; }`
  - `pub fn pick(kind: &Kind, purpose: Purpose) -> &'static dyn Renderer` — first match in a static registry; the Quick Look fallback (Task 9) supports everything and is last.
  - `pub enum Rendered { View { view: Retained<NSView>, facts: Facts, renderer: &'static str }, Failed(String) }`
  - `pub fn render(req: Request, cancel: Cancel, mtm: MainThreadMarker, done: impl FnOnce(Rendered) + 'static)` — runs `prepare` on a background queue inside `std::panic::catch_unwind`, then `into_view` on the main thread; if `cancel` is set before delivery, drops the result without calling `done`. Panic or `Err` → `Failed("Can't preview this file")` (`Err(Cancelled)` → nothing).

- [ ] **Step 1: Failing tests** (`tests/registry.rs`, logic only, no window):
  - `pick_routes_by_kind`: `pick(&Kind::Markdown, Pane).name()=="markdown"`, `pick(&Kind::Mesh(Stl), Viewer).name()=="scene"`, `pick(&Kind::Binary, Pane).name()=="quicklook"`.
  - `panic_becomes_failed`: a test-only renderer whose `prepare` panics, run through the internal `prepare_guarded(r, req, cancel) -> Result<Box<dyn Prepared>, String>` → `Err("Can't preview this file")`.
  - `cancel_suppresses_done`: `prepare_guarded` with a pre-set cancel flag returns `Err` that `render` treats as silent (assert via the internal `should_deliver(&Result, &Cancel) -> bool` helper → false).
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** the registry with stub entries named `"image"`, `"svg"`, `"pdf"`, `"markdown"`, `"text"`, `"csv"`, `"archive"`, `"font"`, `"office"`, `"media"`, `"scene"`, `"quicklook"` (stubs return `Err(Unsupported)` until Tasks 9–12 fill them; `quicklook` is real in Task 9). Background work with `dispatch2` global queue, delivery with the main queue (same pattern as `in_background` in `crates/app/src/ui`).
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5: Commit** `feat(preview_ui): renderer registry with async, cancellable, panic-safe rendering`.

### Task 9: Apple-backed renderers — image, SVG, PDF, media, Office, Quick Look fallback

**Files:** Create `crates/preview_ui/src/apple.rs`; tests in `crates/preview_ui/tests/apple.rs` (run on the main thread via a test harness that creates `NSApplication` without activating it).

**Interfaces:**
- Consumes: Task 8 traits; `preview::office_reading_markdown` (Task 7) for Office in the viewer.
- Produces renderers `image`, `svg`, `pdf`, `media`, `office`, `quicklook` registered in Task 8's table.
  - image: Pane → `CGImageSource` thumbnail (`CreateThumbnailFromImageAlways`, `ThumbnailWithTransform`, `ThumbnailMaxPixelSize` = pane size × backing scale) in an `NSImageView`; Viewer → full image in a zoomable `NSScrollView` (magnification 0.1–8×); animated GIF via `NSImageView.animates`. Facts: dimensions, color profile name, camera model if present (EXIF).
  - svg: `NSImage(contentsOfURL)`; if nil or zero size → delegate to quicklook.
  - pdf: Pane → CoreGraphics page 1 at pane width; Viewer → `PDFView` (autoScales, display single-page-continuous) with a `PDFThumbnailView` sidebar. Facts: pages, title/author.
  - media: `AVPlayerView`; Pane attaches the `AVPlayer` only when Play is pressed (shows a poster frame from `AVAssetImageGenerator` until then). Facts: duration, dimensions/codec.
  - office: Pane → `QLThumbnailGenerator` image; Viewer → `QLPreviewView` plus a segmented control "Page | Reading": Reading shows `office_reading_markdown` rendered by the Markdown renderer (Task 10).
  - quicklook: Pane → `QLThumbnailGenerator` (size = pane), else the file icon; Viewer → `QLPreviewView`.

- [ ] **Step 1: Failing tests:** `image_pane_is_downscaled`: a 4000×3000 PNG written in-test → pane prepare at (300, 300) yields an image whose largest side ≤ 600 px (2× scale) and facts contain ("Dimensions", "4000 × 3000"); `pdf_facts_pages`: a 3-page PDF created with CoreGraphics in-test → facts contain ("Pages", "3"); `svg_falls_back`: an invalid `.svg` → renderer used is `quicklook`.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** using `objc2-image-io`, `objc2-core-graphics`, `objc2-pdf-kit`, `objc2-av-kit`, `objc2-av-foundation`, `objc2-quick-look-ui`, `objc2-quick-look-thumbnailing` (all 0.3.2, workspace deps).
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5: Commit** `feat(preview_ui): image, SVG, PDF, media, Office and Quick Look renderers`.

### Task 10: Text, code, JSON and Markdown renderers

**Files:** Create `crates/preview_ui/src/textview.rs`; tests `crates/preview_ui/tests/textview.rs`.

**Interfaces:**
- Consumes: `read_text`, `decode_utf`, `pretty_json`, `highlight`, `Theme`, `Span` (Task 2); `markdown`, `Block`, `Inline` (Task 3).
- Produces renderers `text` (Text, Code, Json) and `markdown`, plus
  - `pub fn attributed_code(text: &str, spans: &[Span], mtm) -> Retained<NSAttributedString>` (monospaced system font 12 pt)
  - `pub fn attributed_markdown(blocks: &[Block], dark: bool, mtm) -> Retained<NSAttributedString>` — headings (system font, sizes 24/20/17/15/13/13 bold), paragraphs 13 pt, inline bold/italic/strike/code/link (`NSLinkAttributeName`), lists with bullets/numbers and ☑/☐ for tasks, block quotes (indented, secondary color), code blocks (monospaced, highlighted via `highlight` with the fence language, light background), tables via `NSTextTable`/`NSTextTableBlock` with header bold and column alignment, rules, images (resolved local paths only, scaled to text width) and footnotes at the end.
- Encoding fallback: when `read_text` returns `Unsupported`, decode with `NSString stringEncodingForData:encodingOptions:convertedString:usedLossyConversion:`; the facts show the encoding name.
- Both renderers use a non-editable, selectable `NSTextView` in an `NSScrollView`; Viewer adds a line-number ruler for code and supports ⌘F (`usesFindBar`).

- [ ] **Step 1: Failing tests:** `markdown_heading_is_bold_large` (attribute at index 0 of `# T` has a bold font ≥ 20 pt); `markdown_link_attribute` (`[t](https://e.com)` → `NSLinkAttributeName` present); `markdown_table_uses_text_table` (paragraph style of a table cell has a non-empty `textBlocks`); `code_spans_colored` (`fn main(){}` with `rs` → foreground color at index 0 differs from index 3's); `latin1_detected_by_nsstring` (bytes `caf\xE9` → string "café", facts encoding contains "Latin" or "Windows").
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5: Commit** `feat(preview_ui): text, code, JSON and Markdown renderers`.

### Task 11: CSV, archive and font renderers

**Files:** Create `crates/preview_ui/src/tables.rs`; tests `crates/preview_ui/tests/tables.rs`.

**Interfaces:**
- Consumes: `csv_preview`, `Table` (Task 4); `list_archive`, `Listing` (Task 4).
- Produces renderers `csv` (view-based `NSTableView`, one column per header field, cells single-line tail-truncated, column widths from the first 50 rows capped at 300 pt), `archive` (`NSOutlineView` tree built from entry paths: Name, Size, Date Modified; names middle-truncated), `font` (`CTFontManagerCreateFontDescriptorsFromURL`; Pane: font name + "The quick brown fox jumps over the lazy dog" at 24 pt; Viewer: plus A–Z, a–z, 0–9 and a character grid). Facts: rows × columns (with "first N" when truncated); entries + total uncompressed size; font family/style/glyph count.

- [ ] **Step 1: Failing tests:** `csv_columns_match_header` (3-column CSV → table with 3 columns titled from the header); `archive_tree_nests` (entries `a/b.txt`, `a/c.txt` → one top-level node `a` with 2 children); `long_cell_truncates` (a 500-char cell → its text field's `lineBreakMode` is truncating and `usesSingleLineMode` true).
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5: Commit** `feat(preview_ui): CSV, archive and font renderers`.

### Task 12: 3D renderer (SceneKit) for meshes, 3MF and USDZ

**Files:** Create `crates/preview_ui/src/scene.rs`; tests `crates/preview_ui/tests/scene.rs`.

**Interfaces:**
- Consumes: `load_mesh`, `Mesh`, `MeshObject` (Task 5); `load_3mf`, `thumbnail_3mf` (Task 6).
- Produces renderer `scene` and
  - `pub fn scene_for(mesh: &Mesh, mtm) -> Retained<SCNScene>` — one `SCNNode` per `MeshObject` (`SCNGeometrySource` positions + per-face normals computed in Rust, `SCNGeometryElement` triangles), `transform` applied, material = object color or a neutral light grey (physically based, lit), scaled from `unit_mm` to millimetres, a camera framing `bounds()` from a 3/4 view, a soft grid floor under the model, default lighting.
  - Pane: 3MF with a thumbnail → that PNG in an `NSImageView`, no mesh parsing; otherwise `SCNRenderer` snapshot at pane size (one frame, then the scene is dropped).
  - Viewer: `SCNView` with `allowsCameraControl`, toolbar actions Reset View, Fit, Wireframe (toggle `SCNDebugOptions`/fill mode lines), and an object list (popover) for multi-object files; USDZ via `SCNScene(URL:)`.
  - Facts: triangles, objects, size in mm `"W × D × H"` (one decimal), units.

- [ ] **Step 1: Failing tests:** `scene_has_node_per_object` (2-object Mesh → 2 geometry nodes); `normals_count_matches` (1 triangle → geometry source with 3 normals); `facts_size_mm` (unit cube in inches → ("Size (mm)", "25.4 × 25.4 × 25.4")); `pane_uses_3mf_thumbnail` (synthetic 3MF with a thumbnail → prepared view is an `NSImageView`, mesh not loaded — assert via a counter incremented by `load_3mf`).
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** with `objc2-scene-kit = "0.3.2"`.
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5: Commit** `feat(preview_ui): SceneKit renderer for STL, 3MF, OBJ, PLY, glTF, USDZ`.

### Task 13: Preview pane in the window (and gallery)

**Files:** Create `crates/app/src/ui/preview_pane.rs`. Modify `crates/app/src/ui/window.rs` (split item after content, selection callback ~line 1196, state), `crates/app/src/ui/menu.rs` (View menu), `crates/app/src/ui/gallery_view.rs`, `crates/app/src/ui/testdriver.rs`.

**Interfaces:**
- Consumes: `preview_ui::{render, pick, Request, Purpose, Rendered, Facts}`; `preview::{detect, double_click_to_viewer, viewer_supports}`; index folder size (`index_service::folder_size`, `item_count`).
- Produces:
  - `pub struct PreviewPane` with `pub fn new(mtm, on_view: Box<dyn Fn(PathBuf)>, on_open_with: Box<dyn Fn(PathBuf)>) -> Retained<Self>`, `pub fn view(&self) -> Retained<NSView>`, `pub fn show(&self, selection: &[PathBuf])` (debounced 80 ms; cancels the previous render), `pub fn clear(&self)`.
  - Window: `toggle_preview_pane` (selector `togglePreviewPane:`, View ▸ "Show Preview" ⇧⌘P, checkmark reflects state), state persisted per window and as the default in user defaults key `showPreviewPane` (default `true` for list and icon views; gallery keeps its own preview).
  - Test-driver commands: `preview <path>` (select + wait for render, dump `{"renderer", "ms", "facts"}`), `previewpane on|off`, `previewlayout` (dump every label in the pane with its frame and whether it lies inside the pane's bounds).

Behaviour: one file → preview + facts (name, kind, size, modified, then renderer facts) +
buttons "View in Ferrite Viewer" (hidden when `!viewer_supports`) and "Open with ⟨default app
name⟩"; folder → icon, size from the index, item count, 3 largest children; several items →
count + total size; dataless file (`st_flags & SF_DATALESS`) → icon + facts + "Download and
Preview" button (reads the file only when pressed); file gone → "No longer available".
Gallery view: replace its `QLPreviewView` with the pane's preview area, `quicklook` renderer as
fallback.

- [ ] **Step 1: Failing background-driver checks** in a test script under `crates/app/tests/` (pattern of existing background checks): select a `.md` → renderer `markdown`, facts include Size; select a `.3mf` with thumbnail → renderer `scene`, < 150 ms; select a folder → facts include item count; toggle pane off → pane view hidden and pane memory released.
  - **rapid-select (Review Focus 1):** select 40 large JPEGs (generated, 6000×4000) at 20 ms intervals, wait 1 s, `mark` memory: ≤ idle-with-pane + 30 MB; only the last file's render was delivered.
  - **deleted while shown (Review Focus 2):** select a file, delete it from disk, trigger refresh → pane shows "No longer available".
  - **long-name layout (Review Focus 5):** a file named with 250 characters incl. unicode → `previewlayout` reports every label inside the pane bounds, single-line, truncating.
  - **dataless:** a file with `SF_DATALESS` simulated via a test hook flag → no read happens until "Download and Preview".
- [ ] **Step 2:** `scripts/bgtest.sh` on the script → FAIL.
- [ ] **Step 3: Implement.** Labels: `NSTextField labelWithString`, `usesSingleLineMode`, `lineBreakMode` middle (names/paths) or tail (values), Auto Layout leading/trailing pinned to the pane, low horizontal compression resistance.
- [ ] **Step 4:** checks → PASS; `cargo test --workspace` green.
- [ ] **Step 5: Commit** `feat(app): preview pane with facts, actions and gallery integration`.

### Task 14: Viewer mode process

**Files:** Create `crates/app/src/ui/viewer.rs`, `crates/app/src/ui/viewer_link.rs`. Modify `crates/app/src/main.rs`, `crates/app/src/ui/mod.rs`.

**Interfaces:**
- Consumes: `preview_ui::{render, Request, Purpose::Viewer}`; `fs_core` folder listing + `SortKey` sort.
- Produces:
  - `main.rs`: `if std::env::args().nth(1).as_deref() == Some("--viewer") { app::ui::viewer::run() } else { app::ui::run() }`.
  - `viewer::run()` — NSApplication (Regular policy; Background policy when `FERRITE_BACKGROUND=1`), reads commands from stdin on a background thread, one line each, tab-separated:
    - `open\t<path>\t<sort: name|modified|size|kind>\t<asc|desc>`
    - writes to stdout: `reveal\t<path>` (Show in Ferrite), `closed` when its last window closes, then exits.
  - Viewer window: title = file name (middle-truncated by AppKit), toolbar per spec §5.3 (Zoom In/Out/Actual Size where the renderer supports it, Find, Copy, Share, Open with ⟨app⟩, Show in Ferrite), ←/→ load the previous/next file of the same folder in the given sort (hidden files excluded, folders skipped), ⌘W closes, file gone → "No longer available" (Review Focus 2).
  - `viewer_link::open_in_viewer(path: &Path, sort: SortKey, ascending: bool)` — spawns `current_exe() --viewer` (stdin/stdout piped, env inherited) if no live child, writes the `open` line; a reader thread handles `reveal` (navigate the front window to the parent and select the item) and `closed`/EOF (drop the child handle).
  - Test-driver in viewer mode: `FERRITE_TEST_SCRIPT` works there too; new commands `viewerdump` (front window: file, renderer, facts, window count) and `viewernext`/`viewerprev`.

- [ ] **Step 1: Failing checks:** (a) unit test in `viewer_link` for the line protocol: `encode_open(path, SortKey::Name, true) == "open\t/x/a b.md\tname\tasc\n"` and `parse_out("reveal\t/x/a b.md")` round-trips paths with spaces/tabs escaped as `\t` → `\\t`; (b) unit test `siblings(dir, current, SortKey::Name, asc)` returns the previous/next file names skipping folders and hidden files; (c) background run: Ferrite opens `notes.md` in the viewer (both in background mode) → `viewerdump` shows renderer `markdown`, 1 window; `viewernext` moves to the next file; closing → child exits, Ferrite's link drops it, a second open spawns a new child.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** run → PASS; confirm `ps` shows the child gone after `closed`.
- [ ] **Step 5: Commit** `feat(app): Ferrite Viewer as a child process of the same executable`.

### Task 15: Double-click routing, preference, ⌘O, quick panel

**Files:** Modify `crates/app/src/ui/window.rs` (`open_paths` ~line 1694, content callback `open`, `openSelection:`), `crates/app/src/ui/menu.rs`, `crates/app/src/ui/quick_panel.rs` (~line 197), `crates/app/src/ui/preview_pane.rs` (button wiring).

**Interfaces:**
- Consumes: `preview::{detect, double_click_to_viewer}`; `viewer_link::open_in_viewer` (Task 14).
- Produces:
  - `fn activate_paths(&self, paths: &[PathBuf])` — used by double-click (content callback `open`) and quick-panel double-click: for each regular file whose `detect` kind passes `double_click_to_viewer` and when the preference is on → `open_in_viewer` (with the window's current sort); everything else → existing `open_paths` behaviour (folders navigate, zip expands, apps/iWork/unsupported open in their app).
  - `openSelection:` (⌘O, File ▸ Open, context menu Open) keeps calling `open_paths` (default app, never the viewer).
  - Preference: user-defaults key `doubleClickOpensViewer` (default `true`), View menu checkable item "Double-Click Opens in Ferrite Viewer" (selector `toggleDoubleClickViewer:`).
  - Context menu: add "Open in Ferrite Viewer" under "Open" when `viewer_supports`.
  - Background mode: `open_in_viewer` is recorded by the test driver instead of spawning when `FERRITE_TEST_NO_VIEWER=1`.

- [ ] **Step 1: Failing checks:** unit test of the pure decision `fn route(kind: &Kind, is_dir: bool, pref: bool) -> Route { Viewer, Navigate, ExpandZip, DefaultApp }`: `.md`+pref → Viewer; `.md`+!pref → DefaultApp; `.zip` → ExpandZip; `.pages` → DefaultApp; folder → Navigate; `.3mf` → Viewer. Background check: double-click a `.stl` → viewer opened (recorded); ⌘O on the same file → default-app open recorded, viewer not.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** run → PASS; `cargo test --workspace`, `cargo clippy --workspace -- -D warnings` green.
- [ ] **Step 5: Commit** `feat(app): double-click opens Ferrite Viewer; ⌘O keeps the default app`.

### Task 16: Benchmarks, size check, snapshot

**Files:** Modify `scripts/bench.sh`; create `docs/perf/bench-m4.md`.

- [ ] **Step 1:** Add bench section "5. Preview & viewer": pane time-to-preview (median of 5) for a 12 MP HEIC, 48 MP JPEG, 56-page PDF, 100 KB `.md`, 1 MB `.rs`, 10k-row CSV, a 3MF with thumbnail, a 3MF without, a 1M-triangle STL, a .docx; viewer open time for the same; memory marks: idle pane hidden, idle pane visible, after each preview + 1 s, after viewer quit; bundle size from `scripts/size.sh`. Fixtures: generated into a temp dir, plus copies of owner files already used in the 2026-11-30 viewer benchmark if present (read-only copies).
- [ ] **Step 2:** Run bench to a scratch `BENCH_OUT`; check gates: idle-pane-visible within 2 MB of idle-pane-hidden; each preview settles ≤ +30 MB (report misses, soft); bundle ≤ budget (hard: if over, apply the cut order and re-run).
- [ ] **Step 3:** Also re-run the M3 build (`bench-m3`) the same day as the control (lesson from M2).
- [ ] **Step 4:** Write `docs/perf/bench-m4.md` (table: M3 control vs M4, plus per-format preview times) and commit `bench: M4 snapshot`. The owner decides when to cut a `bench-m4` branch.
