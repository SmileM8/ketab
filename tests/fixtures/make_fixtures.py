#!/usr/bin/env python3
"""Generate Ketab's tiny, original test fixtures.

Everything here is authored by the project (simple geometry, neutral prose and
placeholder metadata), so the repository needs no books, scans or third-party
documents to run its tests.

Usage:  python tests/fixtures/make_fixtures.py
Requires Pillow only for drawing the synthetic cover artwork.
"""
from __future__ import annotations

import io
import zipfile
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent


# ---------------------------------------------------------------------------
# Plain two-page PDF (portrait, then landscape)
# ---------------------------------------------------------------------------

def _pdf_stream(text: str) -> bytes:
    escaped = text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
    return f"BT /F1 24 Tf 72 760 Td ({escaped}) Tj ET\n".encode("ascii")


def make_pdf(path: Path) -> None:
    page1 = _pdf_stream("Ketab test fixture - page one")
    page2 = _pdf_stream("Ketab test fixture - page two")
    objs: list[bytes] = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 7 0 R >> >> /Contents 4 0 R >>",
        b"<< /Length %d >>\nstream\n" % len(page1) + page1 + b"endstream",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>",
        b"<< /Length %d >>\nstream\n" % len(page2) + page2 + b"endstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Title (Ketab Test Fixture) /Author (SmileM8) /Creator (make_fixtures.py) >>",
    ]
    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = [0]
    for i, body in enumerate(objs, start=1):
        offsets.append(len(out))
        out += f"{i} 0 obj\n".encode("ascii") + body + b"\nendobj\n"
    xref = len(out)
    out += f"xref\n0 {len(objs) + 1}\n".encode("ascii")
    out += b"0000000000 65535 f \n"
    for off in offsets[1:]:
        out += f"{off:010d} 00000 n \n".encode("ascii")
    out += (
        f"trailer\n<< /Size {len(objs) + 1} /Root 1 0 R /Info 8 0 R >>\n"
        f"startxref\n{xref}\n%%EOF\n"
    ).encode("ascii")
    path.write_bytes(out)


# ---------------------------------------------------------------------------
# Synthetic EPUB: cover + seven short chapters of neutral prose
# ---------------------------------------------------------------------------

def _cover_png() -> bytes:
    w, h = 600, 800
    img = Image.new("RGB", (w, h), (18, 34, 58))
    d = ImageDraw.Draw(img)
    # Simple geometric cover: night field, concentric rings, amber lantern.
    for y in range(h):
        t = y / (h - 1)
        d.line([(0, y), (w, y)], fill=(int(18 + 22 * t), int(34 + 52 * t), int(58 + 60 * t)))
    for r, colour in [(230, (28, 66, 92)), (170, (35, 86, 108)), (110, (52, 112, 124))]:
        d.ellipse((w // 2 - r, 320 - r, w // 2 + r, 320 + r), fill=colour)
    d.polygon([(300, 214), (352, 320), (300, 426), (248, 320)], fill=(240, 174, 62))
    d.polygon([(300, 258), (326, 320), (300, 382), (274, 320)], fill=(255, 222, 138))
    d.rectangle((258, 462, 342, 480), fill=(240, 174, 62))
    d.rectangle((282, 492, 318, 500), fill=(240, 174, 62))
    # A few stars for a recognisable, original mark.
    for x, y in [(86, 94), (506, 122), (104, 620), (492, 676), (438, 76), (164, 168)]:
        d.ellipse((x - 3, y - 3, x + 3, y + 3), fill=(235, 240, 230))
    buf = io.BytesIO()
    img.save(buf, format="PNG", optimize=True)
    return buf.getvalue()


_SENTENCES = [
    "At dawn the amber lantern flickered above the quiet harbor while fishing boats drifted toward the open water.",
    "The keeper of the atlas unlocked a cedar cabinet and spread a fresh sheet of pale linen across the broad oak table.",
    "Along the eastern ridge, slender pines whispered in the wind and a narrow trail curled around the mossy stones.",
    "Travelers who stopped at the stone bridge exchanged stories of faraway valleys, patient mules and unexpected rain.",
    "In the afternoon a silver haze softened the hills, and the village clock counted each hour with a steady, friendly bell.",
    "A small amber light glowed inside the workshop window long after the rest of the street had fallen silent.",
    "Children carried folded paper maps to the meadow, marking every spring, orchard and winding footpath they discovered.",
    "When evening arrived, the keeper wrote a careful note in the margin and closed the atlas with a satisfied smile.",
]


def make_epub(path: Path) -> None:
    chapter_names = [f"chapter{i:02d}.xhtml" for i in range(1, 8)]
    nav_items = "\n".join(
        f'      <li><a href="text/{name}">Chapter {i}</a></li>'
        for i, name in enumerate(chapter_names, start=1)
    )
    opf_items = "\n".join(
        f'    <item id="ch{i}" href="text/{name}" media-type="application/xhtml+xml"/>'
        for i, name in enumerate(chapter_names, start=1)
    )
    spine_items = "\n".join(f'    <itemref idref="ch{i}"/>' for i in range(1, 8))
    opf = f'''<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="book-id">urn:uuid:4b1d6a9a-3b6e-4e0c-9f6e-6b1d2f0a7c11</dc:identifier>
    <dc:title>The Lantern Atlas</dc:title>
    <dc:creator>SmileM8</dc:creator>
    <dc:language>en</dc:language>
    <dc:publisher>Ketab Test Fixtures</dc:publisher>
    <meta property="dcterms:modified">2026-01-01T00:00:00Z</meta>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="cover" href="text/cover.xhtml" media-type="application/xhtml+xml"/>
    <item id="cover-image" href="images/cover.png" media-type="image/png" properties="cover-image"/>
{opf_items}
  </manifest>
  <spine>
    <itemref idref="cover"/>
{spine_items}
  </spine>
</package>
'''
    nav = f'''<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head><title>Contents</title></head>
<body>
  <nav epub:type="toc" id="toc">
    <h1>Contents</h1>
    <ol>
{nav_items}
    </ol>
  </nav>
</body>
</html>
'''
    cover = '''<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:svg="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
<body style="margin:0; text-align:center;">
  <svg:svg viewBox="0 0 600 800" width="600" height="800">
    <svg:image xlink:href="../images/cover.png" width="600" height="800"/>
  </svg:svg>
</body>
</html>
'''
    entries: list[tuple[str, bytes]] = [
        ("mimetype", b"application/epub+zip"),
        (
            "META-INF/container.xml",
            b'<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>',
        ),
        ("OEBPS/content.opf", opf.encode("utf-8")),
        ("OEBPS/nav.xhtml", nav.encode("utf-8")),
        ("OEBPS/text/cover.xhtml", cover.encode("utf-8")),
        ("OEBPS/images/cover.png", _cover_png()),
    ]
    for i, name in enumerate(chapter_names, start=1):
        paragraphs = []
        # Every chapter has eight paragraphs; the prose is fixed and original.
        # Phrase "amber lantern" appears in several chapters for search tests.
        for p in range(8):
            first = _SENTENCES[(i * 3 + p) % len(_SENTENCES)]
            second = _SENTENCES[(i * 5 + p * 2 + 1) % len(_SENTENCES)]
            third = _SENTENCES[(i + p * 3 + 2) % len(_SENTENCES)]
            paragraphs.append(f"    <p>{first} {second} {third}</p>")
        xhtml = (
            '<?xml version="1.0" encoding="utf-8"?>\n'
            '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter '
            + str(i)
            + '</title></head><body>\n    <h1>Chapter '
            + str(i)
            + '</h1>\n'
            + "\n".join(paragraphs)
            + "\n  </body></html>\n"
        )
        entries.append((f"OEBPS/text/{name}", xhtml.encode("utf-8")))

    # Fixed timestamps keep the generated archive byte-for-byte reproducible.
    stamp = (2026, 1, 1, 0, 0, 0)
    with zipfile.ZipFile(path, "w") as zf:
        for name, data in entries:
            info = zipfile.ZipInfo(name, date_time=stamp)
            info.compress_type = zipfile.ZIP_STORED if name == "mimetype" else zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
        zf.writestr(info, data)


# ---------------------------------------------------------------------------
# Synthetic right-to-left EPUB: original Persian and Arabic prose
# ---------------------------------------------------------------------------

_PERSIAN_PARAGRAPHS = [
    "سلام دنیا؛ چطور هستید؟ امروز کتاب می‌خوانیم و از خواندن لذت می‌بریم.",
    "در باغ، گل‌های رنگارنگ شکفتند و پرنده‌ها آواز خواندند. لا بأس، همه چیز خوب است.",
    "در سال 2026، برنامهٔ Ketab کتاب‌خوانی را ساده می‌کند؛ ۱۲ فصل و ۳۵۰ صفحه.",
    "پدر گفت: «کتاب بهترین دوست انسان است.» و من لبخند زدم.",
    "کودکان داستان کوتاه را با صدای بلند خواندند، سپس دربارهٔ آن گفت‌وگو کردند.",
    "شب آرام بود و ماه از پشت کوه‌ها طلوع می‌کرد. ستاره‌ها می‌درخشیدند.",
]

_ARABIC_PARAGRAPHS = [
    "مرحباً بالعالم! القراءة نافذة على المعرفة.",
    "اللغة العربية جميلة، وكتابُ العلمِ نورٌ. لا إله إلا الله وحده لا شريك له.",
    "ذهب الطلاب إلى المكتبة، وقرؤوا قصصاً قصيرة عن البحر والنجوم.",
    "قال المعلم: «اقرأ لتتعلم، واكتب لتتذكر.»",
    "في الصباح، فتح التاجر دكانه الصغير ورتب الكتب على الرفوف بعناية.",
    "الشمس تشرق من الشرق، والقمر يظهر في السماء بعد الغروب.",
]


def make_rtl_epub(path: Path) -> None:
    chapters = [
        ("chapter01.xhtml", "fa", "rtl", "چراغدان کاغذی", _PERSIAN_PARAGRAPHS),
        ("chapter02.xhtml", "ar", "rtl", "نافذة على المعرفة", _ARABIC_PARAGRAPHS),
        ("chapter03.xhtml", "fa", "rtl", "داستان‌های کوتاه", _PERSIAN_PARAGRAPHS[2:] + _PERSIAN_PARAGRAPHS[:2]),
    ]
    items = "\n".join(
        f'    <item id="ch{i}" href="text/{name}" media-type="application/xhtml+xml"/>'
        for i, (name, *_rest) in enumerate(chapters, start=1)
    )
    nav_items = "\n".join(
        f'      <li><a href="text/{name}">{title}</a></li>' for name, _lang, _dir, title, _paras in chapters
    )
    spine = "\n".join(f'    <itemref idref="ch{i}"/>' for i in range(1, len(chapters) + 1))
    opf = f'''<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="book-id">urn:uuid:51b9b661-2e5c-4de2-8d75-6bf0d0a23e17</dc:identifier>
    <dc:title>فانوس کاغذی — چراغدان کاغذی</dc:title>
    <dc:creator>SmileM8</dc:creator>
    <dc:language>fa</dc:language>
    <dc:publisher>Ketab Test Fixtures</dc:publisher>
    <meta property="dcterms:modified">2026-01-01T00:00:00Z</meta>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
{items}
  </manifest>
  <spine>
{spine}
  </spine>
</package>
'''
    nav = f'''<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" lang="fa" dir="rtl">
<head><title>فهرست مطالب</title></head>
<body>
  <nav epub:type="toc" id="toc">
    <h1>فهرست مطالب</h1>
    <ol>
{nav_items}
    </ol>
  </nav>
</body>
</html>
'''
    entries: list[tuple[str, bytes]] = [
        ("mimetype", b"application/epub+zip"),
        (
            "META-INF/container.xml",
            b'<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>',
        ),
        ("OEBPS/content.opf", opf.encode("utf-8")),
        ("OEBPS/nav.xhtml", nav.encode("utf-8")),
    ]
    for name, lang, direction, title, paragraphs in chapters:
        # Original sentences, intentionally partly repeated so the synthetic
        # book has several pages and a long Flow column to wrap.
        body = "\n".join(f"    <p>{paragraphs[p % len(paragraphs)]}</p>" for p in range(10))
        if name == "chapter03.xhtml":
            body += '\n    <p dir="ltr">Ketab keeps a clear place: page 42, chapter 3.</p>'
        xhtml = (
            '<?xml version="1.0" encoding="utf-8"?>\n'
            f'<html xmlns="http://www.w3.org/1999/xhtml" lang="{lang}" dir="{direction}">'
            f"<head><title>{title}</title></head><body>\n"
            f"    <h1>{title}</h1>\n" + body + "\n  </body></html>\n"
        )
        entries.append((f"OEBPS/text/{name}", xhtml.encode("utf-8")))
    stamp = (2026, 1, 1, 0, 0, 0)
    with zipfile.ZipFile(path, "w") as zf:
        for name, data in entries:
            info = zipfile.ZipInfo(name, date_time=stamp)
            info.compress_type = zipfile.ZIP_STORED if name == "mimetype" else zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            zf.writestr(info, data)


def main() -> None:
    pdf = HERE / "sample.pdf"
    epub = HERE / "sample.epub"
    rtl = HERE / "rtl.epub"
    make_pdf(pdf)
    make_epub(epub)
    make_rtl_epub(rtl)
    print(f"wrote {pdf.name} ({pdf.stat().st_size} bytes)")
    print(f"wrote {epub.name} ({epub.stat().st_size} bytes)")
    print(f"wrote {rtl.name} ({rtl.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
