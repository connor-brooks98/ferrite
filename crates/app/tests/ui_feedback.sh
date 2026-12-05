#!/bin/zsh
# Background checks for the owner's UI feedback on M4: divider grab zones, the preview pane
# opening only while something is selected, the toolbar band above the pane, the viewer refitting
# on resize, and the Trash bar's Empty Trash button. Never activates the app or shows windows:
# FERRITE_BACKGROUND=1 and the test driver, on a temp folder, a temp index, its own defaults
# suite, and a stand-in Trash folder (FERRITE_TRASH_DIR) — the real Trash is never read or
# emptied, and Empty Trash's confirmation is answered by the driver (never shown).
#   crates/app/tests/ui_feedback.sh        → prints each check and exits 1 if any fails
# Needs a release bundle (scripts/bundle.sh, or FERRITE_APP=…) and python3.
set -uo pipefail
cd "${0:A:h}/../../.."
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
WORK=$(realpath "$(mktemp -d -t ferrite-uifb)")
D=$WORK/files
TRASH=$WORK/stand-in-trash
TOOLS=$WORK/tools
mkdir -p $D $TRASH $TOOLS $WORK/index

# ---- fixtures (all inside the temp folder) ----
printf '# Notes\n\nSome text.\n' > $D/notes.md
printf 'plain\n' > $D/other.txt
printf 'old draft\n' > $TRASH/draft.txt
printf 'old notes\n' > $TRASH/notes-old.md
python3 - "$D" <<'PY'
import struct, sys, zlib
d = sys.argv[1]
# A portrait photo-sized PNG (3024 × 4032, like a phone photo), turned into a JPEG below.
w, h = 3024, 4032
row = b"\x00" + bytes((x * 5) % 256 for x in range(w * 3))
raw = row * h
def chunk(t, b):
    return struct.pack(">I", len(b)) + t + b + struct.pack(">I", zlib.crc32(t + b) & 0xFFFFFFFF)
open(f"{d}/photo.png", "wb").write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(raw, 1)) + chunk(b"IEND", b""))
# A one-page US Letter PDF.
stream = b"BT /F1 24 Tf 72 700 Td (Ferrite) Tj ET"
objs = [b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
        b"<< /Length %d >>\nstream\n" % len(stream) + stream + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
out = b"%PDF-1.4\n"
offs = []
for i, o in enumerate(objs, 1):
    offs.append(len(out))
    out += b"%d 0 obj\n" % i + o + b"\nendobj\n"
x = len(out)
out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1)
out += b"".join(b"%010d 00000 n \n" % o for o in offs)
out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objs) + 1, x)
open(f"{d}/doc.pdf", "wb").write(out)
PY
cp crates/preview/tests/data/sample.docx crates/preview/tests/data/sample.pptx $D/
sips -s format jpeg $D/photo.png --out $D/photo.jpg >/dev/null 2>&1
rm -f $D/photo.png
mkdir -p $D/afolder

# ---- driver scripts ----
cat > $WORK/script.txt <<EOF
wait 1200
go $D
wait 800
view list
previewpane on
wait 600
layout nothing-selected
select photo.jpg
wait 1200
layout one-selected
previewstate one-selected
previewwidth 360
wait 400
select
wait 800
layout deselected
previewstate deselected
select afolder
wait 800
layout folder-only
select notes.md
wait 1000
layout reopened
select notes.md|other.txt
wait 600
layout multi
previewpane off
wait 600
layout feature-off
previewpane on
select other.txt
wait 800
layout feature-on
select afolder
wait 800
layout folder-closes
view gallery
wait 800
layout gallery
view list
go $D
wait 800
sidebar trash
wait 1500
trashbar full
trashbarpress no
wait 1200
trashbar declined
trashbarpress yes
wait 2000
trashbar emptied
go $D
wait 800
trashbar left
viewer $D/photo.jpg
viewerwaitclosed
quit
EOF
cat > $WORK/viewer.txt <<'EOF'
viewerwait
viewerresize 900 640
wait 500
viewerdump img-initial
viewerresize 1500 1100
wait 500
viewerdump img-bigger
viewerresize 520 380
wait 500
viewerdump img-smaller
viewerzoom in
wait 300
viewerdump img-zoomed
viewerresize 1500 1100
wait 500
viewerdump img-zoomed-resized
viewerzoom fit
wait 400
viewerdump img-refit
viewerclose
EOF
# The PDF check runs in a second viewer process (one file per viewer).
cat > $WORK/viewer-pdf.txt <<'EOF'
viewerwait
viewerresize 700 500
wait 600
viewerdump pdf-initial
viewerresize 1500 1100
wait 600
viewerdump pdf-bigger
viewerclose
EOF

# Word and PowerPoint: the Pages tab (page 1 first, the rest inserted), fit to width, Zoom to
# Fit after zooming in.
cat > $WORK/viewer-office.txt <<'EOF'
viewerwait
viewerresize 700 500
wait 1500
viewerdump office-initial
viewerresize 1500 1100
wait 600
viewerdump office-bigger
viewerzoom in
wait 300
viewerdump office-zoomed
viewerzoom fit
wait 400
viewerdump office-fit
viewertab 1
wait 300
viewerdump office-reading
viewertab 0
wait 300
viewerdump office-pages-again
viewerclose
EOF

SUITE=com.ferrite.Ferrite.test-uifeedback
defaults delete $SUITE >/dev/null 2>&1
trap 'defaults delete $SUITE >/dev/null 2>&1; rm -rf "$WORK"' EXIT
# Every run gets the stand-in Trash AND a throwaway history folder (FERRITE_TOOLS_DIR): Empty
# Trash rewrites the cleanup history, which must never be the owner's real one.
run() {  # run <script> <viewer script> <out> <viewer out> [extra env…]
  local script=$1 vscript=$2 out=$3 vout=$4; shift 4
  env FERRITE_VIEWER_TEST_SCRIPT=$vscript FERRITE_VIEWER_TEST_OUT=$vout \
    FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$script FERRITE_TEST_OUT=$out \
    FERRITE_INDEX_DIR=$WORK/index FERRITE_INDEX_ROOTS=$WORK FERRITE_DEFAULTS_SUITE=$SUITE \
    FERRITE_TRASH_DIR=$TRASH FERRITE_TOOLS_DIR=$TOOLS "$@" "$APP" >/dev/null 2>&1 &
  local pid=$!
  for _ in {1..900}; do
    kill -0 $pid 2>/dev/null || break
    sleep 0.1
  done
  kill $pid 2>/dev/null && echo '{"label":"TIMEOUT"}' >> $out
}
OUT=$WORK/out.jsonl; VOUT=$WORK/viewer.out; POUT=$WORK/pdf.jsonl; PVOUT=$WORK/pdf-viewer.out
: > $OUT; : > $VOUT; : > $POUT; : > $PVOUT
run $WORK/script.txt $WORK/viewer.txt $OUT $VOUT
printf 'wait 1000\nviewer %s\nviewerwaitclosed\nquit\n' $D/doc.pdf > $WORK/pdf-script.txt
run $WORK/pdf-script.txt $WORK/viewer-pdf.txt $POUT $PVOUT
DOUT=$WORK/docx.jsonl; DVOUT=$WORK/docx-viewer.out; SOUT=$WORK/pptx.jsonl; SVOUT=$WORK/pptx-viewer.out
: > $DOUT; : > $DVOUT; : > $SOUT; : > $SVOUT
printf 'wait 1000\nviewer %s\nviewerwaitclosed\nquit\n' $D/sample.docx > $WORK/docx-script.txt
run $WORK/docx-script.txt $WORK/viewer-office.txt $DOUT $DVOUT
printf 'wait 1000\nviewer %s\nviewerwaitclosed\nquit\n' $D/sample.pptx > $WORK/pptx-script.txt
run $WORK/pptx-script.txt $WORK/viewer-office.txt $SOUT $SVOUT
TRASH_LEFT=$(ls -A $TRASH | wc -l | tr -d ' ')
# Refusals: a destructive driver command without FERRITE_TOOLS_DIR (here: emptied to nothing)
# must refuse, and leave the stand-in Trash alone.
printf 'keep\n' > $TRASH/keep.txt
ROUT=$WORK/refuse.jsonl; : > $ROUT
printf 'wait 800\nemptytrash confirm\nwait 800\ntrashpath %s\nwait 300\nquit\n' $D/other.txt > $WORK/refuse.txt
run $WORK/refuse.txt /dev/null $ROUT /dev/null FERRITE_TOOLS_DIR=
REFUSE_KEPT=$(ls $TRASH/keep.txt $D/other.txt 2>/dev/null | wc -l | tr -d ' ')
HISTORY=$(ls $TOOLS)
# A Trash Ferrite may not list (macOS guards ~/.Trash without Full Disk Access): the view says
# so instead of looking empty. A mode-000 stand-in folder gives the same EACCES/EPERM.
LOCKED=$WORK/locked-trash; mkdir -p $LOCKED; printf 'x\n' > $LOCKED/hidden.txt; chmod 000 $LOCKED
LOUT=$WORK/locked.jsonl; : > $LOUT
printf 'wait 800\nsidebar trash\nwait 1500\ndump trash-locked\nquit\n' > $WORK/locked.txt
run $WORK/locked.txt /dev/null $LOUT /dev/null FERRITE_TRASH_DIR=$LOCKED
chmod 755 $LOCKED
# Index modes. (1) Build a small index read-write in a temp folder; (2) open it READ-ONLY and
# check nothing in that folder changed (names, sizes, mtimes); (3) read-only on an empty folder
# builds nothing; (4) a test run without FERRITE_INDEX_DIR has no index at all.
IDX=$WORK/ridx; ROOTS=$WORK/rroots; EMPTYIDX=$WORK/emptyidx
mkdir -p $IDX $ROOTS/sub $EMPTYIDX
for n in alpha beta gamma; do printf 'x\n' > $ROOTS/sub/$n.txt; done
IOUT=$WORK/index.jsonl; : > $IOUT
printf 'waitready\nindexstatus rw\nquit\n' > $WORK/idx-rw.txt
run $WORK/idx-rw.txt /dev/null $IOUT /dev/null FERRITE_INDEX_DIR=$IDX FERRITE_INDEX_ROOTS=$ROOTS
snap() { (cd $1 && find . -type f -print0 | sort -z | xargs -0 stat -f '%N %z %Fm' 2>/dev/null) }
BEFORE=$(snap $IDX)
printf 'waitready\nindexstatus ro\nwait 1500\nquit\n' > $WORK/idx-ro.txt
run $WORK/idx-ro.txt /dev/null $IOUT /dev/null FERRITE_INDEX_DIR=$IDX FERRITE_INDEX_ROOTS=$ROOTS FERRITE_INDEX_READONLY=1
AFTER=$(snap $IDX)
[[ "$BEFORE" == "$AFTER" && -n "$BEFORE" ]] && RO_SAME=1 || RO_SAME=0
printf 'wait 2500\nindexstatus ro-empty\nquit\n' > $WORK/idx-roe.txt
run $WORK/idx-roe.txt /dev/null $IOUT /dev/null FERRITE_INDEX_DIR=$EMPTYIDX FERRITE_INDEX_ROOTS=$ROOTS FERRITE_INDEX_READONLY=1
RO_EMPTY_FILES=$(ls -A $EMPTYIDX | wc -l | tr -d ' ')
printf 'wait 1500\nindexstatus off\nquit\n' > $WORK/idx-off.txt
run $WORK/idx-off.txt /dev/null $IOUT /dev/null FERRITE_INDEX_DIR= FERRITE_INDEX_ROOTS=
[[ -n ${KEEP_OUT:-} ]] && cat $OUT $VOUT $POUT $PVOUT $IOUT $DVOUT $SVOUT > $KEEP_OUT

# ---- checks ----
python3 - $OUT $VOUT $PVOUT $TRASH_LEFT $D $ROUT $REFUSE_KEPT "$HISTORY" $IOUT $RO_SAME $RO_EMPTY_FILES $DVOUT $SVOUT $LOUT <<'PY'
import json, sys
def load(p):
    return [json.loads(l) for l in open(p) if l.strip()]
lines, vlines, plines = load(sys.argv[1]), load(sys.argv[2]), load(sys.argv[3])
trash_left, d = int(sys.argv[4]), sys.argv[5]
rlines, refuse_kept, history = load(sys.argv[6]), int(sys.argv[7]), sys.argv[8]
ilines, ro_same, ro_empty_files = load(sys.argv[9]), sys.argv[10] == "1", int(sys.argv[11])
docx_lines, pptx_lines = load(sys.argv[12]), load(sys.argv[13])
by = {}
for l in lines + vlines + plines:
    by.setdefault(l["label"], l)
fails = 0
def check(name, ok, detail=""):
    global fails
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""))
    fails += 0 if ok else 1
def lay(label):
    return by.get(f"layout {label}", {})

check("no timeout", "TIMEOUT" not in by)
check("no unknown commands", not any(l["label"].startswith("unknown command") for l in lines + vlines + plines),
      "; ".join(l["label"] for l in lines + vlines + plines if l["label"].startswith("unknown")))

# 1. Dividers: a comfortable grab zone.
n = lay("one-selected")
check("sidebar divider grab zone ≥ 6 pt", n.get("sidebar_grab", 0) >= 6, f"{n.get('sidebar_grab')} pt")
check("pane divider grab zone ≥ 6 pt", n.get("pane_grab", 0) >= 6, f"{n.get('pane_grab')} pt")
check("collapsed pane: its divider takes no drags", lay("nothing-selected").get("pane_grab", -1) == 0,
      f"{lay('nothing-selected').get('pane_grab')}")

# 2. The pane opens only while something is selected, at the last width.
e = lay("nothing-selected")
check("nothing selected → pane width 0", e.get("pane_width", -1) == 0 and e.get("pane_collapsed") is True,
      f"width={e.get('pane_width')} collapsed={e.get('pane_collapsed')}")
check("one file selected → pane open (300 pt)", abs(n.get("pane_width", 0) - 300) <= 1, f"{n.get('pane_width')}")
check("one file selected → it is previewed", by.get("previewstate one-selected", {}).get("renderer") == "image",
      repr(by.get("previewstate one-selected", {}).get("renderer")))
ds = lay("deselected")
check("deselected → pane width 0 again", ds.get("pane_width", -1) == 0, f"{ds.get('pane_width')}")
check("deselected → preview released", by.get("previewstate deselected", {}).get("has_content") is False)
check("reopens at the user's last width (360)", abs(lay("reopened").get("pane_width", 0) - 360) <= 1,
      f"{lay('reopened').get('pane_width')}")
check("growing the selection keeps the pane open", lay("multi").get("pane_width", 0) > 0, f"{lay('multi').get('pane_width')}")
check("eye button off → pane closed", lay("feature-off").get("pane_width", -1) == 0)
check("eye button on + a selection → pane open", lay("feature-on").get("pane_width", 0) > 0)
check("a selected folder doesn't open the pane", lay("folder-only").get("pane_width", -1) == 0,
      f"{lay('folder-only').get('pane_width')}")
check("selecting a folder closes an open pane", lay("folder-closes").get("pane_width", -1) == 0,
      f"{lay('folder-closes').get('pane_width')}")
check("gallery keeps its own preview (pane closed)", lay("gallery").get("pane_width", -1) == 0)

# 3. The toolbar band: pane and content start below it; the sidebar runs up under the titlebar.
for lab in ["one-selected", "reopened"]:
    l = lay(lab)
    check(f"{lab}: pane top ≤ toolbar bottom", 0 < l.get("pane_top", 1e9) <= l.get("toolbar_bottom", 0) + 0.5,
          f"pane_top={l.get('pane_top')} toolbar_bottom={l.get('toolbar_bottom')}")
    check(f"{lab}: content | pane split top ≤ toolbar bottom",
          0 < l.get("split_top", 1e9) <= l.get("toolbar_bottom", 0) + 0.5,
          f"split_top={l.get('split_top')} toolbar_bottom={l.get('toolbar_bottom')}")
check("toolbar band is below the window top (unified toolbar)",
      n.get("toolbar_bottom", 1e9) < n.get("window_top", 0), f"{n.get('toolbar_bottom')} < {n.get('window_top')}")
check("sidebar still runs up under the titlebar (Finder)",
      abs(n.get("sidebar_top", 0) - n.get("window_top", -1)) <= 0.5, f"{n.get('sidebar_top')} vs {n.get('window_top')}")

# 4. The viewer refits and centres on resize.
def z(label):
    return (by.get(label) or {}).get("zoom") or {}
def centred(zz, tol=1.5):
    vw, vh = zz["view"]; x, y, w, h = zz["doc"]
    return (w > vw + tol or abs(x - (vw - x - w)) <= tol) and (h > vh + tol or abs(y - (vh - y - h)) <= tol)
def fits(zz, tol=1.5):
    vw, vh = zz["view"]; x, y, w, h = zz["doc"]
    return w <= vw + tol and h <= vh + tol and (abs(w - vw) <= tol or abs(h - vh) <= tol)
i, b, s = z("img-initial"), z("img-bigger"), z("img-smaller")
ok = bool(i and b and s)
check("viewer: image fits the window and is centred", ok and i.get("fit") and fits(i) and centred(i), f"{i}")
check("viewer: bigger window → image refits larger, centred",
      ok and b["magnification"] > i["magnification"] * 1.3 and fits(b) and centred(b), f"{b}")
check("viewer: smaller window → image refits smaller, centred",
      ok and s["magnification"] < i["magnification"] and fits(s) and centred(s), f"{s}")
zz, zr = z("img-zoomed"), z("img-zoomed-resized")
check("viewer: after zooming, resizing keeps the user's zoom",
      bool(zz and zr) and zz.get("fit") is False and abs(zr["magnification"] - zz["magnification"]) < 1e-3,
      f"{zz.get('magnification')} → {zr.get('magnification')}")
check("viewer: zoomed content smaller than the window stays centred", bool(zr) and centred(zr), f"{zr}")
pi, pb = (by.get("pdf-initial") or {}).get("pdf") or {}, (by.get("pdf-bigger") or {}).get("pdf") or {}
check("viewer: PDF auto-scales larger with the window",
      bool(pi and pb) and pb.get("auto") and pb["scale"] > pi["scale"] * 1.3, f"{pi.get('scale')} → {pb.get('scale')}")
if pb:
    vw = pb["view"][0]; x, _, w, _ = pb["page"]
    check("viewer: PDF page centred horizontally", abs(x - (vw - x - w)) <= 24, f"page x={x:.1f} w={w:.1f} view={vw:.1f}")

rf = z("img-refit")
check("viewer: Zoom to Fit after zooming → fits and follows the window again",
      bool(rf) and rf.get("fit") is True and fits(rf) and centred(rf), f"{rf}")

# 4b. Word and PowerPoint as pages.
for name, ls, pages in [("docx", docx_lines, None), ("pptx", pptx_lines, 5)]:
    ob = {l["label"]: l for l in ls}
    o = [ob.get(k) or {} for k in ["office-initial", "office-bigger", "office-zoomed", "office-fit"]]
    pd = [x.get("pdf") or {} for x in o]
    check(f"viewer {name}: Office renderer with a Pages view", o[0].get("renderer") == "office" and bool(pd[0]),
          f"renderer={o[0].get('renderer')!r} pdf={pd[0]}")
    n = pd[0].get("pages", 0)
    check(f"viewer {name}: every page arrived", (n == pages) if pages else n >= 5, f"{n} pages")
    check(f"viewer {name}: pages fit the width and grow with the window",
          bool(pd[1]) and pd[0].get("auto") and pd[1].get("auto") and pd[1]["scale"] > pd[0]["scale"] * 1.3,
          f"{pd[0].get('scale')} → {pd[1].get('scale')}")
    check(f"viewer {name}: zoom in leaves fit mode", bool(pd[2]) and pd[2].get("auto") is False
          and pd[2]["scale"] > pd[1]["scale"] * 1.05, f"{pd[2]}")
    check(f"viewer {name}: Zoom to Fit restores fit mode", bool(pd[3]) and pd[3].get("auto") is True
          and abs(pd[3]["scale"] - pd[1]["scale"]) < 0.02 * pd[1]["scale"], f"{pd[3]}")
    check(f"viewer {name}: Zoom to Fit is in the toolbar", "viewer.zoomToFit" in o[0].get("tools", []),
          str(o[0].get("tools")))
    rd, pg = ob.get("office-reading") or {}, ob.get("office-pages-again") or {}
    zooms = {"viewer.zoomIn", "viewer.zoomOut", "viewer.zoomActual", "viewer.zoomToFit"}
    check(f"viewer {name}: Reading tab → zoom tools disabled", bool(rd) and not zooms & set(rd.get("tools", [])),
          str(rd.get("tools")))
    check(f"viewer {name}: back on Pages → zoom tools enabled", zooms <= set(pg.get("tools", [])), str(pg.get("tools")))
    if pages:
        check(f"viewer {name}: facts list the slides", "Slides=5" in o[0].get("facts", []), str(o[0].get("facts")))

# 5. Trash: icon and Empty Trash bar (stand-in Trash only).
f, dc, em, lf = (by.get(f"trashbar {k}", {}) for k in ["full", "declined", "emptied", "left"])
check("Trash shown → Empty Trash bar, enabled", f.get("trashbar_shown") is True and f.get("trashbar_enabled") is True
      and f.get("trashbar_title") == "Empty Trash", f"{f}")
check("non-empty Trash → sidebar shows trash.fill", f.get("sidebar_trash_symbol") == "trash.fill", repr(f.get("sidebar_trash_symbol")))
check("declining the confirmation deletes nothing", dc.get("trashbar_enabled") is True)
check("confirming empties the stand-in Trash", trash_left == 0, f"{trash_left} left")
check("empty Trash → button disabled", em.get("trashbar_shown") is True and em.get("trashbar_enabled") is False, f"{em}")
check("empty Trash → sidebar shows trash", em.get("sidebar_trash_symbol") == "trash", repr(em.get("sidebar_trash_symbol")))
check("leaving the Trash hides the bar", lf.get("trashbar_shown") is False, f"{lf}")
check("Empty Trash wrote its history to the throwaway FERRITE_TOOLS_DIR", "cleanup-history.json" in history, repr(history))
rl = [l["label"] for l in rlines]
check("without FERRITE_TOOLS_DIR, emptytrash and trashpath refuse",
      "emptytrash refused: no FERRITE_TOOLS_DIR" in rl and "trashpath refused: no FERRITE_TOOLS_DIR" in rl, str(rl))
check("refused commands deleted and trashed nothing", refuse_kept == 2, f"{refuse_kept} of 2 files left")
# One `indexstatus` line per run, in run order: rw, ro, ro-empty, off.
st = [l["label"] for l in ilines if l["label"].startswith("index ")]
check("index: read-write test folder builds and becomes ready", len(st) >= 1 and "Ready" in st[0] and "entries: 0" not in st[0], st[:1])
check("index: read-only opens the same index, ready with entries", len(st) >= 2 and "Ready" in st[1] and "entries: 0" not in st[1], st[1:2])
check("index: read-only changed nothing in its folder (names, sizes, mtimes)", ro_same)
check("index: read-only on an empty folder builds nothing", ro_empty_files == 0 and len(st) >= 3 and "Unavailable" in st[2],
      f"{ro_empty_files} files; {st[2:3]}")
check("index: a test run without FERRITE_INDEX_DIR has no index", len(st) >= 4 and "no index in this test run" in st[3], st[3:4])
lk = next((l for l in load(sys.argv[14]) if l.get("label") == "trash-locked"), {})
check("an unreadable Trash asks for Full Disk Access instead of looking empty",
      "Full Disk Access" in lk.get("overlay", ""), repr(lk.get("overlay")))
sys.exit(1 if fails else 0)
PY