#!/bin/zsh
# Background checks for double-click routing (M4 Task 15). Never activates the app, shows
# windows or starts the viewer: FERRITE_BACKGROUND=1 + the test driver on a temp folder, a temp
# index and its own defaults suite, with FERRITE_TEST_NO_VIEWER=1 (viewer opens are recorded).
#   crates/app/tests/double_click.sh        → prints each check and exits 1 if any fails
# Needs a release bundle (scripts/bundle.sh) and python3.
set -uo pipefail
cd "${0:A:h}/../../.."
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
WORK=$(realpath "$(mktemp -d -t ferrite-dblclick)")
D=$WORK/files
mkdir -p $D/folder $WORK/index

# ---- fixtures (all inside the temp folder) ----
printf 'solid t\nendsolid t\n' > $D/part.stl
printf '# Notes\n' > $D/notes.md
printf 'cloud\n' > $D/cloud.md
printf 'cloud psd\n' > $D/cloud.psd
printf '# Second\n' > $D/second.md
printf 'not really a zip' > $D/letter.pages
printf '\xcf\xfa\xed\xfe\0\0\0\0' > $D/tool
python3 -c "import zipfile,sys; zipfile.ZipFile(sys.argv[1],'w').writestr('a.txt','a')" $D/box.zip
ln -s $D/part.stl "$D/part alias.stl"
printf 'BEGIN:VCALENDAR\nVERSION:2.0\nEND:VCALENDAR\n' > $D/invite.ics
printf 'plain words in a file no app claims\n' > $D/data.zzqx9
printf '{\\rtf1\\ansi hello}' > $D/letter.rtf

cat > $WORK/script.txt <<EOF
wait 1200
go $D
wait 800
view list
select part.stl
doubleclick
wait 300
routed stl-double-click
menu openSelection:
wait 300
routed stl-cmd-o
contextmenu item
select tool
contextmenu item
select part alias.stl
doubleclick
wait 300
routed alias-double-click
select letter.pages
doubleclick
wait 300
routed pages-double-click
select cloud.md
doubleclick
wait 300
routed cloud-double-click
select cloud.psd
doubleclick
wait 300
routed cloud-psd-double-click
select invite.ics
doubleclick
wait 300
routed ics-double-click
select data.zzqx9
doubleclick
wait 300
routed unclaimed-double-click
select letter.rtf
doubleclick
wait 300
routed rtf-double-click
select part.stl|second.md|folder|letter.pages
doubleclick
wait 800
routed multi-double-click
dump after-multi
go $D
wait 800
appmenu toggleDoubleClickViewer:
select notes.md
doubleclick
wait 300
routed md-pref-off
appmenu toggleDoubleClickViewer:
doubleclick
wait 300
routed md-pref-on
select folder
doubleclick
wait 800
routed folder-double-click
dump after-folder
quit
EOF

SUITE=com.ferrite.Ferrite.test-dblclick
defaults delete $SUITE >/dev/null 2>&1
trap 'defaults delete $SUITE >/dev/null 2>&1; rm -rf "$WORK"' EXIT
OUT=$WORK/out.jsonl
: > $OUT
FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$WORK/script.txt FERRITE_TEST_OUT=$OUT \
  FERRITE_INDEX_DIR=$WORK/index FERRITE_INDEX_ROOTS=$WORK FERRITE_DEFAULTS_SUITE=$SUITE \
  FERRITE_TEST_NO_VIEWER=1 FERRITE_TEST_DATALESS=$D/cloud.md:$D/cloud.psd "$APP" >/dev/null 2>&1 &
PID=$!
for _ in {1..600}; do
  kill -0 $PID 2>/dev/null || break
  sleep 0.1
done
kill $PID 2>/dev/null && echo '{"label":"TIMEOUT"}' >> $OUT
[[ -n ${KEEP_OUT:-} ]] && cp $OUT $KEEP_OUT

python3 - $OUT $D <<'PY'
import json, sys
lines = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
d = sys.argv[2]
by = {l["label"]: l for l in lines}
fails = 0
def check(name, ok, detail=""):
    global fails
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""))
    fails += 0 if ok else 1
def routed(label):
    l = by.get(f"routed {label}", {})
    return l.get("viewed", []), l.get("opened", [])
check("no timeout", "TIMEOUT" not in by)
check("no unknown commands", not any(l["label"].startswith(("unknown command", "menu action not handled")) for l in lines))
v, o = routed("stl-double-click")
check("double-click .stl → viewer", v == [f"{d}/part.stl"] and o == [], f"viewed={v} opened={o}")
v, o = routed("stl-cmd-o")
check("⌘O .stl → default app, not viewer", v == [] and o == [f"{d}/part.stl"], f"viewed={v} opened={o}")
menus = [l["label"] for l in lines if l["label"].startswith("menu: ")]
check("context menu offers Open in Ferrite Viewer for .stl",
      len(menus) == 2 and "Open | Open in Ferrite Viewer | Open With" in menus[0], menus[0] if menus else "")
check("context menu has no viewer item for a binary", len(menus) == 2 and "Ferrite Viewer" not in menus[1],
      menus[1] if len(menus) > 1 else "")
v, o = routed("alias-double-click")
check("alias resolved before routing", v == [f"{d}/part.stl"] and o == [], f"viewed={v} opened={o}")
v, o = routed("pages-double-click")
check("double-click .pages → default app", v == [] and o == [f"{d}/letter.pages"], f"viewed={v} opened={o}")
v, o = routed("cloud-double-click")
check("cloud-only .md routes by name → viewer", v == [f"{d}/cloud.md"] and o == [], f"viewed={v} opened={o}")
v, o = routed("cloud-psd-double-click")
check("cloud-only .psd (unknown name) → default app, not viewer", v == [] and o == [f"{d}/cloud.psd"],
      f"viewed={v} opened={o}")
v, o = routed("ics-double-click")
check("text file of an unlisted type an app claims (.ics) → default app", v == [] and o == [f"{d}/invite.ics"],
      f"viewed={v} opened={o}")
v, o = routed("unclaimed-double-click")
check("text file no app claims → viewer", v == [f"{d}/data.zzqx9"] and o == [], f"viewed={v} opened={o}")
v, o = routed("rtf-double-click")
check("double-click .rtf → default app", v == [] and o == [f"{d}/letter.rtf"], f"viewed={v} opened={o}")
v, o = routed("multi-double-click")
loc = by.get("after-multi", {}).get("location")
check("multi double-click: first supported file → viewer only once", v == [f"{d}/part.stl"], f"viewed={v}")
check("multi double-click: second file and .pages → default app", sorted(o) == sorted([f"{d}/second.md", f"{d}/letter.pages"]),
      f"opened={o}")
check("multi double-click: folder navigates", loc == f"{d}/folder", f"location={loc}")
v, o = routed("md-pref-off")
check("preference off: .md → default app", v == [] and o == [f"{d}/notes.md"], f"viewed={v} opened={o}")
v, o = routed("md-pref-on")
check("preference back on: .md → viewer", v == [f"{d}/notes.md"] and o == [], f"viewed={v} opened={o}")
f = by.get("routed folder-double-click", {})
loc = by.get("after-folder", {}).get("location")
check("double-click folder navigates", loc == f"{d}/folder" and f.get("viewed") == [] and "opened" not in f,
      f"location={loc} viewed={f.get('viewed')} opened={f.get('opened')}")
sys.exit(1 if fails else 0)
PY
