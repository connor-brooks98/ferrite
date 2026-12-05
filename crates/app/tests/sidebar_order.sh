#!/bin/zsh
# Background checks for the sidebar: reordering Favorites, cloud drives (Google Drive, OneDrive…)
# listed in Locations, adding folders to Locations, and both orders surviving a relaunch. Never
# activates the app or shows windows: FERRITE_BACKGROUND=1 and the test driver, a temp folder,
# a stand-in CloudStorage folder (FERRITE_CLOUD_DIR) and its own defaults suite.
#   crates/app/tests/sidebar_order.sh      → prints each check and exits 1 if any fails
# Needs a release bundle (scripts/bundle.sh, or FERRITE_APP=…) and python3.
set -uo pipefail
cd "${0:A:h}/../../.."
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
WORK=$(realpath "$(mktemp -d -t ferrite-sidebar)")
SUITE=com.ferrite.test.sidebar.$$
CLOUD=$WORK/CloudStorage
mkdir -p $WORK/files/work $CLOUD/GoogleDrive-test@example.com $CLOUD/OneDrive-Personal
trap 'defaults delete $SUITE >/dev/null 2>&1; rm -rf "$WORK"' EXIT

run() {  # run <script> <out>
  env FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$1 FERRITE_TEST_OUT=$2 FERRITE_DEFAULTS_SUITE=$SUITE \
    FERRITE_CLOUD_DIR=$CLOUD FERRITE_INDEX_DIR= FERRITE_INDEX_ROOTS= "$APP" >/dev/null 2>&1 &
  local pid=$!
  for _ in {1..300}; do
    kill -0 $pid 2>/dev/null || break
    sleep 0.1
  done
  kill $pid 2>/dev/null && echo '{"label":"TIMEOUT"}' >> $2
}
OUT=$WORK/out.jsonl; : > $OUT
# Run 1: Documents (Favorites row 4) to the top, AirDrop (now row 1) to the end, and the
# "work" folder into Locations twice (gap 0 is moved below the volumes and cloud drives).
cat > $WORK/one.txt <<EOF
wait 800
sidebarrows start
sidebardrag favorites 4 favorites 0
sidebardrag favorites 1 favorites 7
sidebaradd locations 0 $WORK/files/work
sidebaradd locations 0 $WORK/files/work
sidebarrows after
quit
EOF
run $WORK/one.txt $OUT
# Run 2: a relaunch shows the same order.
printf 'wait 800\nsidebarrows relaunch\nquit\n' > $WORK/two.txt
run $WORK/two.txt $OUT
# Run 3: Remove from Sidebar on the added folder (its row index comes from run 2).
IDX=$(python3 -c "
import json,sys
for l in open(sys.argv[1]):
    d=json.loads(l)
    if d.get('label')=='rows relaunch': print(d['locations'].index('work')); break
" $OUT 2>/dev/null)
printf 'wait 800\nsidebarremove locations %s\nsidebarrows removed\nquit\n' "${IDX:-99}" > $WORK/three.txt
run $WORK/three.txt $OUT
[[ -n ${KEEP_OUT:-} ]] && cp $OUT $KEEP_OUT

python3 - $OUT <<'PY'
import json, sys
lines = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
by = {l["label"]: l for l in lines}
labels = [l["label"] for l in lines]
fails = 0
def check(name, ok, detail=""):
    global fails
    fails += not ok
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""))
check("no run timed out", "TIMEOUT" not in labels, str(labels))
s, a, r, x = (by.get(f"rows {k}", {}) for k in ["start", "after", "relaunch", "removed"])
sf, af = s.get("favorites", []), a.get("favorites", [])
check("Favorites start in the default order", sf[:2] == ["AirDrop", "Recents"] and "Documents" in sf, str(sf))
check("dragging Documents to the top moves it there", af[:1] == ["Documents"], str(af))
check("dragging AirDrop to the end moves it there", af[-1:] == ["AirDrop"], str(af))
check("reordering keeps every favorite once", sorted(af) == sorted(sf) and len(sf) > 0, f"{sf} → {af}")
sl, al = s.get("locations", []), a.get("locations", [])
check("cloud drives are listed in Locations by provider name",
      "Google Drive" in sl and "OneDrive" in sl and not any("@" in t for t in sl), str(sl))
check("Trash closes Locations", sl[-1:] == ["Trash"] and al[-1:] == ["Trash"], f"{sl} / {al}")
check("a dropped folder joins Locations after the cloud drives, before Trash",
      al.count("work") == 1 and al.index("work") == len(al) - 2 and al.index("work") > al.index("OneDrive"), str(al))
adds = [l for l in labels if l.startswith("sidebaradd")]
check("dropping the same folder twice adds it once",
      len(adds) == 2 and adds[0].endswith("→ true") and adds[1].endswith("→ false"), str(adds))
check("Favorites order survives a relaunch", r.get("favorites") == af, f"{r.get('favorites')}")
check("Locations survive a relaunch", r.get("locations") == al, f"{r.get('locations')}")
check("Remove from Sidebar removes the added folder only",
      x.get("locations") == [t for t in al if t != "work"], str(x.get("locations")))
sys.exit(1 if fails else 0)
PY
