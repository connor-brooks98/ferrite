#!/bin/zsh
# Background checks for Settings › General (where new windows open, the view folders open in,
# hidden files and the preview pane in new windows), Sidebar (which items show), Search (the
# shortcut, the index's size and Rebuild Index, folders left out of search) and the status bar's
# first-scan progress. Never activates the app or shows windows: FERRITE_BACKGROUND=1 and the test
# driver, a temp folder with its own temp index, and its own defaults suite. The global shortcut
# is never registered in background runs (only the saved choice is checked).
#   crates/app/tests/settings_more.sh      → prints each check and exits 1 if any fails
# Needs a release bundle (scripts/bundle.sh, or FERRITE_APP=…) and python3.
set -uo pipefail
cd "${0:A:h}/../../.."
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
WORK=$(realpath "$(mktemp -d -t ferrite-settings2)")
SUITE=com.ferrite.test.settings2.$$
D=$WORK/files
mkdir -p $D/keep $D/skip $WORK/index
printf 'a\n' > $D/keep/report-alpha.txt
printf 'b\n' > $D/skip/report-beta.txt
trap 'defaults delete $SUITE >/dev/null 2>&1; rm -rf "$WORK"' EXIT

run() {  # run <script> <out>
  env FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$1 FERRITE_TEST_OUT=$2 FERRITE_DEFAULTS_SUITE=$SUITE \
    FERRITE_INDEX_DIR=$WORK/index FERRITE_INDEX_ROOTS=$D "$APP" >/dev/null 2>&1 &
  local pid=$!
  for _ in {1..600}; do
    kill -0 $pid 2>/dev/null || break
    sleep 0.1
  done
  kill $pid 2>/dev/null && echo '{"label":"TIMEOUT"}' >> $2
}
OUT=$WORK/out.jsonl; : > $OUT
cat > $WORK/one.txt <<EOF
waitready
go $D
wait 500
settings
settingsstate tabs
fakescan 2500000 10000000 60
wait 300
statusbar fake
fakescan 1000 none 0
wait 300
statusbar unknown-size
endfakescan
wait 300
statusbar after
quickpanel report
wait 1500
quickdump
searchmac report
wait 1500
dump search-before
settingsset exclude-add $D/skip
quickpanel repo
wait 300
quickpanel report
wait 1500
quickdump
searchmac repo
wait 300
searchmac report
wait 1500
dump search-after
settingsstate search
settingsset rebuild
wait 800
waitready
indexstatus rebuilt
searchmac rep
wait 300
searchmac report
wait 1500
dump search-rebuilt
settingsstate rebuilt
settingsset newwindow last
go $D/keep
wait 500
newwindow
wait 800
dump newwin-last
settingsset view icons
settingsset hidden on
settingsset newwindow documents
newwindow
wait 800
dump newwin-documents
settingsset preview off
settingsset hotkey off
settingsset sidebar recents off
settingsset sidebar tags off
settingsset sidebar trash off
wait 300
sidebarrows hidden
settingsstate saved
quit
EOF
run $WORK/one.txt $OUT
cat > $WORK/two.txt <<EOF
wait 1000
sidebarrows relaunch
settings
settingsstate relaunch
settingsset sidebar recents on
settingsset sidebar tags on
settingsset sidebar trash on
settingsset exclude-remove $D/skip
wait 300
sidebarrows restored
settingsstate restored
quit
EOF
run $WORK/two.txt $OUT
[[ -n ${KEEP_OUT:-} ]] && cp $OUT $KEEP_OUT

python3 - $OUT $D "$(cd ~ && pwd -P)" <<'PY'
import json, re, sys
lines = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
D, HOME = sys.argv[2], sys.argv[3]
by = {}
for l in lines:
    by.setdefault(l["label"], l)
labels = [l["label"] for l in lines]
quick = [l for l in labels if l.startswith("quickpanel ")]
fails = 0
def check(name, ok, detail=""):
    global fails
    fails += not ok
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""))
g = lambda k: by.get(k, {})
check("no run timed out", "TIMEOUT" not in labels, str(labels))
check("Settings has General, Sidebar, Search and Updates tabs",
      g("settings tabs").get("tabs") == ["General", "Sidebar", "Search", "Updates"], str(g("settings tabs").get("tabs")))
# Status bar progress during a first scan.
f = g("statusbar fake")
check("first scan: the status bar shows a progress bar at the share scanned",
      f.get("progress") is not None and abs(f["progress"] - 0.25) < 0.001, str(f.get("progress")))
check("first scan: the status bar says how much is scanned, how much is left and how long",
      all(s in f.get("bar_text", "") for s in ["25% scanned", "7.5 million items left", "about 3 min left"]), f.get("bar_text"))
u = g("statusbar unknown-size")
check("unknown disk size: a count only, no progress bar",
      u.get("progress") is None and "Indexing… 1,000 items" in u.get("bar_text", ""), f"{u.get('progress')} {u.get('bar_text')}")
a = g("statusbar after")
check("after the scan: no progress bar or scan text",
      a.get("progress") is None and "scanned" not in a.get("bar_text", "x scanned"), f"{a.get('progress')} {a.get('bar_text')}")
# Folders left out of search.
before, after = g("search-before").get("rows", []), g("search-after").get("rows", [])
check("before leaving a folder out, search finds files in both folders",
      "report-alpha.txt" in before and "report-beta.txt" in before, str(before))
check("a left-out folder's files disappear from search", "report-alpha.txt" in after and "report-beta.txt" not in after, str(after))
check("and from quick search (the shortcut's panel)",
      len(quick) == 2 and "report-beta.txt" in quick[0] and "report-beta.txt" not in quick[1] and "report-alpha.txt" in quick[1], str(quick))
s = g("settings search")
check("Settings lists the left-out folder", s.get("exclusions") == [D + "/skip"], str(s.get("exclusions")))
check("Settings shows the index's size", re.fullmatch(r"[\d,]+ items, ([\d.]+ (MB|GB)|less than 1 MB) on disk", s.get("index_usage", "")) is not None, s.get("index_usage"))
check("Rebuild Index is available once the index is ready", s.get("rebuild_enabled") is True)
rb = [l for l in labels if l.startswith("index ")]
check("Rebuild Index rebuilds and the index is ready again", any("Ready" in l for l in rb), str(rb))
check("search still works after rebuilding (left-out folder still left out)",
      g("search-rebuilt").get("rows") == ["report-alpha.txt"], str(g("search-rebuilt").get("rows")))
# New windows.
check("new windows can open in the last folder you were in", g("newwin-last").get("location") == D + "/keep", g("newwin-last").get("location"))
nd = g("newwin-documents")
check("new windows can open in Documents", nd.get("location") == HOME + "/Documents", nd.get("location"))
check("folders open in the chosen default view (Icons)", nd.get("view") == "Icon", nd.get("view"))
check("new windows show hidden files when set", nd.get("hidden") is True)
sv = g("settings saved")
check("Settings shows the choices made",
      sv.get("new_window_at") == "Documents" and sv.get("default_view") == "Icons" and sv.get("new_hidden") is True
      and sv.get("new_preview") is False and sv.get("hotkey") == "Off",
      f"{sv.get('new_window_at')} {sv.get('default_view')} {sv.get('new_hidden')} {sv.get('new_preview')} {sv.get('hotkey')}")
check("turning the shortcut off is accepted (no error)", sv.get("hotkey_error") == "", sv.get("hotkey_error"))
# Sidebar items.
h, r, x = g("rows hidden"), g("rows relaunch"), g("rows restored")
def hidden_ok(d):
    return ("Recents" not in d.get("favorites", ["Recents"]) and "AirDrop" in d.get("favorites", [])
            and "Tags" not in d.get("sections", ["Tags"]) and "Favorites" in d.get("sections", [])
            and "Trash" not in d.get("locations", ["Trash"]))
check("hiding Recents, Tags and Trash removes them from the sidebar", hidden_ok(h), str(h))
check("Settings unticks the hidden items", sorted(set(["recents", "airdrop", "icloud", "cloud", "trash", "saved", "tools", "tags"]) - set(sv.get("sidebar_checked", []))) == ["recents", "tags", "trash"], str(sv.get("sidebar_checked")))
check("hidden sidebar items stay hidden after a relaunch", hidden_ok(r), str(r))
rl = g("settings relaunch")
check("the other choices survive a relaunch",
      rl.get("hotkey") == "Off" and rl.get("new_window_at") == "Documents" and rl.get("default_view") == "Icons" and rl.get("exclusions") == [D + "/skip"],
      f"{rl.get('hotkey')} {rl.get('new_window_at')} {rl.get('default_view')} {rl.get('exclusions')}")
check("showing them again puts Recents back in its place, Tags and Trash back",
      x.get("favorites", [])[:2] == ["AirDrop", "Recents"] and "Tags" in x.get("sections", []) and x.get("locations", [])[-1:] == ["Trash"], str(x))
check("removing the left-out folder empties the list", g("settings restored").get("exclusions") == [], str(g("settings restored").get("exclusions")))
sys.exit(1 if fails else 0)
PY
