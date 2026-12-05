# Benchmark snapshot: M2 (whole-disk index and search)

2026-11-30, macOS 27.2, Apple M5 Pro (24 GB), release build, median of 5 runs, all runs in the
background (Finder windows counted before and after: 1 → 1, the owner's own).
Index: 20,944,436 entries, 2.0 GB of index files (1.87 GB for the startup disk).

The machine was measurably slower today than when `bench-m1` ran, so the `bench-m1` build was
rebuilt and re-run today as a control ("M1 today"). Regressions are judged against that.

| Measure | bench-m1 (then) | M1 today (control) | M2 | M2 vs M1 today |
|---|---|---|---|---|
| Launch → first folder listed | 281 ms | 349 ms | 384 ms | +10% |
| New window on ~/Documents | 160 ms | 107 ms | 113 ms | +6% |
| Filter a 100k-item folder (file9 / file12345 / zzz) | 47.6 / 13.7 / 21.1 ms | 48.5 / 30.3 / 25.6 ms | 29.9 / 14.2 / 10.9 ms | faster |
| Spotlight `mdfind -name invoice` | 18 ms | 19 ms | 17 ms | — |
| Memory, idle (one window) | 48 MB | 53 MB | 73 MB | +20 MB (at the flag line) |
| Memory, 100k-item folder open + filtered | 159 MB | 160 MB | 211 MB | +51 MB |
| Finder idle (with the owner's windows) | 253 MB | 175 MB | 175 MB | — |

New in M2:

| Measure | Ferrite | Spotlight / Finder |
|---|---|---|
| Full index build (helper process) | 67 s warm caches; 270 s cold (probe); 5.2 GB peak, in the helper only | always running |
| Relaunch → index ready / caught up on changes made while closed | 116 ms / 6.7 s (index stays searchable meanwhile) | — |
| Whole-disk "invoice", same query repeated | engine 21–36 ms | `mdfind -name invoice` 17 ms |
| Whole-disk, bench mix right after launch: "invoice" / "pdfs over 5 mb" / "a" | keystroke→results 279 / 263 / 436 ms (engine 134 / 97 / 275 ms) | 17 / 25 / 15,571 ms |
| Memory after a whole-disk search | 89 MB | — |
| Memory with the quick panel built and queried | 89 MB | — |

Keystroke→results includes the 60 ms typing pause before a search starts. The bench mix
alternates three queries (one with 3.07M hits) soon after launch, before the index pages are in
memory, so it reads slower than repeated searches.

## What the snapshot caught (fixed in M2)

The first M2 run measured idle 138–306 MB and a frozen window after relaunch. Causes and fixes:

1. **UI stall behind change replay:** the index applied all changes since the first build under
   one lock while the window waited on it for folder sizes. Now changes are applied a folder at a
   time and the window never waits (sizes show "--" for that moment).
2. **Replay grew without bound:** the weekly/200k-change rebuild wasn't wired up. Now the helper
   rewrites the index in the background and the app swaps it in.
3. **Overlay memory:** any change copied the whole folder listing into memory, and cache folders
   in `~/Library` change every few seconds (Claude's cache 95,710 files; Preferences 28,000;
   Chrome; Spotlight). Owner decision: folders search hides by default (`~/Library`, `/Library`,
   `/System`, `/private`, `/usr`, `node_modules`/`target`/`.git`…) now track sizes only.
   Overlay after catch-up: 186,194 → 3,335 entries.
4. **Temp folders** (`/private/var/folders`, `/private/tmp`) are no longer indexed or watched.
5. **Folder sizes per keystroke:** the folder filter re-read sizes from the index on each key.

Remaining +20 MB idle over M1 is the index's deleted-entry bitmap (2.6 MB), the remaining
overlay, and allocator overhead from catch-up.
