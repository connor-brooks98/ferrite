#!/bin/zsh
# Ferrite vs Finder benchmarks, run without taking focus.
#   scripts/bench.sh            → prints a results table (also saved to docs/perf/bench-<date>.md)
#   SKIP_FINDER=1               → skip the Finder new-window timing (it opens windows on screen)
#   FERRITE_APP=path/to/binary  → benchmark another build (e.g. the previous milestone, as a control)
#   BENCH_OUT=file              → where to save the table
#   IDLE_RUNS=3                 → separate launches for the idle memory mark (min/median/max)
#   BENCH_KEEP=dir              → keep section 5's raw test-driver output there
#   BENCH_ALLOW_REAL_DEFAULTS=1 → allow a control build that predates FERRITE_DEFAULTS_SUITE (see below)
# Settings: every launch runs against a throwaway defaults suite (FERRITE_DEFAULTS_SUITE) that
# this script seeds from a read-only `defaults export com.ferrite.Ferrite` (so prefs.hidden and
# folder view settings match the owner's) and deletes at exit. The owner's com.ferrite.Ferrite is
# never written, with one exception: a build without FERRITE_DEFAULTS_SUITE support (M3 and
# older) reads and writes the real domain in background runs. Such a build is refused unless
# BENCH_ALLOW_REAL_DEFAULTS=1; then the real domain is backed up first (kept, path printed) and,
# at exit, every key the run added or changed is put back (added keys removed). Keys the owner's
# own running Ferrite changes during the run are put back too; the script prints their names.
# Section 5 (preview pane and Ferrite Viewer) runs only on builds that have them (M4 on).
# Index: sections 0–4 measure against the owner's real whole-disk index, opened READ-ONLY
# (FERRITE_INDEX_DIR=<real folder> FERRITE_INDEX_READONLY=1): the app maps and searches it but
# never builds, refreshes, locks, writes, swaps or deletes anything there. Test runs without
# FERRITE_INDEX_DIR have no index at all, so the index must already exist (run Ferrite
# normally once to build it); this script stops if it doesn't. Section 5 runs on its own empty
# throwaway index instead (RUN_IDX).
# Needs: hyperfine, a release bundle (scripts/bundle.sh), and a 100k-file folder (made if missing).
set -uo pipefail
cd "${0:A:h}/.."
zmodload zsh/datetime
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
IDXDIR="$HOME/Library/Application Support/Ferrite"
IDX_RO=("FERRITE_INDEX_DIR=$IDXDIR" FERRITE_INDEX_READONLY=1)
# The index run_ferrite launches with (section 5 swaps in its own empty one).
RUN_IDX=("${IDX_RO[@]}")
WORK=$(mktemp -d -t ferrite-bench)
OWNER_DOMAIN=com.ferrite.Ferrite
SUITE=com.ferrite.Ferrite.bench-$$
REAL_BACKUP=""
cleanup() {
  defaults delete $SUITE >/dev/null 2>&1
  rm -f ~/Library/Preferences/$SUITE.plist  # the throwaway suite's (now empty) file
  if [[ -n $REAL_BACKUP ]]; then
    defaults export $OWNER_DOMAIN $WORK/real-after.plist 2>/dev/null
    python3 -I - $REAL_BACKUP $WORK/real-after.plist $WORK/real-restore.plist <<'PY2'
import plistlib, sys
before = plistlib.load(open(sys.argv[1], "rb"))
try:
    after = plistlib.load(open(sys.argv[2], "rb"))
except Exception:
    after = {}
changed = sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))
if changed:
    restored = dict(after)
    for k in changed:
        if k in before:
            restored[k] = before[k]
        else:
            restored.pop(k, None)
    plistlib.dump(restored, open(sys.argv[3], "wb"))
print("   real defaults: " + (f"put back {len(changed)} key(s) the run changed: {', '.join(changed)}" if changed else "unchanged"))
PY2
    [[ -f $WORK/real-restore.plist ]] && defaults import $OWNER_DOMAIN $WORK/real-restore.plist
  fi
  rm -rf $WORK
}
trap cleanup EXIT
trap 'exit 130' INT TERM
BIG=${FERRITE_BENCH_BIG:-$WORK/big100k}
DOCS=$HOME/Documents
RUNS=${RUNS:-5}
IDLE_RUNS=${IDLE_RUNS:-3}
# Throwaway settings suite, seeded from the owner's (read only).
defaults export $OWNER_DOMAIN - 2>/dev/null | defaults import $SUITE - 2>/dev/null || defaults write $SUITE benchSeeded -bool true
export FERRITE_DEFAULTS_SUITE=$SUITE
if ! grep -q -a FERRITE_DEFAULTS_SUITE $APP 2>/dev/null; then
  if [[ ${BENCH_ALLOW_REAL_DEFAULTS:-} != 1 ]]; then
    echo "refusing: $APP has no FERRITE_DEFAULTS_SUITE support, so its background runs would write the owner's $OWNER_DOMAIN. Set BENCH_ALLOW_REAL_DEFAULTS=1 to run it with a backup and key-by-key restore." >&2
    exit 2
  fi
  REAL_BACKUP=$(mktemp -t ferrite-defaults-backup)
  defaults export $OWNER_DOMAIN $REAL_BACKUP
  echo "   (control build reads the real $OWNER_DOMAIN; backup: $REAL_BACKUP, restored key by key at exit)"
fi
# Builds with the preview pane: keep it visible unless a run says otherwise.
if grep -q -a previewwait $APP 2>/dev/null; then HAS_PREVIEW=1; PANE_ON="previewpane on\n"; else HAS_PREVIEW=0; PANE_ON=""; fi

if [[ ! -d $BIG ]]; then
  mkdir -p $BIG && (cd $BIG && seq 1 100000 | sed 's/^/file/' | xargs touch)
fi

# Run a driver script in the background; print the JSON dumps. $2 = time limit in seconds.
run_ferrite() {
  local script=$1 limit=${2:-60} out
  out=$(mktemp $WORK/out.XXXXXX)  # unique per run ($RANDOM repeats inside $(...))
  env "${RUN_IDX[@]}" FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$script FERRITE_TEST_OUT=$out $APP >/dev/null 2>&1 &
  local pid=$!
  for _ in {1..$((limit * 10))}; do kill -0 $pid 2>/dev/null || break; sleep 0.1; done
  kill $pid 2>/dev/null
  cat $out 2>/dev/null
  rm -f $out
}
jget() { python3 -c "import sys,json; print(json.loads(sys.argv[1]).get(sys.argv[2], ''))" "$1" "$2"; }
stats() { python3 -c "import sys,statistics as s; v=[float(x) for x in sys.argv[1:]]; print(f'{s.median(v):.0f} ms (min {min(v):.0f}, max {max(v):.0f})')" "$@"; }
mb() { footprint -p $1 2>/dev/null | awk '/phys_footprint:/{print $2" "$3; exit}'; }

echo "== 0. Whole-disk index (the owner's, opened read-only)"
ls "$IDXDIR"/index-*.fidx >/dev/null 2>&1 && FRESH=0 || FRESH=1
if (( FRESH )); then
  echo "   no index in $IDXDIR: run Ferrite normally once to build it (benchmarks never build it)" >&2
  exit 1
fi
print "waitready\nindexstatus\nwaitcaughtup\nindexstatus\nquit" > $WORK/idx.txt
line=$(run_ferrite $WORK/idx.txt 1800 | grep '"label":"index' | tail -1)
READY1=$(python3 -c "import re,sys; print(re.search(r'ready_ms (-?[0-9.]+)', sys.argv[1]).group(1))" "$line")
ENTRIES=$(python3 -c "import re,sys; print(f\"{int(re.search(r'entries: ([0-9]+)', sys.argv[1]).group(1)):,}\")" "$line")
IDXSIZE=$(du -ch "$IDXDIR"/index-*.fidx 2>/dev/null | awk 'END{print $1}')
line=$(run_ferrite $WORK/idx.txt 900 | grep '"label":"index' | tail -1)
CATCHUP=$(python3 -c "import re,sys; print(re.search(r'ready_ms (-?[0-9.]+)', sys.argv[1]).group(1))" "$line")
CAUGHT=$(python3 -c "import re,sys; print(re.search(r'caught_up_ms (-?[0-9.]+)', sys.argv[1]).group(1))" "$line")
OVERLAY=$(python3 -c "import re,sys; m=re.search(r'overlay ([0-9]+)', sys.argv[1]); print(f'{int(m.group(1)):,}' if m else '?')" "$line")
if (( FRESH )); then BUILD="$(printf '%.0f' $((READY1 / 1000))) s (built by this run)"; else BUILD="already built (probe: 269.6 s for 21.1M entries, docs/perf/m2-index-probe.md)"; fi
echo "   entries: $ENTRIES (overlay: $OVERLAY changed since the base); files: $IDXSIZE; full build: $BUILD; relaunch → ready: $(printf '%.0f' $CATCHUP) ms, → caught up on changes: $(printf '%.0f' $CAUGHT) ms"

echo "== 1. Launch → first folder listed (Ferrite, $RUNS runs)"
launches=()
for i in {1..$RUNS}; do
  print "dump first\nquit" > $WORK/launch.txt
  t0=$EPOCHREALTIME
  line=$(run_ferrite $WORK/launch.txt | head -1)
  t1=$(jget "$line" first_listing_epoch)
  launches+=$(( (t1 - t0) * 1000 ))
done
LAUNCH=$(stats $launches)
echo "   Ferrite: $LAUNCH"

echo "== 2. Open a new window on ~/Documents ($RUNS runs each)"
ferrite_win=()
{ print "wait 800"; for i in {1..$RUNS}; do print "newwindow $DOCS\nwait 700\ndump w$i"; done; print "quit"; } > $WORK/win.txt
run_ferrite $WORK/win.txt | while read -r line; do
  t0=$(jget "$line" newwin_t0); t1=$(jget "$line" first_listing_epoch)
  ferrite_win+=$(( (t1 - t0) * 1000 ))
done
FWIN=$(stats $ferrite_win)
if [[ -n ${SKIP_FINDER:-} ]]; then
  FDWIN="skipped (SKIP_FINDER)"
else
finder_win=()
before=$(osascript -e 'tell application "Finder" to count Finder windows')
for i in {1..$RUNS}; do
  t0=$EPOCHREALTIME
  wid=$(osascript -e "tell application \"Finder\"
    set w to make new Finder window
    set target of w to (POSIX file \"$DOCS\" as alias)
    return id of w
  end tell" 2>/dev/null)
  t1=$EPOCHREALTIME
  [[ -n $wid ]] && finder_win+=$(( (t1 - t0) * 1000 ))
  [[ -n $wid ]] && osascript -e "tell application \"Finder\" to close Finder window id $wid" >/dev/null 2>&1
done
# Never leave benchmark windows behind on the user's screen.
after=$(osascript -e 'tell application "Finder" to count Finder windows')
if (( after > before )); then
  echo "   (closing $((after - before)) leftover Finder window(s) this run opened)"
  osascript -e "tell application \"Finder\" to repeat $((after - before)) times
    close front Finder window
  end repeat" >/dev/null 2>&1
fi
FDWIN=$(stats $finder_win)
fi
echo "   Ferrite (until the listing is in the window): $FWIN"
echo "   Finder  (until Finder reports the window made): $FDWIN"

echo "== 3. Search"
{ print "go $BIG\nwait 3000"; for q in file9 file12345 zzz; do print "search $q\ndump q-$q"; done; print "search\nquit"; } > $WORK/search.txt
SEARCH=()
run_ferrite $WORK/search.txt | while read -r line; do
  SEARCH+="$(jget "$line" label): $(printf '%.1f' $(jget "$line" filter_ms)) ms"
done
echo "   Ferrite, filter a 100,000-item folder as you type: ${(j:; :)SEARCH}"
hyperfine -N --warmup 1 --runs $RUNS --export-json $WORK/hf.json \
  -n "mdfind -name invoice" "mdfind -name invoice" \
  -n "mdfind -onlyin ~/Documents -name pdf" "mdfind -onlyin $DOCS -name pdf" >/dev/null 2>&1
SPOT=$(python3 -c "
import json; r=json.load(open('$WORK/hf.json'))['results']
print('; '.join(f\"{x['command']}: {x['summary']['time_wall_clock']['median']*1000:.0f} ms\" for x in r))")
echo "   Spotlight (Finder's search engine), whole command: $SPOT"

echo "== 3b. Whole-disk search in Ferrite (index loaded, $RUNS runs per query)"
QUERIES=("invoice" "pdfs over 5 mb" "a")
{ print "waitcaughtup\nwait 1500\nindexstatus"; for i in {1..$RUNS}; do for q in $QUERIES; do print "searchmac $q\nwait 2500\nmark q|$q|"; print "chips"; done; done; print "quit"; } > $WORK/disk.txt
run_ferrite $WORK/disk.txt 300 > $WORK/disk.out
WHOLE=$(python3 - $WORK/disk.out <<'PY'
import json, re, statistics as s, sys
L = [json.loads(l) for l in open(sys.argv[1])]
res = {}
for i, l in enumerate(L):
    m = re.match(r'q\|(.*)\|$', l['label'])
    if m and i + 1 < len(L):
        c = L[i + 1]['label']
        ui = re.search(r'keystroke to results ([0-9.]+) ms', c)
        eng = re.search(r'([0-9,]+) results? in ([0-9]+) ms', c)
        if ui and eng:
            r = res.setdefault(m.group(1), [[], [], eng.group(1)])
            r[0].append(float(ui.group(1))); r[1].append(float(eng.group(2)))
print('; '.join(f'"{q}": {s.median(v[0]):.0f} ms keystroke→results (engine {s.median(v[1]):.0f} ms, {v[2]} hits)' for q, v in res.items()))
PY
)
DISK_OVERLAY=$(python3 -c "
import json, re, sys
for l in open(sys.argv[1]):
    m = re.search(r'overlay ([0-9]+)', json.loads(l)['label'])
    if m: print(f'{int(m.group(1)):,}'); break
else: print('?')" $WORK/disk.out)
WHOLE="$WHOLE (overlay $DISK_OVERLAY entries)"
echo "   Ferrite: $WHOLE"
hyperfine -N --warmup 1 --runs $RUNS --export-json $WORK/hf2.json \
  "mdfind -name invoice" "mdfind 'kMDItemContentTypeTree == com.adobe.pdf && kMDItemFSSize > 5000000'" "mdfind -name a" >/dev/null 2>&1
SPOT2=$(python3 -c "
import json; r=json.load(open('$WORK/hf2.json'))['results']
print('; '.join(f\"{x['command']}: {x['summary']['time_wall_clock']['median']*1000:.0f} ms\" for x in r))")
echo "   Spotlight: $SPOT2"

echo "== 4. Memory (footprint)"
{ print "${PANE_ON}waitcaughtup\ngo $DOCS\nwait 30000\nmark idle\nwait 4000\nsearchmac pdfs over 5 mb\nwait 5000\nmark aftersearch\nwait 4000\nsearchmac\nquickpanel invoice\nwait 4000\nmark panel\nwait 4000\ngo $BIG\nwait 3000\nsearch file9\nwait 15000\nmark big\nwait 4000\nquit"; } > $WORK/mem.txt
env "${IDX_RO[@]}" FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$WORK/mem.txt FERRITE_TEST_OUT=$WORK/mem.out $APP >/dev/null 2>&1 &
pid=$!
# Sample when the app says it reached each point.
mem_at() { for _ in {1..1500}; do grep -q "\"label\":\"$1\"" $WORK/mem.out 2>/dev/null && break; sleep 0.2; done; mb $pid; }
MEM_IDLE=$(mem_at idle)
MEM_SEARCHED=$(mem_at aftersearch)
MEM_PANEL=$(mem_at panel)
MEM_BIG=$(mem_at big)
wait $pid 2>/dev/null
MEM_FINDER=$(mb Finder)
echo "   Ferrite idle, one window on ~/Documents: $MEM_IDLE"
echo "   Ferrite after a whole-disk search: $MEM_SEARCHED"
echo "   Ferrite with the quick panel built and queried (not on screen in background runs): $MEM_PANEL"
echo "   Ferrite with a 100,000-item folder open and searched: $MEM_BIG"
echo "   Finder right now (with your windows): $MEM_FINDER"

# Idle footprint swings run to run (M3: 108–141 MB), so take it from several launches.
# $1 = commands run before going to ~/Documents; $2 = "temp" for an empty throwaway index
# (the UI alone, without the whole-disk index's catch-up work).
idle_once() {
  local wait=waitcaughtup env=("${IDX_RO[@]}")
  if [[ ${2:-} == temp ]]; then
    mkdir -p $WORK/tidx/roots
    wait=waitready env=(FERRITE_INDEX_DIR=$WORK/tidx FERRITE_INDEX_ROOTS=$WORK/tidx/roots)
  fi
  print "${1}$wait\ngo $DOCS\nwait 30000\nmark idle\nwait 500\nquit" > $WORK/idle.txt
  rm -f $WORK/idle.out
  env "${env[@]}" FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$WORK/idle.txt FERRITE_TEST_OUT=$WORK/idle.out $APP >/dev/null 2>&1 &
  local p=$!
  for _ in {1..1500}; do grep -q '"label":"idle"' $WORK/idle.out 2>/dev/null && break; sleep 0.2; done
  mb $p | awk '{print $1}'
  wait $p 2>/dev/null
}
mmm() { python3 -c "import sys,statistics as s; v=[float(x) for x in sys.argv[1:] if x.strip()]; print('no samples') if not v else print(f'{s.median(v):.0f} MB (min {min(v):.0f}, max {max(v):.0f}; {len(v)} launches)')" "$@"; }
idle_def=() idle_off=() tidle_def=() tidle_off=()
for i in {1..$IDLE_RUNS}; do
  idle_def+=$(idle_once "$PANE_ON")
  (( HAS_PREVIEW )) && idle_off+=$(idle_once "previewpane off\n")
  tidle_def+=$(idle_once "$PANE_ON" temp)
  (( HAS_PREVIEW )) && tidle_off+=$(idle_once "previewpane off\n" temp)
done
MEM_IDLE_N=$(mmm $idle_def)
MEM_TIDLE_N=$(mmm $tidle_def)
echo "   Ferrite idle, separate launches${PANE_ON:+ (preview pane visible, nothing selected)}: $MEM_IDLE_N  [${(j:, :)idle_def}]"
echo "   Same, empty throwaway index (UI only): $MEM_TIDLE_N  [${(j:, :)tidle_def}]"
MEM_IDLE_OFF="—" MEM_TIDLE_OFF="—"
if (( HAS_PREVIEW )); then
  MEM_IDLE_OFF=$(mmm $idle_off)
  MEM_TIDLE_OFF=$(mmm $tidle_off)
  echo "   Ferrite idle, preview pane hidden: $MEM_IDLE_OFF  [${(j:, :)idle_off}]"
  echo "   Same, empty throwaway index (UI only): $MEM_TIDLE_OFF  [${(j:, :)tidle_off}]"
fi

PREVIEW_ROWS=""
if (( HAS_PREVIEW )); then
echo "== 5. Preview & viewer"
FX=$WORK/fx
source "${0:A:h}/fixtures.sh"
make_fixtures $FX
PANE_FILES=(photo12.heic photo48.jpg doc56.pdf notes100k.md code1m.rs rows10k.csv part-thumb.3mf part-nothumb.3mf mesh1m.stl report.docx)
VIEW_FILES=($PANE_FILES big50m.txt)
# Read-only copies of the owner's files from the 2026-11-30 viewer benchmark, if present.
OWNER=${FERRITE_BENCH_SAMPLES:-}
if [[ -n $OWNER && -d $OWNER ]]; then
  for f in photo12.heic photo48.jpg slides.pdf script.docx big.pptx; do
    [[ -f $OWNER/$f ]] || continue
    cp $OWNER/$f $FX/owner-$f && chmod 444 $FX/owner-$f
    PANE_FILES+=owner-$f; VIEW_FILES+=owner-$f
  done
fi
# Pane: time to preview (selection → pane shows it), RUNS rounds; memory 1 s after each
# preview in the first round, and after deselecting.
{ print "previewpane on\ngo $FX\nwait 3000\nmark pane-early\nwait 12000\nmark pane-base"
  for r in {1..$RUNS}; do
    for f in $PANE_FILES; do print "preview $FX/$f"; (( r == 1 )) && print "wait 1000\nmark mem|$f"; done
    (( r == 1 )) && print "select /none\nwait 1500\nmark pane-deselected"
  done
  print "quit"; } > $WORK/pane.txt
# Section 5 uses its own empty throwaway index (read-write, in $WORK), not the owner's: the
# whole-disk index's catch-up work would otherwise land in the preview memory marks. It is
# passed through run_ferrite's RUN_IDX (an exported FERRITE_INDEX_DIR would be overridden by
# the read-only real index that run_ferrite uses by default).
mkdir -p $WORK/pidx/roots
RUN_IDX=(FERRITE_INDEX_DIR=$WORK/pidx FERRITE_INDEX_ROOTS=$WORK/pidx/roots)
run_ferrite $WORK/pane.txt 900 > $WORK/pane.out
# Viewer: a cold start (spawn + first file), then each file in a warm viewer, RUNS rounds.
# A small anchor window keeps the viewer process alive between files.
{ print "viewerwait\nviewerdump cold"
  for r in {1..$RUNS}; do for f in $VIEW_FILES; do
    print "vieweropen $FX/$f\nviewerwait\nviewerdump v|$f\nviewerclose"
    (( r == 1 )) && print "wait 1000\nmark vc|$f"
  done; done
  print "viewerclose"; } > $WORK/viewer.txt
{ print "go $FX\nwait 15000\nmark v-base\nmark v0\nviewer $FX/anchor.txt"
  for i in {1..30}; do print "viewerwaitclosed"; done
  print "wait 2000\nmark v-after\nviewerlink end\nquit"; } > $WORK/vmain.txt
rm -f $WORK/viewer.out
FERRITE_VIEWER_TEST_SCRIPT=$WORK/viewer.txt FERRITE_VIEWER_TEST_OUT=$WORK/viewer.out run_ferrite $WORK/vmain.txt 900 > $WORK/vmain.out
RUN_IDX=("${IDX_RO[@]}")
[[ -n ${BENCH_KEEP:-} ]] && cp $WORK/pane.out $WORK/viewer.out $WORK/vmain.out $BENCH_KEEP/
PREVIEW_ROWS=$(python3 - $WORK/pane.out $WORK/viewer.out $WORK/vmain.out <<'PY2'
import json, statistics as st, sys
def load(p):
    try: return [json.loads(l) for l in open(p) if l.strip()]
    except FileNotFoundError: return []
pane, viewer, vmain = (load(p) for p in sys.argv[1:4])
lab = lambda L, k: next((l for l in L if l["label"] == k), {})
base = lab(pane, "pane-base").get("footprint_mb", 0)
rows = {}
for l in pane:
    if l["label"].startswith("preview "):
        r = rows.setdefault(l["label"][8:], {"t": [], "r": [], "renderer": l.get("renderer", "")})
        r["t"].append(l["total_ms"]); r["r"].append(l["render_ms"])
    if l["label"].startswith("mem|"):
        rows.setdefault(l["label"][4:], {"t": [], "r": [], "renderer": ""})["mem"] = l["footprint_mb"]
for l in viewer:
    if l["label"].startswith("v|"):
        r = rows.setdefault(l["label"][2:], {"t": [], "r": [], "renderer": ""})
        r.setdefault("v", []).append(l.get("render_ms", -1)); r.setdefault("vmem", []).append(l["footprint_mb"])
        r["vr"] = l.get("renderer", "")
    if l["label"].startswith("vc|"):
        rows.setdefault(l["label"][3:], {"t": [], "r": [], "renderer": ""})["vclose"] = l["footprint_mb"]
med = lambda v: f"{st.median(v):.0f} ms" if v else "—"
out = ["| File | Pane renderer | Pane: selection → shown (median) | Pane render | Pane footprint +1 s (vs idle) | Viewer renderer | Viewer render (median) | Viewer process footprint, first round: open → 1 s after its window closed |",
       "|---|---|---|---|---|---|---|---|"]
misses = []
for name, r in rows.items():
    d = r.get("mem", base) - base if "mem" in r else None
    if d is not None and d > 30: misses.append(f"{name} +{d:.0f} MB")
    pane_t = (med(r['t']) + " (min %.0f, max %.0f)" % (min(r['t']), max(r['t']))) if r['t'] else '—'
    out.append(f"| {name} | {r['renderer'] or '—'} | {pane_t} | {med(r['r'])} | "
               + (f"{r['mem']:.0f} MB ({d:+.0f})" if d is not None else "—")
               + f" | {r.get('vr') or '—'} | {med(r.get('v', []))} | " + (f"{r['vmem'][0]:.0f} → {r.get('vclose', 0):.0f} MB" if r.get("vmem") else "—") + " |")
cold = lab(viewer, "cold"); v0 = lab(vmain, "v0").get("epoch", 0)
out.append("")
out.append(f"- Pane idle (visible, nothing selected) in this run, 15 s after launch: {base:.0f} MB (3 s after launch: {lab(pane, 'pane-early').get('footprint_mb', 0):.0f} MB); after deselecting: {lab(pane, 'pane-deselected').get('footprint_mb', 0):.0f} MB.")
peak = max((l["footprint_mb"] for l in viewer), default=0)
out.append(f"- Viewer process peak footprint over the whole run (one process, files opened and closed in turn): {peak:.0f} MB.")
if cold.get("loaded_epoch") and v0:
    out.append(f"- Viewer cold open (spawn the viewer process → first file rendered): {(cold['loaded_epoch'] - v0) * 1000:.0f} ms; viewer footprint then {cold['footprint_mb']:.0f} MB.")
out.append(f"- Ferrite footprint before the viewer: {lab(vmain, 'v-base').get('footprint_mb', 0):.0f} MB; after the viewer quit: {lab(vmain, 'v-after').get('footprint_mb', 0):.0f} MB (viewer process: {lab(vmain, 'viewerlink end').get('last_viewer_end', '?')}).")
out.append(f"- Previews over +30 MB after 1 s (soft gate): {', '.join(misses) if misses else 'none'}.")
print("\n".join(out))
PY2
)
print -r -- "$PREVIEW_ROWS" | sed 's/^/   /'
fi

echo "== 6. Bundle size"
APPDIR=${APP:A:h:h:h}
if [[ -z ${FERRITE_APP:-} ]]; then
  BUNDLE=$(FERRITE_SIZE_NOBUILD=1 scripts/size.sh 2>&1 | awk '/^bundle/{print $2" KB (budget "$5" KB)"} /^FAIL/{print}' | paste -sd' ' -)
elif [[ $APPDIR == *.app ]]; then
  BUNDLE="$(du -sk $APPDIR | cut -f1) KB"
else
  BUNDLE="— (not a bundle)"
fi
echo "   $BUNDLE"

OUTDOC=${BENCH_OUT:-docs/perf/bench-$(date +%Y-%m-%d-%H%M).md}
cat > $OUTDOC <<EOF
# Ferrite vs Finder benchmarks — $(date '+%Y-%m-%d %H:%M')

macOS $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string), release build. Median of $RUNS runs.

| Measure | Ferrite | Finder |
|---|---|---|
| Launch → first folder listed | $LAUNCH | always running (not relaunched) |
| New window on ~/Documents | $FWIN | $FDWIN |
| Search | filter 100k-item folder: ${(j:; :)SEARCH} | Spotlight: $SPOT |
| Memory, idle (one window) | $MEM_IDLE | $MEM_FINDER |
| Memory, 100k-item folder open + searched | $MEM_BIG | — |
| Index | $ENTRIES entries, $IDXSIZE on disk; full build: $BUILD; relaunch → ready $(printf '%.0f' $CATCHUP) ms, caught up $(printf '%.0f' $CAUGHT) ms | Spotlight (always running) |
| Whole-disk search | $WHOLE | $SPOT2 |
| Memory, after a whole-disk search | $MEM_SEARCHED | — |
| Memory, quick panel built + queried | $MEM_PANEL | — |
| Memory, idle, separate launches${PANE_ON:+ (preview pane visible)} | $MEM_IDLE_N | — |
| Bundle | $BUNDLE | — |
| Memory, idle, preview pane hidden | $MEM_IDLE_OFF | — |
| Memory, idle, empty throwaway index (UI only)${PANE_ON:+, pane visible} | $MEM_TIDLE_N | — |
| Memory, idle, empty throwaway index (UI only), pane hidden | $MEM_TIDLE_OFF | — |
EOF
if (( HAS_PREVIEW )); then
  cat >> $OUTDOC <<EOF

## Preview & viewer (median of $RUNS)

$PREVIEW_ROWS
EOF
fi
echo "saved $OUTDOC"
