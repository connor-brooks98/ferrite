#!/bin/zsh
# Background checks for Settings and the updater. Never activates the app, shows windows,
# relaunches, or touches the real app, Trash or GitHub: FERRITE_BACKGROUND=1 and the test driver,
# a temp folder, a stand-in release feed (FERRITE_UPDATE_FEED, a file), a stand-in app to replace
# (FERRITE_UPDATE_TARGET), a stand-in Trash and its own defaults suites.
# The update itself is the real notarized DMG from scripts/release.sh (target/dist.noindex), so
# the checksum, Developer ID, notarization and version checks all run for real.
#   crates/app/tests/settings_update.sh      → prints each check and exits 1 if any fails
# Needs a release bundle (scripts/bundle.sh, or FERRITE_APP=…), a release DMG, and python3.
set -uo pipefail
cd "${0:A:h}/../../.."
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
DMG_SRC=${FERRITE_TEST_DMG:-$(ls -t target/dist.noindex/Ferrite-*.dmg 2>/dev/null | head -1)}
[[ -f "$DMG_SRC" ]] || { echo "No release DMG (run scripts/release.sh, or set FERRITE_TEST_DMG)."; exit 1; }
NEW=${${DMG_SRC:t}#Ferrite-}; NEW=${NEW%.dmg}
WORK=$(realpath "$(mktemp -d -t ferrite-settings)")
S1=com.ferrite.test.settings.$$; S2=com.ferrite.test.settings2.$$; S3=com.ferrite.test.settings3.$$
trap 'defaults delete $S1 >/dev/null 2>&1; defaults delete $S2 >/dev/null 2>&1; defaults delete $S3 >/dev/null 2>&1; rm -rf "$WORK"' EXIT
D=$WORK/files; mkdir -p $D $WORK/trash $WORK/tools $WORK/Caskroom/ferrite
printf '# Notes\n' > $D/notes.md
cp "$DMG_SRC" $WORK/Ferrite-$NEW.dmg
SHA=$(shasum -a 256 $WORK/Ferrite-$NEW.dmg | cut -d' ' -f1)
feed() {  # feed <file> <sha>
  python3 - "$1" "$NEW" "$WORK/Ferrite-$NEW.dmg" "$2" <<'PY'
import json, sys
out, ver, dmg, sha = sys.argv[1:]
json.dump({"tag_name": f"v{ver}", "draft": False, "prerelease": False,
           "body": f"Ferrite {ver} test notes.",
           "assets": [{"name": f"Ferrite-{ver}.dmg", "browser_download_url": f"file://{dmg}",
                       "digest": f"sha256:{sha}"}]}, open(out, "w"))
PY
}
feed $WORK/good.json $SHA
feed $WORK/badsha.json 0000000000000000000000000000000000000000000000000000000000000000
# A DMG holding the local development build (same version, not notarized): must be refused.
mkdir -p $WORK/devdmg/stage
ditto "${APP:h:h:h}" $WORK/devdmg/stage/Ferrite.app
hdiutil create -quiet -srcfolder $WORK/devdmg/stage -fs HFS+ -format UDZO -ov $WORK/devdmg/Ferrite-$NEW.dmg
DEVSHA=$(shasum -a 256 $WORK/devdmg/Ferrite-$NEW.dmg | cut -d' ' -f1)
python3 - $WORK/unnotarized.json "$NEW" $WORK/devdmg/Ferrite-$NEW.dmg $DEVSHA <<'PY'
import json, sys
out, ver, dmg, sha = sys.argv[1:]
json.dump({"tag_name": f"v{ver}", "body": "", "assets": [{"name": f"Ferrite-{ver}.dmg",
           "browser_download_url": f"file://{dmg}", "digest": f"sha256:{sha}"}]}, open(out, "w"))
PY
standin() {  # a fake old Ferrite.app to be replaced
  mkdir -p "$1/Contents/MacOS"
  printf 'old\n' > "$1/Contents/MacOS/old-marker"
  plutil -create xml1 "$1/Contents/Info.plist"
  plutil -insert CFBundleShortVersionString -string 0.0.1 "$1/Contents/Info.plist"
}
standin $WORK/Applications/Ferrite.app
standin $WORK/Other/Ferrite.app

run() {  # run <script> <out> <suite> [env…]
  local script=$1 out=$2 suite=$3; shift 3
  env FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$script FERRITE_TEST_OUT=$out FERRITE_DEFAULTS_SUITE=$suite \
    FERRITE_INDEX_DIR= FERRITE_INDEX_ROOTS= FERRITE_TEST_NO_VIEWER=1 FERRITE_TRASH_DIR=$WORK/trash \
    FERRITE_TOOLS_DIR=$WORK/tools FERRITE_UPDATE_CURRENT=0.0.1 "$@" "$APP" >/dev/null 2>&1 &
  local pid=$!
  for _ in {1..900}; do
    kill -0 $pid 2>/dev/null || break
    sleep 0.1
  done
  kill $pid 2>/dev/null && echo '{"label":"TIMEOUT"}' >> $out
}
OUT=$WORK/out.jsonl; : > $OUT
# 1. General: appearance and double-click.
cat > $WORK/1.txt <<EOF
wait 800
settings
settingsstate start
settingsset appearance dark
wait 300
settingsstate dark
go $D
wait 600
settingsset doubleclick off
select notes.md
doubleclick
wait 300
routed dbl-off
settingsset doubleclick on
select notes.md
doubleclick
wait 300
routed dbl-on
quit
EOF
run $WORK/1.txt $OUT $S1
# 2. A relaunch keeps Dark; back to Automatic.
printf 'wait 800\nsettings\nsettingsstate relaunch\nsettingsset appearance auto\nwait 300\nsettingsstate auto\nquit\n' > $WORK/2.txt
run $WORK/2.txt $OUT $S1
# 3. Up to date (pretending to be the release's version already).
printf 'wait 500\nsettings updates\nsettingsset checknow\nwait 300\nupdatewait\nsettingsstate uptodate\nquit\n' > $WORK/3.txt
run $WORK/3.txt $OUT $S1 FERRITE_UPDATE_FEED=$WORK/good.json FERRITE_UPDATE_CURRENT=$NEW
# 4. A download whose checksum doesn't match is refused; the old app stays.
printf 'wait 500\nupdatewait\nsettings updates\nsettingsset checknow\nwait 300\nupdatewait\nsettingsstate bad-found\nsettingsset install\nwait 300\nupdatewait\nsettingsstate bad-install\nquit\n' > $WORK/4.txt
run $WORK/4.txt $OUT $S1 FERRITE_UPDATE_FEED=$WORK/badsha.json FERRITE_UPDATE_TARGET=$WORK/Applications/Ferrite.app
BAD_KEPT=$(plutil -extract CFBundleShortVersionString raw $WORK/Applications/Ferrite.app/Contents/Info.plist)
# 4b. A matching checksum but an app Apple hasn't notarized is refused too.
printf 'wait 500\nupdatewait\nsettings updates\nsettingsset checknow\nwait 300\nupdatewait\nsettingsset install\nwait 300\nupdatewait\nsettingsstate unnotarized\nquit\n' > $WORK/4b.txt
run $WORK/4b.txt $OUT $S1 FERRITE_UPDATE_FEED=$WORK/unnotarized.json FERRITE_UPDATE_TARGET=$WORK/Applications/Ferrite.app
UNNOT_KEPT=$(plutil -extract CFBundleShortVersionString raw $WORK/Applications/Ferrite.app/Contents/Info.plist)
# 5. Installed with Homebrew: point at brew, no Install button.
printf 'wait 500\nupdatewait\nsettings updates\nsettingsset checknow\nwait 300\nupdatewait\nsettingsstate brew\nquit\n' > $WORK/5.txt
run $WORK/5.txt $OUT $S1 FERRITE_UPDATE_FEED=$WORK/good.json FERRITE_UPDATE_TARGET=$WORK/Applications/Ferrite.app FERRITE_CASKROOM=$WORK/Caskroom
# 6. Not in an Applications folder: download and check the DMG, don't replace.
printf 'wait 500\nupdatewait\nsettings updates\nsettingsset checknow\nwait 300\nupdatewait\nsettingsstate other\nsettingsset install\nwait 300\nupdatewait\nsettingsstate other-done\nquit\n' > $WORK/6.txt
run $WORK/6.txt $OUT $S1 FERRITE_UPDATE_FEED=$WORK/good.json FERRITE_UPDATE_TARGET=$WORK/Other/Ferrite.app
OTHER_KEPT=$(plutil -extract CFBundleShortVersionString raw $WORK/Other/Ferrite.app/Contents/Info.plist)
# 7. The daily check at launch finds the update; Install replaces the stand-in app.
printf 'wait 500\nupdatewait\nsettings updates\nsettingsstate auto-found\nsettingsset install\nwait 300\nupdatewait\nsettingsstate installed\nquit\n' > $WORK/7.txt
run $WORK/7.txt $OUT $S2 FERRITE_UPDATE_FEED=$WORK/good.json FERRITE_UPDATE_TARGET=$WORK/Applications/Ferrite.app
NEW_VER=$(plutil -extract CFBundleShortVersionString raw $WORK/Applications/Ferrite.app/Contents/Info.plist 2>/dev/null)
REQ='anchor apple generic and identifier "com.ferrite.Ferrite" and certificate leaf[subject.OU] = "MA6AYT99PS"'
codesign --verify --deep --strict -R="$REQ" $WORK/Applications/Ferrite.app 2>/dev/null && NEW_SIGNED=1 || NEW_SIGNED=0
OLD_IN_TRASH=$(ls $WORK/trash/*/Contents/MacOS/old-marker 2>/dev/null | wc -l | tr -d ' ')
# 8. Automatic checks off: nothing is checked at launch.
defaults write $S3 autoUpdateCheck -bool false
printf 'wait 1500\nsettings updates\nsettingsstate auto-off\nquit\n' > $WORK/8.txt
run $WORK/8.txt $OUT $S3 FERRITE_UPDATE_FEED=$WORK/good.json
MOUNTS=$(hdiutil info | grep -c "$WORK" || true)
[[ -n ${KEEP_OUT:-} ]] && cp $OUT $KEEP_OUT

python3 - $OUT "$D" "$NEW" "$BAD_KEPT" "$OTHER_KEPT" "$NEW_VER" $NEW_SIGNED $OLD_IN_TRASH $MOUNTS "$UNNOT_KEPT" <<'PY'
import json, sys
out, d, new, bad_kept, other_kept, new_ver, new_signed, old_in_trash, mounts, unnot_kept = sys.argv[1:]
lines = [json.loads(l) for l in open(out) if l.strip()]
by = {l["label"]: l for l in lines}
fails = 0
def check(name, ok, detail=""):
    global fails
    fails += not ok
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""))
g = lambda k: by.get(f"settings {k}", {})
check("no run timed out", not any(l["label"] == "TIMEOUT" for l in lines), str([l["label"] for l in lines]))
s = g("start")
check("Settings opens (in the background) on General", s.get("settings_open") is True and s.get("tab") == 0, str(s))
check("Appearance starts at Automatic", s.get("appearance_popup") == "Automatic", str(s.get("appearance_popup")))
check("Double-click setting starts on", s.get("double_click") is True)
check("Full Disk Access status is shown", s.get("fda", "").startswith("Full Disk Access: "), str(s.get("fda")))
check("Dark makes the app dark", g("dark").get("effective_appearance") == "NSAppearanceNameDarkAqua", str(g("dark").get("effective_appearance")))
off, on = by.get("routed dbl-off", {}), by.get("routed dbl-on", {})
check("double-click setting off → .md opens in its usual app",
      off.get("viewed") == [] and off.get("opened") == [f"{d}/notes.md"], f"{off.get('viewed')} {off.get('opened')}")
check("double-click setting on → .md opens in Ferrite Viewer",
      on.get("viewed") == [f"{d}/notes.md"] and not on.get("opened"), f"{on.get('viewed')} {on.get('opened')}")
r = g("relaunch")
check("Dark is kept after a relaunch", r.get("appearance_popup") == "Dark" and r.get("effective_appearance") == "NSAppearanceNameDarkAqua", str(r))
check("Automatic follows the system again", g("auto").get("appearance_popup") == "Automatic")
u = g("uptodate")
check("Updates tab shows the version", u.get("tab") == 3 and u.get("version") == f"Ferrite {new}", str(u.get("version")))
check("same version → up to date, no Install", u.get("update") == f"uptodate {new}" and u.get("install_shown") is False
      and "latest version" in u.get("status", ""), str(u))
bf, bi = g("bad-found"), g("bad-install")
check("newer release → available, notes and Install and Relaunch shown",
      bf.get("update") == f"available {new}" and bf.get("notes_shown") is True and bf.get("install_shown") is True
      and bf.get("install_title") == "Install and Relaunch", str(bf))
check("checksum mismatch → refused with a reason", bi.get("update", "").startswith("failed") and "checksum" in bi.get("status", ""), str(bi.get("status")))
check("checksum mismatch → the old app is untouched", bad_kept == "0.0.1", bad_kept)
un = g("unnotarized")
check("not notarized (or not Ferrite's team) → refused, old app untouched",
      un.get("update", "").startswith("failed") and ("notarized" in un.get("status", "") or "signed" in un.get("status", ""))
      and unnot_kept == "0.0.1", f"{un.get('status')} / {unnot_kept}")
b = g("brew")
check("Homebrew install → no Install button, points at brew upgrade",
      b.get("install_shown") is False and "brew upgrade --cask ferrite" in b.get("way_note", ""), str(b))
o, od = g("other"), g("other-done")
check("outside Applications → Download… with the reason",
      o.get("install_title") == "Download…" and "Applications" in o.get("way_note", ""), str(o))
check("outside Applications → DMG downloaded and checked, app not replaced",
      od.get("update") == f"dmgopened {new}" and other_kept == "0.0.1", f"{od.get('update')} / {other_kept}")
af, ins = g("auto-found"), g("installed")
check("the daily check at launch finds the update", af.get("update") == f"available {new}", str(af.get("update")))
check("Install and Relaunch installs it (relaunch skipped in tests)", ins.get("update") == f"installed {new}", str(ins.get("status")))
check("the new app is in place, the release's version", new_ver == new, new_ver)
check("the new app is signed by Ferrite's team", new_signed == "1")
check("the old app went to the (stand-in) Trash", old_in_trash == "1", old_in_trash)
check("automatic checks off → nothing checked at launch", g("auto-off").get("update") == "idle"
      and g("auto-off").get("auto_check") is False, str(g("auto-off")))
check("no disk image left mounted", mounts == "0", mounts)
sys.exit(1 if fails else 0)
PY
