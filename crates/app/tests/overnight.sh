#!/bin/zsh
# Background checks for: Add to Favorites in the context menu, Back/Forward/Enclosing restoring
# scroll + selection, the path bar's Copy Path menu, dropping files on the sidebar's Trash row,
# and the Trash list following changes made outside Ferrite. Never activates the app: it runs
# FERRITE_BACKGROUND=1 + the test driver on a temp folder, a stand-in Trash and its own defaults.
#   crates/app/tests/overnight.sh        → prints each check and exits 1 if any fails
# Needs a bundle (scripts/bundle.sh) and python3.
set -uo pipefail
cd "${0:A:h}/../../.."
APP=${FERRITE_APP:-target/app.noindex/Ferrite.app/Contents/MacOS/Ferrite}
WORK=$(realpath "$(mktemp -d -t ferrite-overnight)")
D=$WORK/files
TR=$WORK/trash
mkdir -p $D/big/sub $D/plain $TR $WORK/index
for i in {1..400}; do : > $D/big/file$(printf %03d $i).txt; done
: > $D/victim1.txt; : > $D/victim2.txt; : > $D/outside.txt

cat > $WORK/script.txt <<EOF
wait 1200
go $D/big
wait 1200
view list
scrollto 1500
wait 200
select file300.txt
wait 200
scrollto 1500
wait 200
scrollinfo
go $D/big/sub
wait 600
menu goBack:
wait 1200
scrollinfo
dump after-back
menu goForward:
wait 800
dump after-forward
menu goEnclosing:
wait 1200
scrollinfo
dump after-enclosing
go $D
wait 800
select plain
contextmenu item
menu addToFavorites:
wait 300
sidebarrows after-add
contextmenu item
menu removeFromFavorites:
wait 300
sidebarrows after-remove
select victim1.txt
contextmenu item
pathmenu
trashdrop $D/victim1.txt
wait 500
dump after-trashdrop
sidebar trash
wait 1000
dump trash-view
trashpath $D/outside.txt
wait 1500
dump trash-live
quit
EOF

SUITE=com.ferrite.Ferrite.test-overnight
defaults delete $SUITE >/dev/null 2>&1
trap 'defaults delete $SUITE >/dev/null 2>&1; rm -rf "$WORK"' EXIT
OUT=$WORK/out.jsonl
: > $OUT
FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$WORK/script.txt FERRITE_TEST_OUT=$OUT \
  FERRITE_INDEX_DIR=$WORK/index FERRITE_INDEX_ROOTS=$WORK FERRITE_DEFAULTS_SUITE=$SUITE \
  FERRITE_TRASH_DIR=$TR FERRITE_TOOLS_DIR=$WORK/tools FERRITE_TEST_NO_VIEWER=1 "$APP" >/dev/null 2>&1 &
PID=$!
for _ in {1..600}; do
  kill -0 $PID 2>/dev/null || break
  sleep 0.1
done
kill $PID 2>/dev/null && echo '{"label":"TIMEOUT"}' >> $OUT
[[ -n ${KEEP_OUT:-} ]] && cp $OUT $KEEP_OUT

python3 - $OUT $D $TR <<'PY'
import json, os, sys
lines = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
d, tr = sys.argv[2], sys.argv[3]
fails = 0
def check(name, ok, detail=""):
    global fails
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""))
    fails += 0 if ok else 1
def by(label): return next((l for l in lines if l["label"] == label), {})
scrolls = [float(l["label"].split()[1]) for l in lines if l["label"].startswith("scroll ")]
check("no timeout", not any(l["label"] == "TIMEOUT" for l in lines))
check("no unknown commands", not any(l["label"].startswith(("unknown command", "menu action not handled")) for l in lines),
      str([l["label"] for l in lines if l["label"].startswith(("unknown", "menu action"))]))
check("scrolled down before leaving", len(scrolls) == 3 and scrolls[0] > 500, str(scrolls))
check("Back reopens at the same scroll offset", len(scrolls) == 3 and abs(scrolls[1] - scrolls[0]) < 2, str(scrolls))
b = by("after-back")
check("Back restores the selection", b.get("location") == f"{d}/big" and b.get("selection") == ["file300.txt"], str(b.get("selection")))
check("Forward goes to the subfolder", by("after-forward").get("location") == f"{d}/big/sub")
check("Enclosing Folder reopens the parent at the same offset", len(scrolls) == 3 and abs(scrolls[2] - scrolls[0]) < 2, str(scrolls))
menus = [l["label"] for l in lines if l["label"].startswith("pathmenu: ")]
check("path bar menu offers Copy Path", menus == ["pathmenu: Copy Path"], str(menus))
rows = {l["label"]: l for l in lines}
add = rows.get("rows after-add", {}); rem = rows.get("rows after-remove", {})
fav = lambda r: r.get("favorites", [])
check("Add to Favorites puts the folder in the sidebar", "plain" in fav(add), str(fav(add)))
check("Remove from Favorites takes it out", "plain" not in fav(rem), str(fav(rem)))
check("trash drop moved the file into the Trash", not os.path.exists(f"{d}/victim1.txt") and os.path.exists(f"{tr}/victim1.txt"))
check("trash drop left other files alone", os.path.exists(f"{d}/victim2.txt"))
t = by("trashdrop → NSDragOperation(16)/NSDragOperation(16)")  # 16 = Move
check("trash drop shows the Move cursor", bool(t), str([l["label"] for l in lines if l["label"].startswith("trashdrop")]))
tv = by("trash-view")
check("Trash row shows the dropped file", "victim1.txt" in tv.get("rows", []), str(tv.get("rows")))
live = by("trash-live")
check("Trash list follows changes made outside the window", "outside.txt" in live.get("rows", []), str(live.get("rows")))
sys.exit(1 if fails else 0)
PY
