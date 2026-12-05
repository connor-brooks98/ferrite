#!/bin/zsh
# Background check of Free Up Space's quick look (shown while the first index builds): it is
# marked partial, its big-folder group has no checkboxes, and when the full results replace it
# the user's unticks survive. Never activates the app or shows windows: FERRITE_BACKGROUND=1 and
# the test driver, on a temp Home, a temp index (held back 8 s by FERRITE_INDEXER_TEST_HOLD_MS),
# its own defaults suite, a stand-in Trash and a throwaway tools folder. Nothing is trashed.
#   crates/app/tests/quick_look.sh        → prints each check and exits 1 if any fails
# Needs a release bundle (scripts/bundle.sh, or FERRITE_APP=…) and python3.
set -uo pipefail
cd "${0:A:h}/../../.."
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
WORK=$(realpath "$(mktemp -d -t ferrite-quick)")
H=$WORK/FerriteTestHome
mkdir -p $WORK/index $WORK/tools $WORK/trash $H/Downloads $H/Applications
mkdir -p $H/Library/Developer/Xcode/DerivedData/App-abc $H/.ollama/models
head -c 3000000 /dev/urandom > $H/Library/Developer/Xcode/DerivedData/App-abc/x.o
head -c 4000000 /dev/urandom > $H/.ollama/models/blob
cat > $WORK/script.txt <<EOS
tool freeup
toolwait
tooldump
toolclickcheck App-abc
toolclickcheck models
toolcheck models
tooldump
toolselect models
tooldump
toolact
wait 1500
tooldump
toolselectall
tooldump
toolselect none
wait 12000
toolwait
tooldump
quit
EOS
SUITE=com.ferrite.Ferrite.test-quicklook
defaults delete $SUITE >/dev/null 2>&1
trap 'defaults delete $SUITE >/dev/null 2>&1; rm -rf "$WORK"' EXIT
OUT=$WORK/out.jsonl; : > $OUT
env FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$WORK/script.txt FERRITE_TEST_OUT=$OUT \
  FERRITE_INDEX_DIR=$WORK/index FERRITE_INDEX_ROOTS=$H FERRITE_INDEXER_TEST_HOLD_MS=8000 \
  FERRITE_DEFAULTS_SUITE=$SUITE FERRITE_TRASH_DIR=$WORK/trash FERRITE_TOOLS_DIR=$WORK/tools \
  FERRITE_TOOLS_HOME=$H "$APP" >/dev/null 2>&1 &
pid=$!
for _ in {1..600}; do kill -0 $pid 2>/dev/null || break; sleep 0.1; done
kill $pid 2>/dev/null && echo '{"label":"TIMEOUT"}' >> $OUT
python3 - "$OUT" "$H" <<'PY'
import json, os, sys
out, home = sys.argv[1], sys.argv[2]
labels = [json.loads(l).get("label", "") for l in open(out) if l.strip()]
dumps = [l for l in labels if l.startswith("tool Free Up Space")]
fails = 0
def check(name, ok, info=""):
    global fails
    print(("PASS " if ok else "FAIL ") + name + (f"  ({info[:300]})" if not ok else ""))
    fails += 0 if ok else 1
check("six list dumps, no timeout", len(dumps) == 6 and "TIMEOUT" not in labels, str(labels))
q = dumps[0] if dumps else ""
check("quick look is marked partial", "Partial — full scan in progress" in q, q)
check("quick look: the cache is ticked by default", "[x] App-abc" in q, q)
check("quick look: big folders are listed, unticked", "Big developer and cache folders" in q and "[ ] models" in q, q)
check("big folders: no checkbox on screen", "toolclickcheck models: no such row on screen" in labels, str(labels))
check("big folders: can't be ticked, and don't count as freeable",
      len(dumps) > 1 and "[ ] models" in dumps[1] and "Zero KB selected" in dumps[1]
      and "3 MB can be freed" in dumps[1], dumps[1] if len(dumps) > 1 else "")
sel = dumps[2] if len(dumps) > 2 else ""
check("a selected big folder, nothing ticked: the button is off", "[Move to Trash… (off)]" in sel, sel)
after = dumps[3] if len(dumps) > 3 else ""
check("Move to Trash with only a big folder selected trashes nothing",
      "[ ] models" in after and os.path.exists(f"{home}/.ollama/models/blob")
      and not os.listdir(os.path.join(os.path.dirname(home), "trash")), after)
sa = dumps[4] if len(dumps) > 4 else ""
check("select all with nothing ticked leaves the big folders out", "[Move 1 Item to Trash…]" in sa, sa)
f = dumps[5] if len(dumps) > 5 else ""
check("full results replaced the quick look", "Partial" not in f and "Big developer" not in f, f)
check("the user's untick survived the swap", "[ ] App-abc" in f, f)
check("nothing was trashed", os.path.exists(f"{home}/Library/Developer/Xcode/DerivedData/App-abc/x.o")
      and os.path.exists(f"{home}/.ollama/models/blob"))
sys.exit(1 if fails else 0)
PY
