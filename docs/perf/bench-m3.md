# Ferrite vs Finder benchmarks — 2026-12-01 23:41

macOS 27.2, Apple M5 Pro, release build. Median of 5 runs.

| Measure | Ferrite | Finder |
|---|---|---|
| Launch → first folder listed | 423 ms (min 348, max 431) | always running (not relaunched) |
| New window on ~/Documents | 206 ms (min 179, max 210) | skipped (SKIP_FINDER) |
| Search | filter 100k-item folder: q-file9: 59.9 ms; q-file12345: 38.7 ms; q-zzz: 31.5 ms | Spotlight: mdfind -name invoice: 20 ms; mdfind -onlyin ~/Documents -name pdf: 42 ms |
| Memory, idle (one window) | 141 MB | 157 MB |
| Memory, 100k-item folder open + searched | 138 MB | — |
| Index | 10,987,427 entries, 1.2G on disk; full build: already built (probe: 269.6 s for 21.1M entries, docs/perf/m2-index-probe.md); relaunch → ready 122 ms, caught up 2275 ms | Spotlight (always running) |
| Whole-disk search | "invoice": 78 ms keystroke→results (engine 16 ms, 18 hits); "pdfs over 5 mb": 85 ms keystroke→results (engine 15 ms, 618 hits); "a": 87 ms keystroke→results (engine 25 ms, 1,275,415 hits) | mdfind -name invoice: 23 ms; mdfind 'kMDItemContentTypeTree == com.adobe.pdf && kMDItemFSSize > 5000000': 32 ms; mdfind -name a: 19191 ms |
| Memory, after a whole-disk search | 164 MB | — |
| Memory, quick panel built + queried | 144 MB | — |

## Notes (M3 snapshot)

- Same-day control: the M2 build (`bench-m2`, 98a7e1e) was run first with `SKIP_FINDER=1`, but
  it cannot read the M3 index (it saw 42 entries, 85 s to ready), so its idle 82 MB is not
  comparable. M2's own snapshot on 2026-11-30: idle 73 MB with 20.9M entries.
- Idle memory, M3: 141 MB in this run; two profiling runs minutes later gave 108 MB and 140 MB.
  Clean mapped index pages are not counted. malloc stack logging at idle: ~76 MB live heap,
  spread across AppKit/window setup (~33 MB), folder listing reads and overlay refresh (~5 MB),
  Metal/IOSurface (~5 MB), no single large structure. Overlay: 3,160 entries.
  Open question for M6 (Polish): find the 35–65 MB growth over M2 and the run-to-run swing.
- Owner's Ferrite (M3 review build) was running during both runs.
- Index: 10,987,427 entries (M2: 20.9M — M3 tracks ~/Library, build folders and system areas
  as folder sizes only), relaunch → ready 122 ms (M2 snapshot: ~380 ms launch path), caught up 2.3 s.
- Finder new-window timing skipped (it opens windows on screen; owner's background-only rule).
