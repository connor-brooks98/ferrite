#!/bin/zsh
# The benchmark fixture set (bench section 5 and scripts/viewer_mem.sh), generated into a folder:
#   source scripts/fixtures.sh; make_fixtures DIR
# 12 MP HEIC and 48 MP JPEG (sips), 56-page PDF, 100 KB md, 1 MB rs, 10k-row CSV, 3MF with and
# without a thumbnail, 1M-triangle binary STL, docx (textutil), 50 MB txt, and anchor.txt.
make_fixtures() {
  local FX=$1
python3 -I - $FX <<'PY2'
import os, struct, sys, zipfile, zlib

out = sys.argv[1]
os.makedirs(out, exist_ok=True)
P = lambda n: os.path.join(out, n)


def png(path, w, h):
    # Smooth gradient plus mild noise, shifted per row: compresses like a photo, not like a flat fill.
    base = bytearray()
    noise = os.urandom(w * 3)
    for x in range(w):
        v = (x * 255) // max(w - 1, 1)
        base += bytes(((v + noise[3 * x] % 24) & 255, (255 - v + noise[3 * x + 1] % 24) & 255, (v // 2 + 64 + noise[3 * x + 2] % 24) & 255))
    raw = bytearray()
    for y in range(h):
        k = (y * 7 % w) * 3
        raw += b"\0" + base[k:] + base[:k]
    def chunk(t, d):
        c = struct.pack(">I", len(d)) + t + d
        return c + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    data += chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")
    open(path, "wb").write(data)


def pdf(path, pages):
    objs = [None, b"<< /Type /Catalog /Pages 2 0 R >>", None, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    kids = []
    for i in range(pages):
        lines = "".join(f"BT /F1 11 Tf 56 {760 - 14 * j} Td (Page {i + 1}, line {j + 1}: The quick brown fox jumps over the lazy dog.) Tj ET\n" for j in range(48))
        stream = lines.encode()
        objs.append(b"<< /Length %d >>\nstream\n" % len(stream) + stream + b"endstream")
        content = len(objs) - 1
        objs.append(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents %d 0 R >>" % content)
        kids.append(len(objs) - 1)
    objs[2] = b"<< /Type /Pages /Count %d /Kids [%s] >>" % (pages, b" ".join(b"%d 0 R" % k for k in kids))
    body, offs = bytearray(b"%PDF-1.4\n"), []
    for n, o in enumerate(objs[1:], 1):
        offs.append(len(body))
        body += b"%d 0 obj\n" % n + o + b"\nendobj\n"
    x = len(body)
    body += b"xref\n0 %d\n0000000000 65535 f \n" % len(objs)
    body += b"".join(b"%010d 00000 n \n" % o for o in offs)
    body += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objs), x)
    open(path, "wb").write(body)


def stl(path, tris):
    # A tiled height field so it looks like a part, written in 1 MB blocks.
    with open(path, "wb") as f:
        f.write(b"ferrite bench".ljust(80, b" ") + struct.pack("<I", tris))
        side = int((tris // 2) ** 0.5)
        rec = struct.Struct("<12fH")
        buf = bytearray()
        n = 0
        for i in range(side + 1):
            for j in range(side):
                if n >= tris:
                    break
                x, y = float(i), float(j)
                z = ((i * 31 + j * 17) % 13) * 0.1
                for tri in (((x, y, z), (x + 1, y, z), (x, y + 1, z)), ((x + 1, y, z), (x + 1, y + 1, z), (x, y + 1, z))):
                    if n >= tris:
                        break
                    buf += rec.pack(0, 0, 1, *tri[0], *tri[1], *tri[2], 0)
                    n += 1
                if len(buf) > 1 << 20:
                    f.write(buf)
                    buf = bytearray()
        f.write(buf)


def threemf(path, thumb_png):
    verts, tris = [], []
    n = 60  # 60x60 grid → 7,200 triangles
    for i in range(n + 1):
        for j in range(n + 1):
            verts.append(f'<vertex x="{i}" y="{j}" z="{(i * j) % 7 * 0.3:.1f}"/>')
    for i in range(n):
        for j in range(n):
            a, b, c, d = i * (n + 1) + j, (i + 1) * (n + 1) + j, i * (n + 1) + j + 1, (i + 1) * (n + 1) + j + 1
            tris.append(f'<triangle v1="{a}" v2="{b}" v3="{c}"/><triangle v1="{b}" v2="{d}" v3="{c}"/>')
    model = ('<?xml version="1.0" encoding="UTF-8"?><model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">'
             '<resources><object id="1" type="model"><mesh><vertices>' + "".join(verts) + "</vertices><triangles>" + "".join(tris)
             + '</triangles></mesh></object></resources><build><item objectid="1"/></build></model>')
    rels = '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>'
    if thumb_png:
        rels += '<Relationship Target="/Metadata/thumbnail.png" Id="rel1" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail"/>'
    rels += "</Relationships>"
    ct = ('<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
          '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
          '<Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/>'
          '<Default Extension="png" ContentType="image/png"/></Types>')
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", ct)
        z.writestr("_rels/.rels", rels)
        z.writestr("3D/3dmodel.model", model)
        if thumb_png:
            z.write(thumb_png, "Metadata/thumbnail.png")


png(P("photo48.png"), 8000, 6000)
png(P("thumb.png"), 512, 512)
pdf(P("doc56.pdf"), 56)
para = "Ferrite previews files without opening them. " * 4
md = "# Bench notes\n\n" + "".join(f"## Section {i}\n\n{para}\n\n- item one\n- item **two**\n- `code`\n\n```rust\nfn f{i}() -> u32 {{ {i} }}\n```\n\n" for i in range(400))
open(P("notes100k.md"), "w").write(md[:100 * 1024])
src = "".join(f"/// Doc for item {i}.\npub fn item_{i}(x: u64) -> u64 {{\n    let y = x.wrapping_mul({i}) ^ 0x5bd1e995;\n    if y % 3 == 0 {{ y / 3 }} else {{ y + {i} }}\n}}\n\n" for i in range(20000))
open(P("code1m.rs"), "w").write(src[:1024 * 1024])
with open(P("rows10k.csv"), "w") as f:
    f.write("id,name,city,amount,date\n")
    for i in range(10000):
        f.write(f"{i},Name {i},City {i % 97},{i * 3.17:.2f},2026-{i % 12 + 1:02d}-{i % 28 + 1:02d}\n")
threemf(P("part-thumb.3mf"), P("thumb.png"))
threemf(P("part-nothumb.3mf"), None)
stl(P("mesh1m.stl"), 1_000_000)
html = "<html><body><h1>Bench report</h1>" + "".join(f"<h2>Part {i}</h2><p>{para * 3}</p><ul><li>one</li><li>two</li></ul>" for i in range(60)) + "</body></html>"
open(P("report.html"), "w").write(html)
line = "2026-12-02 10:00:00 INFO ferrite bench line with some text in it to fill the file\n"
with open(P("big50m.txt"), "w") as f:
    f.write(line * (50_000_000 // len(line)))
os.remove(P("thumb.png"))
PY2
print anchor > $FX/anchor.txt
( cd $FX && sips -s format jpeg -s formatOptions 85 photo48.png --out photo48.jpg >/dev/null \
  && sips -s format heic -z 3000 4000 photo48.png --out photo12.heic >/dev/null \
  && textutil -convert docx report.html -output report.docx && rm -f photo48.png report.html )
}

# A copy of JPEG SRC tagged EXIF orientation 6 ("turn 90° clockwise to show"), as most phone
# photos taken upright are: any Exif segment is replaced by one holding only that tag.
make_rotated() {
python3 -I - $1 $2 <<'PY'
import struct, sys
src = open(sys.argv[1], "rb").read()
assert src[:2] == b"\xff\xd8"
segs, i = [], 2
while src[i] == 0xFF and src[i + 1] != 0xDA:
    n = struct.unpack(">H", src[i + 2:i + 4])[0]
    segs.append(src[i:i + 2 + n])
    i += 2 + n
segs = [s for s in segs if not (s[1] == 0xE1 and s[4:10] == b"Exif\0\0")]
tiff = b"II*\0" + struct.pack("<I", 8) + struct.pack("<H", 1)
tiff += struct.pack("<HHIHH", 0x0112, 3, 1, 6, 0) + struct.pack("<I", 0)
body = b"Exif\0\0" + tiff
app1 = b"\xff\xe1" + struct.pack(">H", len(body) + 2) + body
segs.insert(1 if segs and segs[0][1] == 0xE0 else 0, app1)
open(sys.argv[2], "wb").write(b"\xff\xd8" + b"".join(segs) + src[i:])
PY
}
