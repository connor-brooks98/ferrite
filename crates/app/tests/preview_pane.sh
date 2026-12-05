#!/bin/zsh
# Background checks for the preview pane (M4 Task 13). Never activates the app or shows windows:
# the app runs with FERRITE_BACKGROUND=1 and the test driver, like scripts/bgtest.sh, on a temp
# folder, with a temp index (the real index is never touched).
#   crates/app/tests/preview_pane.sh        → prints each check and exits 1 if any fails
# Needs a release bundle (scripts/bundle.sh) and python3.
set -uo pipefail
cd "${0:A:h}/../../.."
APP=${FERRITE_APP:-target/release/bundle/osx/Ferrite.app/Contents/MacOS/Ferrite}
WORK=$(mktemp -d -t ferrite-pane)
trap 'rm -rf "$WORK"' EXIT
D=$WORK/files
mkdir -p $D/jpegs $D/folder/sub $WORK/index

# ---- fixtures (all inside the temp folder) ----
python3 - "$D" <<'PY'
import os, struct, sys, zlib, zipfile
d = sys.argv[1]
def png(w, h):
    raw = b"".join(b"\x00" + bytes(v for x in range(w) for v in ((x * 7) % 256, (y * 5) % 256, 128))
                   for y in range(h))
    def chunk(t, b):
        return struct.pack(">I", len(b)) + t + b + struct.pack(">I", zlib.crc32(t + b) & 0xFFFFFFFF)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))
open(f"{d}/notes.md", "w").write("# Title\n\nSome *markdown* text.\n\n- one\n- two\n")
model = ('<?xml version="1.0" encoding="UTF-8"?><model unit="millimeter" '
         'xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02"><resources>'
         '<object id="1" type="model"><mesh><vertices><vertex x="0" y="0" z="0"/>'
         '<vertex x="10" y="0" z="0"/><vertex x="0" y="10" z="0"/><vertex x="0" y="0" z="10"/>'
         '</vertices><triangles><triangle v1="0" v2="1" v3="2"/><triangle v1="0" v2="1" v3="3"/>'
         '<triangle v1="0" v2="2" v3="3"/><triangle v1="1" v2="2" v3="3"/></triangles></mesh>'
         '</object></resources><build><item objectid="1"/></build></model>')
with zipfile.ZipFile(f"{d}/model.3mf", "w") as z:
    z.writestr("[Content_Types].xml", '<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/><Default Extension="png" ContentType="image/png"/></Types>')
    z.writestr("_rels/.rels", '<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="r0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/><Relationship Target="/Metadata/thumbnail.png" Id="r1" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail"/></Relationships>')
    z.writestr("3D/3dmodel.model", model)
    z.writestr("Metadata/thumbnail.png", png(256, 256))
for i, n in enumerate(["a.txt", "b.bin", "c.dat"]):
    open(f"{d}/folder/{n}", "wb").write(b"x" * (1000 * (i + 1)))
open(f"{d}/folder/sub/inner.txt", "w").write("inner\n")
open(f"{d}/broken.zip", "wb").write(b"PK\x03\x04" + b"\xff" * 200)
open(f"{d}/gone.txt", "w").write("about to be deleted\n")
open(f"{d}/cloud.txt", "w").write("pretend this lives only in iCloud\n")
os.symlink(f"{d}/cloud.txt", f"{d}/cloudlink.txt")
os.symlink(f"{d}/folder", f"{d}/linkfolder")
os.mkfifo(f"{d}/pipe")
open(f"{d}/letter.rtf", "w").write("{\\rtf1\\ansi Hello {\\b bold}}")
os.symlink(f"{d}/pipe", f"{d}/pipelink")
long = ("Ünïcödé-名前-" * 30)[:246] + ".txt"
open(f"{d}/{long}", "w").write("long name\n")
open(f"{d}/longname.txt", "w").write(long)
# One 6000x4000 JPEG (via BMP + sips), copied 40 times.
w, h = 6000, 4000
row = bytes(((x * 3) % 256 for x in range(w * 3)))
pad = (4 - (w * 3) % 4) % 4
with open(f"{d}/big.bmp", "wb") as f:
    size = 54 + (w * 3 + pad) * h
    f.write(b"BM" + struct.pack("<IHHI", size, 0, 0, 54))
    f.write(struct.pack("<IiiHHIIiiII", 40, w, h, 1, 24, 0, 0, 2835, 2835, 0, 0))
    line = row + b"\x00" * pad
    for y in range(h):
        f.write(line)
PY
sips -s format jpeg -s formatOptions 70 $D/big.bmp --out $D/jpegs/j00.jpg >/dev/null 2>&1
rm -f $D/big.bmp
for i in {1..39}; do cp $D/jpegs/j00.jpg $D/jpegs/j$(printf %02d $i).jpg; done
LONG=$(cat $D/longname.txt); rm -f $D/longname.txt
# Word and PowerPoint fixtures (generated, see crates/preview/tests/data/make_fixtures.py).
cp crates/preview/tests/data/sample.docx crates/preview/tests/data/sample.pptx $D/
cp $D/sample.docx $D/cloud.docx
JPEGS=$(cd $D/jpegs && ls *.jpg | sort | paste -sd'|' -)

# ---- driver script ----
cat > $WORK/script.txt <<EOF
wait 1200
go $D/jpegs
wait 800
view list
previewpane on
wait 800
mark idle-pane
previewpane off
wait 800
mark idle-nopane
previewpane on
wait 800
previewstate reset
selectseq 20 $JPEGS
wait 1000
previewstate rapid
mark rapid
select
wait 1500
mark deselected
go $D
wait 800
preview $D/notes.md
preview $D/model.3mf
preview $D/sample.docx
preview $D/sample.pptx
preview $D/cloud.docx
preview $D/folder
preview $D/linkfolder
preview $D/letter.rtf
preview $D/pipe
preview $D/pipelink
preview $D/cloudlink.txt
select cloud.txt
wait 600
previewstate dataless-before
previewdownload
wait 1500
previewstate dataless-after
preview $D/$LONG
previewlayout
preview $D/gone.txt
mark shown-gone
wait 1500
reshow
wait 600
previewstate gone
go $D/folder
wait 800
previewstate gone-then-go
go $D
wait 800
preview $D/notes.md
previewbutton open
previewbutton view
previewstate buttons
preview $D/broken.zip
view gallery
wait 600
select notes.md
wait 1200
previewstate gallery-md
select broken.zip
wait 2500
previewstate gallery-broken
mark gallery-on
view list
wait 1500
mark gallery-left
previewstate gallery-left
go $D/folder
wait 800
view gallery
go $D
wait 1000
go $D/folder
wait 1000
previewstate gallery-by-folder
view list
go $D
wait 800
previewpane off
wait 1000
previewstate off
mark off
previewpane on
select notes.md
wait 600
previewwidth 340
wait 300
newwindow $D
wait 1500
select notes.md
wait 800
previewstate newwindow
viewer $D/model.3mf
viewerwaitclosed
quit
EOF
# The viewer (a background child process) shows the 3MF's facts in its subtitle, then closes.
printf 'viewerwait\nviewerdump facts-3mf\nviewerclose\n' > $WORK/viewer.txt

# Background runs keep their settings in a separate defaults suite (never the owner's
# com.ferrite.Ferrite domain); this script uses its own suite and deletes it afterwards.
SUITE=com.ferrite.Ferrite.test-previewpane
defaults delete $SUITE >/dev/null 2>&1
trap 'defaults delete $SUITE >/dev/null 2>&1; rm -rf "$WORK"' EXIT

# ---- run in the background (as scripts/bgtest.sh does), deleting gone.txt on cue ----
OUT=$WORK/out.jsonl
VOUT=$WORK/viewer.out
: > $OUT
: > $VOUT
FERRITE_VIEWER_TEST_SCRIPT=$WORK/viewer.txt FERRITE_VIEWER_TEST_OUT=$VOUT \
FERRITE_BACKGROUND=1 FERRITE_TEST_SCRIPT=$WORK/script.txt FERRITE_TEST_OUT=$OUT \
  FERRITE_INDEX_DIR=$WORK/index FERRITE_INDEX_ROOTS=$WORK FERRITE_DEFAULTS_SUITE=$SUITE \
  FERRITE_TEST_DATALESS=$D/cloud.txt:$D/cloud.docx "$APP" >/dev/null 2>&1 &
PID=$!
for _ in {1..1200}; do
  kill -0 $PID 2>/dev/null || break
  [[ -f $D/gone.txt ]] && grep -q '"label":"shown-gone"' $OUT && rm -f $D/gone.txt
  sleep 0.1
done
kill $PID 2>/dev/null && echo '{"label":"TIMEOUT"}' >> $OUT
[[ -n ${KEEP_OUT:-} ]] && cp $OUT $KEEP_OUT

# ---- checks ----
python3 - $OUT "$LONG" $VOUT <<'PY'
import json, sys
lines = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
long = sys.argv[2]
vlines = [json.loads(l) for l in open(sys.argv[3]) if l.strip()]
by = {}
for l in lines:
    by.setdefault(l["label"], l)
fails = 0
def check(name, ok, detail=""):
    global fails
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""))
    fails += 0 if ok else 1
def get(label):
    return by.get(label, {})
def facts(l):
    return dict((k, v) for k, v in l.get("facts", []))
def mb(label):
    return get(label).get("footprint_mb", -1)

check("no timeout", "TIMEOUT" not in by)
check("no unknown commands", not any(l["label"].startswith("unknown command") for l in lines),
      "; ".join(l["label"] for l in lines if l["label"].startswith("unknown")))
idle, nopane = mb("idle-pane"), mb("idle-nopane")
check("idle with pane = idle without pane (±3 MB)", idle > 0 and abs(idle - nopane) <= 3,
      f"{idle:.1f} vs {nopane:.1f} MB")
r = get("previewstate rapid")
check("rapid-select: only the last file's render delivered",
      [p.rsplit("/", 1)[-1] for p in r.get("delivered", [])] == ["j39.jpg"],
      f"delivered={r.get('delivered')} started={r.get('started')}")
check("rapid-select: ≤ idle-with-pane + 30 MB", 0 < mb("rapid") <= idle + 30,
      f"{mb('rapid'):.1f} vs idle {idle:.1f} MB")
check("deselected: back to idle (+10 MB)", 0 < mb("deselected") <= idle + 10,
      f"{mb('deselected'):.1f} vs idle {idle:.1f} MB")
md = get("preview notes.md")
check(".md → renderer markdown", md.get("renderer") == "markdown", md.get("renderer", ""))
check(".md facts include Size", "Size" in facts(md), str(md.get("facts")))
m3 = get("preview model.3mf")
check(".3mf with thumbnail → renderer scene", m3.get("renderer") == "scene", m3.get("renderer", ""))
check(".3mf render < 150 ms", 0 <= m3.get("render_ms", 1e9) < 150, f"{m3.get('render_ms')} ms")
for name, n in [("sample.docx", None), ("sample.pptx", "5")]:
    o = get(f"preview {name}")
    check(f"{name}: page 1 drawn by the Office renderer (not Quick Look)",
          o.get("renderer") == "office" and o.get("has_content") is True and o.get("message") is None,
          f"renderer={o.get('renderer')!r} message={o.get('message')!r} {o.get('render_ms')} ms")
    check(f"{name}: page 1 in < 400 ms", 0 <= o.get("render_ms", 1e9) < 400, f"{o.get('render_ms')} ms")
    if n:
        check(f"{name}: facts include Slides", facts(o).get("Slides") == n, str(o.get("facts")))
cd = get("preview cloud.docx")
check("cloud-only .docx: icon only, never read",
      cd.get("started") == 0 and not any(p.endswith("/cloud.docx") for p in cd.get("reads", [])),
      f"started={cd.get('started')} reads={[p for p in cd.get('reads', []) if 'cloud' in p]}")
fo = get("preview folder")
check("selected folder → pane stays closed (files only), no folder preview",
      "Items" not in facts(fo) and fo.get("hidden", True) is not False, str(fo))
b, a = get("previewstate dataless-before"), get("previewstate dataless-after")
check("dataless: no render before Download and Preview",
      b.get("started") == 0 and b.get("renderer") == "" and "Download and Preview" in b.get("buttons", []),
      f"started={b.get('started')} renderer={b.get('renderer')!r} buttons={b.get('buttons')}")
check("dataless: never read before Download and Preview (detect never opened it)",
      not any(p.endswith(("/cloud.txt", "/cloudlink.txt")) for p in b.get("reads", [])),
      str([p for p in b.get("reads", []) if "cloud" in p]))
cl = get("preview cloudlink.txt")
check("symlink to a cloud-only file: icon only, never read",
      cl.get("started") == 0 and "Download and Preview" in cl.get("buttons", [])
      and not any("cloud" in p for p in cl.get("reads", [])),
      f"started={cl.get('started')} buttons={cl.get('buttons')} reads={[p for p in cl.get('reads', []) if 'cloud' in p]}")
check(".3mf with thumbnail: pane facts include Size (mm) and Triangles",
      facts(m3).get("Size (mm)") == "10.0 × 10.0 × 10.0" and facts(m3).get("Triangles") == "4",
      str(m3.get("facts")))
# (An earlier step opened notes.md in a viewer too; each viewer process runs the script.)
vf = next((l for l in vlines if l.get("label") == "facts-3mf" and l.get("file", "").endswith("/model.3mf")), {})
check("viewer subtitle shows the 3MF facts (size in mm)",
      "Size (mm) 10.0 × 10.0 × 10.0" in vf.get("subtitle", "") and "Triangles 4" in vf.get("subtitle", ""),
      f"{vf.get('subtitle')!r}; dumps: {[(l.get('file', '').rsplit('/', 1)[-1], l.get('subtitle')) for l in vlines if l.get('label') == 'facts-3mf']}")
rt = get("preview letter.rtf")
check(".rtf → Quick Look, not the text renderer", rt.get("renderer") == "quicklook", repr(rt.get("renderer")))
lf = get("preview linkfolder")
check("symlink to a folder → treated as a folder: pane stays closed",
      "Items" not in facts(lf) and lf.get("hidden", True) is not False, str(lf))
for name in ["pipe", "pipelink"]:
    pp = get(f"preview {name}")
    check(f"{name}: FIFO never opened → Can't preview this file",
          pp.get("message") == "Can't preview this file" and pp.get("started") == 0
          and not any(p.endswith("/" + name) for p in pp.get("reads", [])),
          f"message={pp.get('message')!r} started={pp.get('started')}")
check("dataless: renders after Download and Preview", a.get("started", 0) >= 1 and a.get("renderer") == "text",
      f"started={a.get('started')} renderer={a.get('renderer')!r}")
lay = get("previewlayout")
labels = lay.get("labels", [])
bad = [x for x in labels if not (x["inside"] and x["single_line"] and x["truncates"])]
check("long name: every label inside the pane, single-line, truncating", labels and not bad,
      f"{len(labels)} labels, bad: {bad[:3]}")
check("long name shown as title", any(x["text"] == long for x in labels))
g = get("previewstate gone")
check("deleted while shown → No longer available", g.get("message") == "No longer available",
      repr(g.get("message")))
bt = get("previewstate buttons")
check("Open with button opens the file", any(p.endswith("notes.md") for p in bt.get("opened", [])),
      str(bt.get("opened")))
check("View in Ferrite Viewer calls on_view", any(p.endswith("notes.md") for p in bt.get("viewed", [])),
      str(bt.get("viewed")))
check("Open with names the default app", any(t.startswith("Open with ") and t != "Open with " for t in bt.get("buttons", [])),
      str(bt.get("buttons")))
bz = get("preview broken.zip")
check("pane: malformed file → Can't preview this file", bz.get("message") == "Can't preview this file",
      f"renderer={bz.get('renderer')!r} message={bz.get('message')!r}")
gm, gb = get("previewstate gallery-md"), get("previewstate gallery-broken")
check("gallery: pane hidden, gallery renders with the pane's renderers",
      gm.get("hidden") is True and gm.get("gallery_renderer") == "markdown",
      f"hidden={gm.get('hidden')} gallery_renderer={gm.get('gallery_renderer')!r}")
check("gallery: malformed file falls back to Quick Look", gb.get("gallery_renderer") == "quicklook",
      repr(gb.get("gallery_renderer")))
gf = get("previewstate gallery-by-folder")
check("folder remembered as gallery → pane collapsed on navigating there", gf.get("hidden") is True,
      f"hidden={gf.get('hidden')}")
# The pane stays collapsed until something is selected, then opens at 300 pt.
check("pane collapsed while nothing is selected", get("previewstate reset").get("width", -1) == 0,
      str(get("previewstate reset").get("width")))
check("pane opens at 300 pt", abs(get("previewstate rapid").get("width", 0) - 300) <= 1,
      str(get("previewstate rapid").get("width")))
gg = get("previewstate gone-then-go")
check("deleted, then browsing elsewhere → message cleared", gg.get("message") is None,
      repr(gg.get("message")))
gl = get("previewstate gallery-left")
check("leaving the gallery releases its preview", gl.get("gallery_renderer") == "",
      f"gallery_renderer={gl.get('gallery_renderer')!r}; memory {mb('gallery-on'):.1f} → {mb('gallery-left'):.1f} MB")
nw = get("previewstate newwindow")
check("new window opens the pane at the last width", abs(nw.get("width", 0) - 340) <= 1,
      str(nw.get("width")))
off = get("previewstate off")
check("pane off → hidden, content released", off.get("hidden") is True and off.get("has_content") is False,
      f"hidden={off.get('hidden')} has_content={off.get('has_content')}")
# +34 MB: drawing Word and PowerPoint pages (pane and gallery) loads their fonts, TextKit and
# CoreText caches once, about 4-6 MB (crates/preview_ui/tests/pages.rs `memory`: flat over 20
# rounds, so not a leak).
check("pane off → memory ≤ idle-with-pane + 34 MB", 0 < mb("off") <= idle + 34,
      f"{mb('off'):.1f} vs idle {idle:.1f} MB")
print(f"memory (MB): idle-pane {idle:.1f}, idle-nopane {nopane:.1f}, rapid {mb('rapid'):.1f}, "
      f"deselected {mb('deselected'):.1f}, gallery-on {mb('gallery-on'):.1f}, "
      f"gallery-left {mb('gallery-left'):.1f}, off {mb('off'):.1f}")
sys.exit(1 if fails else 0)
PY
