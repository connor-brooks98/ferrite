# Ferrite M4 benchmarks — 2026-12-02 (fix round 1, HEAD after the viewer-leak fixes)

macOS 27.2, Apple M5 Pro, release builds, `SKIP_FINDER=1`. Median of 5 runs unless noted.
Control: the M3 snapshot (`bench-m3`, af23ee9), rebuilt in a scratch worktree and run the same
evening with the same `scripts/bench.sh` (`FERRITE_APP=`, `BENCH_ALLOW_REAL_DEFAULTS=1`).

Every launch now runs against a throwaway defaults suite that bench.sh seeds from a read-only
export of the owner's settings, so both builds see the same preferences (hidden files shown,
folder view settings). M3 predates `FERRITE_DEFAULTS_SUITE`, so it reads the real domain. bench.sh
backs that domain up and puts back, key by key, anything the run changed. For this run: unchanged.
Background and test runs hold an App Nap exemption (see notes).

| Measure | M3 control | M4 |
|---|---|---|
| Launch → first folder listed | 320 ms (min 309, max 333) | 297 ms (min 284, max 352) |
| New window on ~/Documents | 156 ms (min 117, max 168) | 164 ms (min 141, max 178) |
| Search, filter 100k-item folder | q-file9 67.3 ms; q-file12345 41.2 ms; q-zzz 37.4 ms | q-file9 68.8 ms; q-file12345 35.3 ms; q-zzz 34.4 ms |
| Whole-disk search, engine (keystroke → results) | "invoice" 17 ms (80); "pdfs over 5 mb" 17 ms (87); "a" 89 ms (350) | "invoice" 29 ms (105); "pdfs over 5 mb" 15 ms (95); "a" 37 ms (173) |
| Index at search time | 10,655,113 entries, overlay 14 | same base, overlay 0 |
| Memory, idle, 3 separate launches (min / median / max) | 86 / 100 / 110 MB | pane visible, nothing selected: 69 / 70 / 74 MB |
| Memory, idle, pane hidden, 3 launches | — | 67 / 77 / 124 MB |
| Memory, idle, empty throwaway index (UI only), 3 launches | 70 / 70 / 70 MB | pane visible 51 / 51 / 51 MB; pane hidden 50 / 51 / 51 MB |
| Memory, idle in the section-4 sequence (single sample) | 108 MB | 81 MB |
| Memory, after a whole-disk search | 154 MB | 71 MB |
| Memory, quick panel built + queried | 165 MB | 69 MB |
| Memory, 100k-item folder open + searched | 150 MB | 117 MB |
| Index | relaunch → ready 106 ms, caught up 1.2 s | ready 106 ms, caught up 1.2 s |
| Bundle (`scripts/size.sh`, now part of bench.sh) | 4696 KB | 8504 KB (budget 8792 KB) |

## Gates

- Bundle ≤ 8792 KB (hard): **pass**, 8504 KB. That is +116 KB since the first snapshot, from the
  viewer-leak fixes.
- Idle, pane visible within 2 MB of pane hidden: **pass**, 51 vs 51 MB with the UI on its own
  (empty throwaway index). With the whole-disk index: 70 vs 77 MB median, but one hidden-pane
  launch read 124 MB, and the spread is larger than the gate.
- M4 idle vs M3 idle (+2 MB): M4 is lower. On the UI alone: 51 vs 70 MB. With the index: 70 vs
  100 MB.
- Each preview settles ≤ +30 MB at 1 s (soft): **miss for text**. Markdown (100 KB) +80 MB and
  1 MB Rust +84 MB at the 1 s mark. Back to +28 MB by the next mark (CSV, ~1.5 s later) and
  +10–16 MB after that. Everything else is ≤ +28 MB. The first snapshot's +5 and +12 MB were not
  comparable: a bisect over f55fdcb..04c9825 shows the same ~133 MB at every commit, so the
  viewer-leak fixes did not cause it. The cost is Core Animation's Metal context plus AppKit
  text checking, paid only when the pane window is actually drawn; in the first snapshot it
  wasn't.
- Back to baseline after deselecting (plan constraint): **miss**. 54 MB idle → 64 MB after the
  whole preview round and deselecting (+10 MB stays). Measured over 30 rounds below: the +10 to
  +15 MB is paid once, in the first round, and does not grow after that.

## Pane memory over repeated rounds (final review I7, 2026-12-03)

`scripts/pane_mem.sh`: one background Ferrite (throwaway defaults suite, empty temp index) runs
the section-5 pane sequence (the ten bench fixtures, selection → shown), deselects, waits, and
marks the footprint and the live heap (malloc bytes in use, purgeable zone excluded), round
after round. It sets `FERRITE_TEST_WAKE=1`, so the test driver posts an internal event after
each command. `-[NSApplication run]` keeps one autorelease pool open until the next event
arrives, and a background run gets none, so without the wake every autoreleased object since
launch stays (for example each text preview's NSTextSelectionManager), which a user's next
mouse move would free.

| | Base | Round 1 | Round 5 | Round 12 | Round 22 | Round 24 | Round 30 | Slope, rounds 2–30 |
|---|---|---|---|---|---|---|---|---|
| Footprint (MB) | 51.9 | 67.3 | 68.9 | 70.2 | 75.1 | 64.9 | 66.5 | −0.06 MB/round |
| Live heap (MB) | 25.9 | 30.6 | 30.8 | 30.8 | 30.9 | 31.1 | 31.2 | +0.02 MB/round |

**Plateau.** The first round costs about +15 MB of footprint and +5 MB of heap (framework
loading: ImageIO, PDFKit, Quick Look, the text system). After that the footprint rises
slowly to about 75 MB and then drops back to about 65 MB: a sawtooth of freed memory the
allocator keeps, then hands back. The live heap is flat.

Before the fix in this round the live heap grew linearly: +0.07 to +0.08 MB per round
(29.3 → 30.3 MB over 12 rounds; 30.3 → 32.5 MB over 30), about 7 KB per preview. Two causes:

- The pane built a new row of labels for every fact of every selection. On macOS 27, each
  text field added to a window leaves AppKit KVO dependency records behind (from its glass
  material context) that outlive the field. That was about 37 records per preview with the
  pane on and none with it hidden. The pane now reuses its fact rows (e6ed984).
- The autorelease pool above, only in background runs: test-driver artifact, handled by
  `FERRITE_TEST_WAKE`.

The +0.02 MB/round left (about 2 KB per preview) is the same AppKit records for the text
fields inside each new preview view (table cells, text views), which are created fresh by
design.

## Preview & viewer (median of 5)

From a section-5 rerun with the settled baselines below. The full run took its pane baseline
3 s after launch, while the footprint was still settling (112–127 MB, falling to ~54 MB), which
made every delta negative. Section 5 now waits 15 s before its baselines.

| File | Pane renderer | Pane: selection → shown (median) | Pane render | Pane footprint +1 s (vs idle) | Viewer renderer | Viewer render (median) | Viewer process footprint, first round: open → 1 s after its window closed |
|---|---|---|---|---|---|---|---|
| photo12.heic | image | 320 ms (min 219, max 350) | 105 ms | 59 MB (+4) | image | 15 ms | 66 → 46 MB |
| photo48.jpg | image | 344 ms (min 233, max 396) | 126 ms | 58 MB (+4) | image | 15 ms | 118 → 45 MB |
| doc56.pdf | pdf | 231 ms (min 97, max 234) | 11 ms | 61 MB (+6) | pdf | 16 ms | 300 → 225 MB |
| notes100k.md | markdown | 272 ms (min 165, max 296) | 56 ms | 134 MB (+80) | markdown | 40 ms | 256 → 215 MB |
| code1m.rs | text | 279 ms (min 209, max 348) | 121 ms | 138 MB (+84) | text | 694 ms | 253 → 211 MB |
| rows10k.csv | csv | 232 ms (min 108, max 233) | 17 ms | 82 MB (+28) | csv | 18 ms | 219 → 195 MB |
| part-thumb.3mf | scene | 206 ms (min 98, max 210) | 15 ms | 82 MB (+28) | scene | 21 ms | 309 → 162 MB |
| part-nothumb.3mf | quicklook | 231 ms (min 206, max 278) | 14 ms | 70 MB (+16) | scene | 19 ms | 299 → 278 MB |
| mesh1m.stl | quicklook | 247 ms (min 210, max 1334) | 28 ms | 66 MB (+12) | scene | 42 ms | 526 → 322 MB |
| report.docx | office | 233 ms (min 226, max 625) | 12 ms | 65 MB (+10) | office | 20 ms | 304 → 250 MB |
| owner-photo12.heic | image | 333 ms (min 271, max 338) | 114 ms | 69 MB (+15) | image | 17 ms | 263 → 229 MB |
| owner-photo48.jpg | image | 293 ms (min 291, max 320) | 78 ms | 67 MB (+13) | image | 15 ms | 204 → 126 MB |
| owner-slides.pdf | pdf | 232 ms (min 200, max 240) | 12 ms | 66 MB (+12) | pdf | 17 ms | 328 → 181 MB |
| owner-script.docx | office | 231 ms (min 189, max 514) | 12 ms | 66 MB (+11) | office | 22 ms | 154 → 152 MB |
| owner-big.pptx | office | 231 ms (min 226, max 432) | 11 ms | 66 MB (+11) | office | 15 ms | 213 → 166 MB |
| big50m.txt | — | — | — | — | text | 42 ms | 380 → 242 MB |

- Pane idle (visible, nothing selected) in this run, 15 s after launch: 54 MB (3 s after launch: 112 MB); after deselecting: 64 MB.
- Viewer process peak footprint over the whole run (one process, files opened and closed in turn): 743 MB.
- Viewer cold open (spawn the viewer process → first file rendered): 516 ms; viewer footprint then 111 MB.
- Ferrite footprint before the viewer: 66 MB; after the viewer quit: 52 MB (viewer process: closed).
- Previews over +30 MB after 1 s (soft gate): notes100k.md +80 MB, code1m.rs +84 MB.

- "Pane: selection → shown" is `total_ms` (selection to pane loaded). "Pane render" is
  `render_ms` (render start to view installed).
- The selection times are bimodal: ~100 ms or ~230 ms, and the median lands on the upper mode.
  That looks like the selection debounce; it is not render time.
- For `quicklook` rows (3MF without a package thumbnail, STL) the render time is only the time to
  install the Quick Look view. Quick Look paints later, out of process, so these rows aren't
  comparable with the in-process renderers. The 1M-triangle STL's first, cold preview took 1.3 s.
- "Viewer render" is the viewer's `render_ms` in an already-running viewer. Cold open (spawn the
  viewer → first file rendered) is measured for one file.
- Fixtures are generated by `scripts/fixtures.sh` into the bench temp folder. `owner-*` rows are
  read-only copies (`FERRITE_BENCH_SAMPLES`).

### 50 MB text in the viewer (main-thread `into_view`)

Measured with a standalone harness (preview_ui `prepare` then `into_view` at 900×700, viewer purpose,
release, 5 runs; measured before the viewer-leak fixes):

| File | prepare (background) | into_view (main) |
|---|---|---|
| 50 MB `.txt` (609,756 lines) | 13–18 ms | 21–42 ms |
| 48 MB `.rs` (highlighting capped) | 325–336 ms | 75–102 ms |
| 1 MB `.rs` (fully highlighted) | 607–610 ms | 114–115 ms |

In the app, at HEAD, the 50 MB `.txt` shows in 42 ms and the 1 MB `.rs` in 694 ms (mostly
highlighting off the main thread).

## Notes (M4 snapshot, fix round 1)

- **The "3× slower whole-disk search" in the first snapshot was App Nap, not code.** M4 background
  windows no longer restore the saved frame (e0c18cb), so the window was fully covered and macOS
  napped the process (threads in the background band). M3 restored the owner's near-full-width
  frame, so part of its window stayed visible and it wasn't napped. Diagnosis:
  `.superpowers/sdd/2026-11-30-m4-preview-viewer/search-regression-diagnosis.md`.
- **Fix:** background and test-driver runs, the app and the viewer child alike, now hold an
  `NSProcessInfo` activity (`UserInitiatedAllowingIdleSystemSleep`) for the life of the process.
  With it, M4's engine times are 15–37 ms.
- **Index state, not build:** the first snapshot searched with a ~216k-entry overlay (a Word
  update, Photos journals). Since then the index has compacted to a new base (10.66M entries,
  overlay 0–14), so both builds are back near the M3 snapshot's 16–25 ms (M3 "a" 89 ms today). The overlay count is
  now printed with the search numbers.
- **Package check moved after the name test.** The overlay loop in `query::matcher` now checks
  "inside a package" only for names that match (results unchanged; new test
  `overlay_entries_inside_a_package`). With today's near-empty overlay the effect doesn't show in
  these numbers. It matters when the overlay is large.
- **Idle memory.** Today's numbers are much lower than the first snapshot's (M3 216 → 100 MB, M4
  142 → 70 MB with the index). That run did ~40 s of index catch-up per launch over the 216k
  overlay; this run did 1.2 s. With an empty index the idle mark is flat across launches for both
  builds (M3 70, M4 51 MB). Swings with the real index track the index's catch-up work.
- **Viewer memory after the leak fixes (7537ee0..8ca48bc).** In the same 5-round run (one viewer
  process, every file opened and closed in turn, ≤ 2 windows):
  - Footprint at the end of each round: 380 → 479 → 534 → 541 → 501 MB. Before the fixes:
    528 → 1,070 → 1,422 → 1,528 → 1,637 MB.
  - Peak 743 MB (was 2,012). Live heap at the round ends: 81.0 → 83.6 MB, flat.
  - The footprint plateaus from round 3. What remains is freed memory the allocator keeps
    (macOS takes it back), not retention.
  - Ferrite returns to 52 MB after the viewer quits.
- **Defaults hygiene.** Three independent exports of the owner's `com.ferrite.Ferrite`: before,
  between and after the two runs.
  - The M3 control's key-by-key restore left it unchanged.
  - Between the start and the end of the M4 run, `NSWindow Frame FerriteBrowser` (width 1909 →
    1910) and `NSTableView Columns v3 FerriteList` changed. M4 doesn't write either key in
    background runs: frame autosave and table-column autosave are both off in background mode. So
    these came from the owner's own Ferrite (the M3 review build), which was running and in use
    throughout.
- Launch and new-window times match M3. The added frameworks cost nothing measurable.
