# Regenerates the paged-view fixtures (no real documents): sample.docx (Word-style styles,
# numbering, a table, an inline image, header/footer with a PAGE field, A4) and sample.pptx
# (python-pptx's default template: master, layouts, theme; title, bullets, picture, shapes, a
# styled text box and a table). Run from this folder: python3 make_fixtures.py
import io, struct, sys, zipfile, zlib

def png(w, h):
    raw = b"".join(b"\0" + b"".join(bytes(((x * 255) // w, (y * 255) // h, 160)) for x in range(w)) for y in range(h))
    ch = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xffffffff)
    return b"\x89PNG\r\n\x1a\n" + ch(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + ch(b"IDAT", zlib.compress(raw)) + ch(b"IEND", b"")

W = ('xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" '
     'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" '
     'xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" '
     'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
     'xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"')
LOREM = ("The quick brown fox jumps over the lazy dog while the committee reviews the quarterly "
         "figures and drafts a careful reply to every open question raised at the last meeting. ")

def p(text, style=None, num=None, bold=False, jc=None):
    ppr = ""
    if style: ppr += f'<w:pStyle w:val="{style}"/>'
    if num is not None: ppr += f'<w:numPr><w:ilvl w:val="0"/><w:numId w:val="{num}"/></w:numPr>'
    if jc: ppr += f'<w:jc w:val="{jc}"/>'
    rpr = "<w:rPr><w:b/></w:rPr>" if bold else ""
    return f'<w:p><w:pPr>{ppr}</w:pPr><w:r>{rpr}<w:t xml:space="preserve">{text}</w:t></w:r></w:p>'

def table(rows, cols):
    def tc(t, b):
        shd = '<w:shd w:val="clear" w:fill="D9E2F3"/>' if b else ""
        return f'<w:tc><w:tcPr><w:tcW w:w="{9000 // cols}" w:type="dxa"/>{shd}</w:tcPr>{p(t, bold=b)}</w:tc>'
    borders = "".join(f'<w:{e} w:val="single" w:sz="4" w:color="000000"/>' for e in ("top", "left", "bottom", "right", "insideH", "insideV"))
    s = (f'<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="9000" w:type="dxa"/><w:tblBorders>{borders}</w:tblBorders></w:tblPr>'
         '<w:tblGrid>' + f'<w:gridCol w:w="{9000 // cols}"/>' * cols + '</w:tblGrid>')
    for r in range(rows):
        s += "<w:tr>" + "".join(tc(f"Row {r} col {c}" if r else f"Header {c}", r == 0) for c in range(cols)) + "</w:tr>"
    return s + "</w:tbl>"

IMG = ('<w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:drawing><wp:inline><wp:extent cx="3657600" cy="2057400"/>'
       '<wp:docPr id="1" name="Picture 1"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">'
       '<pic:pic><pic:nvPicPr><pic:cNvPr id="1" name="img.png"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="rIdImg"/>'
       '<a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="3657600" cy="2057400"/></a:xfrm>'
       '<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>')

def docx(out, sections):
    body = p("Ferrite Sample Report", "Title")
    for i in range(sections):
        body += p(f"Section {i + 1}: Findings", "Heading1")
        body += p(LOREM * 3)
        body += p(f"Subsection {i + 1}.1", "Heading2")
        body += p(LOREM * 2)
        for k in range(3): body += p(f"Bulleted point {k + 1} of section {i + 1}", "ListParagraph", num=1)
        for k in range(2): body += p(f"Numbered step {k + 1}", "ListParagraph", num=2)
        if i % 3 == 0: body += table(5, 4)
        if i % 4 == 1: body += IMG
        body += p(LOREM * 2)
    body += '<w:p><w:r><w:br w:type="page"/></w:r><w:r><w:t>Appendix after a page break</w:t></w:r></w:p>'
    sect = ('<w:sectPr><w:headerReference w:type="default" r:id="rIdH"/><w:footerReference w:type="default" r:id="rIdF"/>'
            '<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="708" w:footer="708" w:gutter="0"/></w:sectPr>')
    doc = f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document {W}><w:body>{body}{sect}</w:body></w:document>'
    styles = f'''<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:styles {W}><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after="160" w:line="259" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults>
<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
<w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/><w:basedOn w:val="Normal"/><w:rPr><w:sz w:val="56"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:spacing w:before="240"/><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:color w:val="2F5496"/><w:sz w:val="32"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="1"/></w:pPr><w:rPr><w:color w:val="2F5496"/><w:sz w:val="26"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="ListParagraph"><w:name w:val="List Paragraph"/><w:basedOn w:val="Normal"/><w:pPr><w:ind w:left="720"/></w:pPr></w:style>
<w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/></w:style></w:styles>'''
    numbering = f'''<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:numbering {W}>
<w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="&#8226;"/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl></w:abstractNum>
<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl></w:abstractNum>
<w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num><w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num></w:numbering>'''
    hdr = f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr {W}>{p("Ferrite sample header", jc="right")}</w:hdr>'
    ftr = (f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:ftr {W}><w:p><w:pPr><w:jc w:val="center"/></w:pPr>'
           '<w:r><w:t xml:space="preserve">Page </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText>PAGE</w:instrText></w:r>'
           '<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p></w:ftr>')
    ct = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
          '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>'
          '<Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
          '<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>'
          '<Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/>'
          '<Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>'
          '<Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/></Types>')
    rels = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>')
    R = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/"
    drels = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
             f'<Relationship Id="rIdS" Type="{R}styles" Target="styles.xml"/><Relationship Id="rIdN" Type="{R}numbering" Target="numbering.xml"/>'
             f'<Relationship Id="rIdH" Type="{R}header" Target="header1.xml"/><Relationship Id="rIdF" Type="{R}footer" Target="footer1.xml"/>'
             f'<Relationship Id="rIdImg" Type="{R}image" Target="media/image1.png"/></Relationships>')
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", ct); z.writestr("_rels/.rels", rels)
        z.writestr("word/document.xml", doc); z.writestr("word/_rels/document.xml.rels", drels)
        z.writestr("word/styles.xml", styles); z.writestr("word/numbering.xml", numbering)
        z.writestr("word/header1.xml", hdr); z.writestr("word/footer1.xml", ftr)
        z.writestr("word/media/image1.png", png(48, 27))

def pptx(out, n):
    from pptx import Presentation
    from pptx.util import Inches, Pt
    from pptx.dml.color import RGBColor
    from pptx.enum.shapes import MSO_SHAPE
    img = png(64, 36)
    prs = Presentation(); prs.slide_width = Inches(13.333); prs.slide_height = Inches(7.5)
    s = prs.slides.add_slide(prs.slide_layouts[0])
    s.shapes.title.text = "Ferrite Sample Deck"; s.placeholders[1].text = "Generated test presentation"
    for i in range(1, n):
        k = i % 4
        if k == 1:
            s = prs.slides.add_slide(prs.slide_layouts[1]); s.shapes.title.text = f"Slide {i + 1}: Bullets"
            tf = s.placeholders[1].text_frame; tf.text = "First level point with some words"
            for j in range(4):
                para = tf.add_paragraph(); para.text = f"Point {j + 2}"; para.level = j % 2
        elif k == 2:
            s = prs.slides.add_slide(prs.slide_layouts[5]); s.shapes.title.text = f"Slide {i + 1}: Picture and shapes"
            s.shapes.add_picture(io.BytesIO(img), Inches(0.7), Inches(1.8), width=Inches(6))
            r = s.shapes.add_shape(MSO_SHAPE.RECTANGLE, Inches(7.3), Inches(1.8), Inches(5), Inches(1.5))
            r.fill.solid(); r.fill.fore_color.rgb = RGBColor(0x2F, 0x54, 0x96); r.text_frame.text = "Solid fill box"
            o = s.shapes.add_shape(MSO_SHAPE.OVAL, Inches(7.3), Inches(3.8), Inches(2.5), Inches(2)); o.fill.solid(); o.fill.fore_color.rgb = RGBColor(0xE0, 0x7A, 0x1F)
            rr = s.shapes.add_shape(MSO_SHAPE.ROUNDED_RECTANGLE, Inches(10.2), Inches(3.8), Inches(2.5), Inches(2)); rr.text_frame.text = "Rounded"
        elif k == 3:
            s = prs.slides.add_slide(prs.slide_layouts[6])
            tb = s.shapes.add_textbox(Inches(1), Inches(1), Inches(11), Inches(2)); tf = tb.text_frame; tf.word_wrap = True
            para = tf.paragraphs[0]; r = para.add_run(); r.text = "Big bold red "; r.font.size = Pt(40); r.font.bold = True; r.font.color.rgb = RGBColor(0xC0, 0, 0)
            r = para.add_run(); r.text = "and italic grey"; r.font.size = Pt(40); r.font.italic = True; r.font.color.rgb = RGBColor(0x60, 0x60, 0x60)
            t = s.shapes.add_table(4, 3, Inches(1), Inches(3.5), Inches(11), Inches(2.5)).table
            for a in range(4):
                for b in range(3): t.cell(a, b).text = f"R{a}C{b}"
        else:
            s = prs.slides.add_slide(prs.slide_layouts[3]); s.shapes.title.text = f"Slide {i + 1}: Two content"
            s.placeholders[1].text = "Left column text"; s.placeholders[2].text = "Right column text"
    prs.save(out)

docx("sample.docx", 5)
pptx("sample.pptx", 5)
