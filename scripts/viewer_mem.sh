#!/bin/zsh
# Ferrite Viewer memory check (background only: FERRITE_BACKGROUND=1, nothing is activated, a
# throwaway index and defaults suite). A viewer process opens and closes files round after
# round, with a small anchor window keeping it alive; its footprint is taken SETTLE_MS after each
# round's last window closed (12 s: SceneKit frees a mesh about 10 s after its window closes).
#
# Two kinds of case:
#   bounded   (ROUNDS rounds, default 4): fails if any round ends more than MARGIN_MB above the
#             footprint right after launch, or the last round ends more than LIMIT_MB above the
#             first. For formats whose memory comes back when their window closes.
#   no-growth (GROWTH_ROUNDS rounds, default 15): two least-squares slopes over the rounds after
#             WARMUP, both reported by the viewer after each round's windows closed:
#             - held memory = live heap (malloc bytes in use + the viewer allocator's mapped
#               blocks) + non-volatile purgeable memory + graphics memory (kernel ledgers:
#               CoreGraphics' decoded-image cache, IOSurfaces, Metal). Fails above SLOPE_MB per
#               round. Freed memory an allocator keeps and volatile purgeable memory (which the
#               system may drop) are not in it.
#             - footprint, as a loose backstop for anything held memory cannot see (framework
#               vm_allocate/mmap). Fails above FOOT_SLOPE_MB per round.
#             For formats where macOS frameworks keep a flat share after close (PDFKit's Live
#             Text, the text system's freed storage: accepted, but it must not grow) and for
#             MIXED=1.
#
#   scripts/viewer_mem.sh            → the bench fixture set (scripts/fixtures.sh) plus an
#                                      EXIF-rotated 48 MP JPEG, one viewer process per file
#   scripts/viewer_mem.sh f1 f2 ...  → these files (read only), one case each
#   MIXED=1 scripts/viewer_mem.sh [f…] → all files in one viewer, opened in turn (no-growth)
#   NOGROWTH="doc56.pdf big50m.txt"  → file names checked for no growth instead of a bound
#   ROUNDS GROWTH_ROUNDS WARMUP SETTLE_MS MARGIN_MB LIMIT_MB SLOPE_MB FOOT_SLOPE_MB FERRITE_APP,
#   SNAP_ROUNDS SNAP_DIR: see below
set -uo pipefail
cd "${0:A:h}/.."
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
ROUNDS=${ROUNDS:-4}
GROWTH_ROUNDS=${GROWTH_ROUNDS:-15}
WARMUP=${WARMUP:-3}
SETTLE_MS=${SETTLE_MS:-12000}
MARGIN_MB=${MARGIN_MB:-60}
LIMIT_MB=${LIMIT_MB:-60}
# 2 MB/round of held memory: measured slope standard errors in passing runs are ≤ 0.02 MB/round
# (PDF, 50 MB text, MIXED), so 2 is far above 3 × SE; an injected 3 MB/round malloc leak
# (FERRITE_VIEWER_TEST_LEAK_KB) measures +3.0 MB/round and fails, and so does one 183 MB
# non-volatile purgeable block (a decoded 48 MP image) every 4 rounds
# (FERRITE_VIEWER_TEST_LEAK_PURGEABLE_KB / _EVERY).
SLOPE_MB=${SLOPE_MB:-2}
# 20 MB/round of footprint: freed memory the system allocator keeps makes the MIXED footprint
# climb 5–14 MB/round until macOS takes it back (a sawtooth). Passing runs measured slopes of
# −6.6 to +9.4 MB/round, at most 12.3 with 3 standard errors added. One retained 183 MB image
# every 3 to 6 rounds, added to each of those runs, gives +27 to +72 MB/round.
FOOT_SLOPE_MB=${FOOT_SLOPE_MB:-20}
NOGROWTH=(${=${NOGROWTH:-doc56.pdf big50m.txt}})
# Attribution: SNAP_ROUNDS="3 15" saves `vmmap`, `heap` and `footprint` of the viewer process
# after those rounds' marks (the viewer idles SNAP_WAIT_MS meanwhile) into SNAP_DIR. With
# SNAP_DIR set, each case's driver dumps (viewer.out) are kept there too.
SNAP_ROUNDS=(${=${SNAP_ROUNDS:-}})
SNAP_DIR=${SNAP_DIR:-}
# Default: a temp folder of its own (kept after the run, unlike WORK), never inside the repo.
(( $#SNAP_ROUNDS )) && SNAP_DIR=${SNAP_DIR:-$(mktemp -d -t ferrite-viewer-mem-snap)}
[[ -n $SNAP_DIR ]] && echo "snapshots and driver dumps go to $SNAP_DIR"
SNAP_WAIT_MS=${SNAP_WAIT_MS:-20000}
WORK=$(mktemp -d -t ferrite-viewer-mem)
SUITE=com.ferrite.Ferrite.test-viewermem
defaults delete $SUITE >/dev/null 2>&1
trap 'defaults delete $SUITE >/dev/null 2>&1; rm -rf $WORK' EXIT
mkdir -p $WORK/fx
FILES=("$@")
if (( ! $#FILES )); then
  source scripts/fixtures.sh
  make_fixtures $WORK/fx
  make_rotated $WORK/fx/photo48.jpg $WORK/fx/photo48-rot6.jpg
  FILES=($WORK/fx/{photo48.jpg,photo48-rot6.jpg,photo12.heic,doc56.pdf,notes100k.md,code1m.rs,rows10k.csv,part-thumb.3mf,part-nothumb.3mf,mesh1m.stl,report.docx,big50m.txt})
fi
print anchor > $WORK/anchor.txt

failed=0
n=0
# run_case MODE ROUNDS FILE...
run_case() {
  local mode=$1 rounds=$2; shift 2
  local out=$WORK/case$((++n)) f r i
  mkdir -p $out/idx/roots
  { print "viewerwait\nwait 2000\nmark base"
    for r in {1..$rounds}; do
      for f in "$@"; do print "vieweropen ${f:A}\nviewerwait\nviewerdump open|$r\nviewerclose"; done
      print "wait $SETTLE_MS\nmark end|$r"
      # A snapshot round idles after its mark, so vmmap sees the same state the mark measured.
      (( ${SNAP_ROUNDS[(Ie)$r]} )) && print "wait $SNAP_WAIT_MS"
    done
    print "viewerclose"; } > $out/viewer.txt
  { print "wait 1500\nviewer $WORK/anchor.txt"
    for i in {1..200}; do print "viewerwaitclosed"; done
    print "quit"; } > $out/main.txt
  FERRITE_INDEX_DIR=$out/idx FERRITE_INDEX_ROOTS=$out/idx/roots FERRITE_DEFAULTS_SUITE=$SUITE \
  FERRITE_VIEWER_TEST_SCRIPT=$out/viewer.txt FERRITE_VIEWER_TEST_OUT=$out/viewer.out \
  FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$out/main.txt FERRITE_TEST_OUT=$out/main.out \
    $APP >/dev/null 2>&1 &
  local pid=$!
  local snapped=() vpid
  for _ in {1..36000}; do
    kill -0 $pid 2>/dev/null || break
    for r in $SNAP_ROUNDS; do
      (( ${snapped[(Ie)$r]} )) && continue
      vpid=$(sed -n "s/.*\"label\":\"end|$r\".*\"pid\":\([0-9]*\).*/\1/p" $out/viewer.out 2>/dev/null | head -1)
      [[ -n $vpid ]] || continue
      snapped+=($r)
      mkdir -p $SNAP_DIR
      vmmap $vpid > $SNAP_DIR/case$n-round$r.vmmap.txt 2>&1
      heap $vpid > $SNAP_DIR/case$n-round$r.heap.txt 2>&1
      footprint $vpid > $SNAP_DIR/case$n-round$r.footprint.txt 2>&1
    done
    sleep 0.1
  done
  kill $pid 2>/dev/null
  [[ -n $SNAP_DIR ]] && mkdir -p $SNAP_DIR && cp $out/viewer.out $SNAP_DIR/case$n.viewer.out
  local name=${(j:, :)${@:t}}
  python3 -I - $out/viewer.out $mode "$name" $MARGIN_MB $LIMIT_MB $SLOPE_MB $WARMUP $FOOT_SLOPE_MB <<'PY' || failed=1
import json, sys
rows = [json.loads(l) for l in open(sys.argv[1])]
mode, name = sys.argv[2], sys.argv[3]
margin, limit, slope_max, warmup, foot_slope_max = map(float, sys.argv[4:9])
mb = {r["label"]: r["footprint_mb"] for r in rows}
peak = max((r["footprint_mb"] for r in rows), default=0)
ends = [mb[k] for k in sorted((k for k in mb if k.startswith("end|")), key=lambda k: int(k.split("|")[1]))]
if "base" not in mb or len(ends) < 2:
    print(f"FAIL {name}: the viewer run did not finish", [r["label"] for r in rows])
    sys.exit(1)
base = mb["base"]
print(f"{name} [{mode}]: after launch {base:.0f} MB; after each round's windows closed: "
      + " → ".join(f"{e:.0f}" for e in ends) + f" MB; peak {peak:.0f} MB")
if mode == "bounded":
    growth, worst = ends[-1] - ends[0], max(ends) - base
    bad = []
    if growth > limit:
        bad.append(f"+{growth:.0f} MB from the first round to the last (limit {limit:.0f})")
    if worst > margin:
        bad.append(f"a round ended +{worst:.0f} MB above launch (margin {margin:.0f})")
    if bad:
        print("  FAIL: " + "; ".join(bad))
        sys.exit(1)
    print(f"  ok: first → last {growth:+.0f} MB (limit {limit:.0f}); worst round +{worst:.0f} MB above launch (margin {margin:.0f})")
else:
    # Held memory, not footprint: retention shows up there, while freed memory an allocator
    # keeps (which makes the footprint swing by tens of MB) does not. The footprint gets a loose
    # limit of its own, for what the held figure cannot see.
    order = sorted((r for r in rows if r["label"].startswith("end|")), key=lambda r: int(r["label"].split("|")[1]))
    keys = ("live_mb", "purgeable_nonvolatile_mb", "graphics_mb")
    if any(k not in r for r in order for k in keys):
        print("  FAIL: no live_mb / purgeable_nonvolatile_mb / graphics_mb in the dumps (an older build?)")
        sys.exit(1)
    held = [sum(r[k] for k in keys) for r in order]
    if len(ends) - int(warmup) < 5:
        print(f"  FAIL: {len(ends) - int(warmup)} rounds after warm-up; the slope needs at least 5")
        sys.exit(1)

    def fit(values):
        ys = values[int(warmup):]
        n = len(ys)
        xs = range(n)
        mx, my = sum(xs) / n, sum(ys) / n
        sxx = sum((x - mx) ** 2 for x in xs)
        slope = sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / sxx
        resid = sum((y - (my + slope * (x - mx))) ** 2 for x, y in zip(xs, ys))
        return slope, (resid / (n - 2) / sxx) ** 0.5

    print("  held after close (live heap + non-volatile purgeable + graphics): "
          + " → ".join(f"{v:.1f}" for v in held) + " MB")
    print("    of which live heap: " + " → ".join(f"{r['live_mb']:.1f}" for r in order) + " MB")
    ok = True
    for what, values, most in (("held memory", held, slope_max), ("the footprint", ends, foot_slope_max)):
        slope, se = fit(values)
        verdict = "ok" if slope <= most else "FAIL"
        ok = ok and verdict == "ok"
        print(f"  {verdict}: after {warmup:.0f} warm-up rounds {what} trends {slope:+.2f} MB per "
              f"round (standard error {se:.2f}; limit {most:.2f})")
    sys.exit(0 if ok else 1)
PY
}

if [[ -n ${MIXED:-} ]]; then
  run_case no-growth $GROWTH_ROUNDS "${FILES[@]}"
else
  for f in "${FILES[@]}"; do
    if (( ${NOGROWTH[(Ie)${f:t}]} )); then
      run_case no-growth $GROWTH_ROUNDS "$f"
    else
      run_case bounded $ROUNDS "$f"
    fi
  done
fi
exit $failed
