#!/bin/zsh
# Main-process memory over repeated rounds of the bench's pane preview sequence (section 5):
# does Ferrite's footprint plateau, or grow round after round? Background only
# (FERRITE_BACKGROUND=1, nothing activated), a throwaway defaults suite and a temp index.
#   scripts/pane_mem.sh          → ROUNDS rounds (default 6); prints footprint and live heap
#                                  after each round's deselect, and the slope over rounds 2..N
#   ROUNDS=10 SETTLE_MS=3000 FERRITE_APP=path scripts/pane_mem.sh
#   FILES="code1m.rs notes100k.md" → only these fixtures (attribution)
#   FX_DIR=dir                     → reuse fixtures made earlier by make_fixtures
set -uo pipefail
cd "${0:A:h}/.."
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
ROUNDS=${ROUNDS:-6}
SETTLE_MS=${SETTLE_MS:-3000}
WORK=$(mktemp -d -t ferrite-panemem)
SUITE=com.ferrite.Ferrite.test-panemem-$$
trap 'defaults delete $SUITE >/dev/null 2>&1; rm -f ~/Library/Preferences/$SUITE.plist; rm -rf "$WORK"' EXIT
FX=${FX_DIR:-$WORK/fx}
if [[ -z ${FX_DIR:-} ]]; then
  source "${0:A:h}/fixtures.sh"
  make_fixtures $FX >/dev/null
fi
PANE_FILES=(photo12.heic photo48.jpg doc56.pdf notes100k.md code1m.rs rows10k.csv part-thumb.3mf part-nothumb.3mf mesh1m.stl report.docx)
[[ -n ${FILES:-} ]] && PANE_FILES=(${=FILES})
{ print "previewpane on\ngo $FX\nwait 15000\nmark base"
  for r in {1..$ROUNDS}; do
    for f in $PANE_FILES; do print "preview $FX/$f"; done
    print "select /none\nwait $SETTLE_MS\nmark round|$r"
  done
  print "quit"; } > $WORK/script.txt
mkdir -p $WORK/idx/roots
OUT=$WORK/out.jsonl
# FERRITE_TEST_WAKE=1: the driver posts an internal event after each command, so AppKit's
# per-event autorelease pool drains as it would for a user (a background run gets no events).
FERRITE_TEST_WAKE=1 FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$WORK/script.txt FERRITE_TEST_OUT=$OUT \
  FERRITE_INDEX_DIR=$WORK/idx FERRITE_INDEX_ROOTS=$WORK/idx/roots FERRITE_DEFAULTS_SUITE=$SUITE \
  "$APP" >/dev/null 2>&1 &
PID=$!
for _ in {1..9000}; do kill -0 $PID 2>/dev/null || break; sleep 0.1; done
kill $PID 2>/dev/null && echo "TIMEOUT"
python3 -I - $OUT <<'PY'
import json, sys
lines = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
marks = [l for l in lines if l["label"] == "base" or l["label"].startswith("round|")]
for l in marks:
    print(f'{l["label"]:>9}: footprint {l["footprint_mb"]:6.1f} MB   live heap {l.get("live_mb", -1):6.1f} MB')
rounds = [l for l in marks if l["label"].startswith("round|")][1:]
def slope(key):
    n = len(rounds)
    if n < 2:
        return float("nan")
    xs = range(n); ys = [l[key] for l in rounds]
    mx, my = (n - 1) / 2, sum(ys) / n
    return sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / sum((x - mx) ** 2 for x in xs)
print(f"slope over rounds 2..{len(rounds) + 1}: footprint {slope('footprint_mb'):+.2f} MB/round, "
      f"live heap {slope('live_mb'):+.2f} MB/round")
PY
