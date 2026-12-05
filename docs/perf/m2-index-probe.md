# M2 index checkpoint (Task 2) — boot disk, 2026-11-30

Release build, Apple M5 Pro, macOS 27.2. `ferrite-index-probe / <file>`.

| Measure | Result | Plan limit |
|---|---|---|
| Entries indexed (boot volume across firmlinks; other volumes excluded) | **21,132,776** | — |
| Folders unreadable without Full Disk Access (terminal's own access) | 332 | — |
| Full scan time | **269.6 s** (4.5 min) | ≤ 10 min ✅ |
| Write time | 2.4 s | — |
| Index file size | **1,889 MB** | ≤ 2 GB ✅ (close) |
| Peak memory **during** scan + write (RSS) | **5,177 MB** (transient) | — |
| Footprint of a fresh process with the index mapped and fully searched | **2.3 MB** | ≤ 60 MB ✅ |
| RSS of that process (clean, reclaimable mapped file pages, not footprint) | 773 MB | — |
| Single-threaded scan of all 21 M folded names | cold 561 ms, warm 524 ms | (parallel target < 100 ms) |

Conclusions
- Memory-mapping works: the open index costs ~2 MB of footprint; macOS reclaims the file pages.
- The scan's heap (5.2 GB peak) is not returned to the OS by the allocator, so **scanning runs in a separate helper process** that writes the file and exits; the app only maps finished files.
- Parallelising the name scan over the cores (Task 4) should bring a whole-disk query to ~50–60 ms warm.
- Follow-up (deferred): lower the scan peak (stream subtrees instead of building the whole tree first).
