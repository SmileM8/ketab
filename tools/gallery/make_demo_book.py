#!/usr/bin/env python3
"""Build Ketab's original, copyright-free gallery book.

Everything shown in Ketab's README screenshots comes from this generated EPUB:
the title, author name, prose, cover and inline plate are original works
created for this repository. No third-party books, photographs, illustrations
or quoted passages are used. The geometric artwork is drawn from simple shapes
with Pillow; the prose is the fixed original text below.

Usage:
    python tools/gallery/make_demo_book.py OUTPUT.epub

Requires Pillow. The output is deterministic (fixed zip timestamps), so running
the script again reproduces the same EPUB byte for byte.
"""
from __future__ import annotations

import io
import math
import sys
import zipfile
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter


# ---------------------------------------------------------------------------
# Original geometric artwork (drawn entirely from primitive shapes)
# ---------------------------------------------------------------------------

def _cover_png() -> bytes:
    """Twilight garden observatory: an original brass lantern among leaves."""
    ss = 2
    w, h = 900 * ss, 1200 * ss
    bg = Image.new("RGBA", (w, h), (12, 20, 44, 255))
    d = ImageDraw.Draw(bg)
    for y in range(h):
        t = y / (h - 1)
        # Deep indigo night easing into a muted botanical teal near the earth.
        r = int(13 + 10 * t + 10 * math.sin(t * math.pi))
        g = int(22 + 38 * t + 16 * math.sin(t * math.pi))
        b = int(48 + 44 * t)
        d.line([(0, y), (w, y)], fill=(r, g, b, 255))

    # Quiet field of small, deliberately placed stars.
    stars = [
        (0.10, 0.08, 3), (0.23, 0.15, 2), (0.78, 0.07, 3), (0.89, 0.17, 2),
        (0.67, 0.18, 1), (0.14, 0.29, 2), (0.85, 0.33, 2), (0.73, 0.43, 1),
        (0.09, 0.50, 2), (0.91, 0.55, 1), (0.19, 0.62, 1), (0.82, 0.68, 2),
        (0.31, 0.05, 1), (0.55, 0.04, 2), (0.44, 0.21, 1), (0.06, 0.37, 1),
    ]
    for sx, sy, radius in stars:
        x, y = sx * w, sy * h
        rr = radius * ss
        d.ellipse((x - rr, y - rr, x + rr, y + rr), fill=(238, 226, 190, 235))
        if radius >= 3:
            d.line([(x - rr * 3, y), (x + rr * 3, y)], fill=(238, 226, 190, 90), width=ss)
            d.line([(x, y - rr * 3), (x, y + rr * 3)], fill=(238, 226, 190, 90), width=ss)

    # Soft amber glow behind the lantern.
    glow = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    cx, cy = w // 2, int(h * 0.385)
    for radius, alpha in [(360 * ss, 28), (280 * ss, 38), (210 * ss, 54)]:
        gd.ellipse((cx - radius, cy - radius, cx + radius, cy + radius), fill=(255, 188, 92, alpha))
    glow = glow.filter(ImageFilter.GaussianBlur(26 * ss))
    bg = Image.alpha_composite(bg, glow)
    d = ImageDraw.Draw(bg)

    # An original armillary lantern: concentric brass orbit rings and a flame.
    for radius, width, colour in [
        (252 * ss, 5 * ss, (220, 154, 78, 205)),
        (198 * ss, 3 * ss, (244, 187, 102, 180)),
        (144 * ss, 2 * ss, (255, 214, 136, 155)),
    ]:
        d.ellipse((cx - radius, cy - radius, cx + radius, cy + radius), outline=colour, width=width)
    # Tilted orbit suggested by two offset arcs.
    d.arc((cx - 300 * ss, cy - 112 * ss, cx + 300 * ss, cy + 112 * ss), 0, 360, fill=(231, 170, 92, 165), width=3 * ss)
    d.arc((cx - 126 * ss, cy - 278 * ss, cx + 126 * ss, cy + 278 * ss), 0, 360, fill=(231, 170, 92, 120), width=2 * ss)

    # Lantern core: nested translucent diamonds, warm and quiet.
    for scale, colour in [
        (1.0, (219, 137, 58, 230)),
        (0.72, (244, 180, 88, 245)),
        (0.46, (255, 229, 158, 255)),
        (0.22, (255, 247, 218, 255)),
    ]:
        dx, dy = 96 * ss * scale, 154 * ss * scale
        d.polygon([(cx, cy - dy), (cx + dx, cy), (cx, cy + dy), (cx - dx, cy)], fill=colour)
    # Tiny suspension bars above and below the diamond.
    d.line([(cx, cy - 286 * ss), (cx, cy - 154 * ss)], fill=(236, 177, 94, 205), width=4 * ss)
    d.line([(cx, cy + 154 * ss), (cx, cy + 280 * ss)], fill=(236, 177, 94, 205), width=4 * ss)
    d.ellipse((cx - 8 * ss, cy + 274 * ss, cx + 8 * ss, cy + 290 * ss), fill=(248, 204, 126, 230))

    # Observatory hill and dome silhouettes along the lower third.
    horizon = int(h * 0.745)
    d.ellipse((-w * 0.25, horizon - 40 * ss, w * 1.25, h * 1.28), fill=(11, 38, 48, 255))
    d.ellipse((w * 0.50, horizon - 130 * ss, w * 1.18, h * 1.05), fill=(10, 29, 42, 255))
    dome_r = int(w * 0.145)
    dome_cx, dome_cy = int(w * 0.25), horizon + int(24 * ss)
    d.pieslice((dome_cx - dome_r, dome_cy - dome_r, dome_cx + dome_r, dome_cy + dome_r), 180, 360, fill=(16, 48, 60, 255))
    d.ellipse((dome_cx - 22 * ss, dome_cy - dome_r - 16 * ss, dome_cx + 22 * ss, dome_cy - dome_r + 28 * ss), fill=(16, 48, 60, 255))
    d.line([(dome_cx, dome_cy - dome_r - 52 * ss), (dome_cx, dome_cy - dome_r - 14 * ss)], fill=(228, 176, 103, 210), width=3 * ss)
    # Slender slit of warm light in the dome.
    d.rounded_rectangle((dome_cx - 7 * ss, dome_cy - dome_r + 16 * ss, dome_cx + 7 * ss, dome_cy - 8 * ss), radius=6 * ss, fill=(244, 195, 112, 230))

    # Original botanical fronds rising around the observatory.
    stem_col = (36, 105, 95, 235)
    leaf_col = (42, 126, 107, 225)
    for base_x, base_y, lean, height, phase in [
        (int(w * 0.72), h, -90 * ss, 510 * ss, 0.0),
        (int(w * 0.79), h, -35 * ss, 430 * ss, 0.7),
        (int(w * 0.86), h, -125 * ss, 380 * ss, 1.3),
        (int(w * 0.64), h, -175 * ss, 310 * ss, 1.9),
    ]:
        pts = []
        for i in range(41):
            t = i / 40
            x = base_x + lean * (t * t) + 28 * ss * math.sin(t * 3.8 + phase)
            y = base_y - height * t
            pts.append((x, y))
        d.line(pts, fill=stem_col, width=5 * ss, joint="curve")
        for j in range(3, 38, 4):
            x, y = pts[j]
            side = -1 if (j // 4) % 2 else 1
            size = (26 + 10 * math.sin(j / 7 + phase)) * ss
            angle = side * (0.78 + 0.18 * math.sin(j * 0.5))
            tip = (x + math.cos(angle) * side * size * 1.9, y + math.sin(angle) * size * 1.15)
            ctrl = (x + math.cos(angle) * side * size * 1.05 + 12 * ss, y - size * 0.58)
            d.polygon([(x, y), ctrl, tip, (x + math.cos(angle) * side * size * 0.62, y - size * 0.18)], fill=leaf_col if j % 8 == 3 else (48, 144, 121, 205))

    # Fine brass horizon line and footer ornament.
    d.line([(w * 0.075, h * 0.932), (w * 0.925, h * 0.932)], fill=(224, 169, 94, 150), width=2 * ss)
    diamond_y = h * 0.932
    d.polygon([(cx, diamond_y - 10 * ss), (cx + 10 * ss, diamond_y), (cx, diamond_y + 10 * ss), (cx - 10 * ss, diamond_y)], fill=(248, 204, 126, 230))
    d.ellipse((cx - 32 * ss, diamond_y - 3 * ss, cx - 26 * ss, diamond_y + 3 * ss), fill=(224, 169, 94, 190))
    d.ellipse((cx + 26 * ss, diamond_y - 3 * ss, cx + 32 * ss, diamond_y + 3 * ss), fill=(224, 169, 94, 190))

    img = bg.convert("RGB").resize((900, 1200), Image.Resampling.LANCZOS)
    buf = io.BytesIO()
    img.save(buf, format="PNG", optimize=True)
    return buf.getvalue()


def _plate_png() -> bytes:
    """Original geometric bookplate: a folded map of an imaginary garden."""
    w, h = 960, 420
    img = Image.new("RGB", (w, h), (247, 241, 224))
    d = ImageDraw.Draw(img)
    # Pale plate ground with a fine terracotta frame.
    d.rectangle((18, 18, w - 19, h - 19), outline=(171, 110, 73), width=3)
    d.rectangle((30, 30, w - 31, h - 31), outline=(214, 177, 134), width=1)
    # Concentric garden paths.
    cx, cy = 480, 212
    for r, col, width in [(156, (63, 118, 108), 4), (124, (95, 144, 122), 3), (90, (184, 131, 73), 3), (54, (206, 167, 94), 2)]:
        d.ellipse((cx - r, cy - r * 0.84, cx + r, cy + r * 0.84), outline=col, width=width)
    # Eight radiating beds, alternating sage and terracotta petals.
    for i in range(12):
        a = i * math.pi / 6 + math.pi / 12
        inner = 58
        outer = 172 if i % 2 == 0 else 148
        x1, y1 = cx + math.cos(a) * inner, cy + math.sin(a) * inner * 0.84
        x2, y2 = cx + math.cos(a) * outer, cy + math.sin(a) * outer * 0.84
        col = (57, 126, 113) if i % 2 == 0 else (193, 112, 69)
        d.line([(x1, y1), (x2, y2)], fill=col, width=5 if i % 2 == 0 else 3)
        rr = 6 if i % 2 == 0 else 4
        d.ellipse((x2 - rr, y2 - rr, x2 + rr, y2 + rr), fill=col)
    # Central lantern composed of overlapping original diamonds.
    for dx, dy, col in [(32, 42, (40, 92, 94)), (21, 28, (222, 164, 83)), (11, 15, (255, 230, 168))]:
        d.polygon([(cx, cy - dy), (cx + dx, cy), (cx, cy + dy), (cx - dx, cy)], fill=col)
    # Pair of small constellation marks at either side, balancing the plate.
    for offset in (-1, 1):
        ox = cx + offset * 336
        for k in range(4):
            x = ox + offset * (k % 2) * 29
            y = cy - 44 + k * 28
            d.ellipse((x - 4, y - 4, x + 4, y + 4), fill=(68, 112, 107))
            if k:
                px = ox + offset * ((k - 1) % 2) * 29
                py = cy - 44 + (k - 1) * 28
                d.line([(px, py), (x, y)], fill=(146, 169, 148), width=1)
    buf = io.BytesIO()
    img.save(buf, format="PNG", optimize=True)
    return buf.getvalue()


# ---------------------------------------------------------------------------
# Original prose. Every sentence below was written for this demo book.
# ---------------------------------------------------------------------------

CHAPTERS: list[tuple[str, list[str]]] = [
    (
        "I. The Brass Key",
        [
            "On the last evening of April, Mira Vale found a brass key tucked inside a seed catalogue in her grandmother's conservatory. It was no longer than her little finger, warm from the afternoon sun, and its bow had been cut into the shape of four narrow petals. A paper tag looped through the eye carried a single line of faded ink: For the door that opens at dusk.",
            "Mira had lived beside the old observatory garden for three seasons, long enough to learn which floorboards complained and where the wisteria crept through the brickwork. She had never seen the rooftop lantern lit. Yet the key seemed to remember her hand, turning once in her palm as though it had been waiting for someone patient enough to find it.",
            "The garden below the tower had once supplied bulbs to half the county. Now its glasshouses stood empty, their panes furred with moss and their gravel walks threaded with thyme. Mira kept a small bench beside the south wall, where she read in the evenings and listened to the swallows stitch the air above the dome.",
            "She carried the key up the spiral stair. The observatory door was pale oak bound in iron, with a lock so small it was nearly hidden beneath the lintel. When the first star appeared over the eastern hills, Mira fitted the brass petals into the dark and turned. The bolt withdrew with a sound like a held breath released.",
            "Inside, dust drifted through a wedge of fading light. A great telescope leaned toward the open shutter, dressed in a cover embroidered with constellations that belonged to no map Mira recognized. Beneath the window stood a worktable covered in clay pots, each bearing a handwritten label and a single sleeping seed.",
            "One pot was marked with a small crescent moon. Beside it lay a note in the same hand as the catalogue: Some gardens are planted in daylight and gathered in memory. Others wait for someone to keep watch with them. Mira smiled, drew the curtain back from the glass, and began to read the labels aloud to the quiet room.",
            "Outside, the garden settled into blue shadow. A single lantern at the crown of the dome flickered, caught, and held steady. Its amber light fell across the path, touching the sleeping beds one by one, until every dry stem seemed to stand a little straighter in the dark.",
        ],
    ),
    (
        "II. Night Among the Beds",
        [
            "By the following week Mira had made a habit of climbing the tower after supper. She learned that the moonmarked pot preferred mist to rain, and that the seeds labeled Morning Bell opened only when she hummed three bars of an old counting song. Each night a new leaf unfolded, dark as lacquer and faintly warm to the touch.",
            "The worktable drawers held a collection stranger than any she had expected. There were envelopes of silver thread, a brass compass that pointed not north but toward the heart of the garden, and bundles of thin paper strips recording when each bed had first flowered. The earliest entry was dated sixty-one years before her own birth, and mentioned a lantern bright enough to wake the tide of seeds beneath the soil.",
            "On Thursday a storm rolled in from the west. Wind pressed its shoulder against the glasshouse, and rain ran in bright ribbons down the observatory panes. Mira carried the most fragile pots down to the kitchen, where the stove ticked softly and the kettle kept time with the thunder. The last pot, the one with the crescent moon, she held in her lap until the worst had passed.",
            "When the clouds broke near midnight, the garden was changed. Silver light lay across every path, and the bare pear trees along the wall had opened tiny white blossoms out of season. In the center of the rose beds, a ring of pale mushrooms had appeared overnight, arranged with the neatness of a drawn circle.",
            "Mira opened the observatory shutter and lowered the great telescope to the horizon. Through its lens the ordinary sky became a country of soft gold hills and violet valleys. She found a cluster her grandmother's notebook called the Gardener's Lantern, seven stars enclosed in a faint ring of light, and felt the strange certainty that the instrument had been built to find exactly that sight.",
            "The brass compass on the table began to hum. Its needle trembled, swung toward the garden, and stopped. Far below, the flowering beds moved together in the wind, not scattered but drawn into long curving rows that matched the orbits overhead. Mira understood then that the observatory did not merely look outward; it listened, and the garden answered.",
            "She wrote the date in the catalogue's margin and drew a small lantern beside it. Then she banked the stove, gathered the moon-marked pot in her scarf, and stepped out beneath the clearing sky. The path to the tower gleamed silver and ordinary and entirely new, as though she had never walked it before.",
        ],
    ),
    (
        "III. First Light",
        [
            "Dawn came slowly and without ceremony. A gray pearl light filled the garden, softening the edges of every leaf. Mira sat on the observatory step with a cup of tea and watched the lantern above her dim from amber to the color of honey, then pale gold, then steel against the morning. It had kept watch for her all night; she had kept watch for it.",
            "The pot in her lap had changed. A slender stem now rose above its rim, bearing two dark leaves and a bud the shape of a closed lantern. As the first direct beam of sun crossed the tower wall, the bud unfolded. Inside were four curled petals of warm brass color, each marked with a thread of deeper amber.",
            "Footsteps sounded on the gravel below. The postmistress, Mrs. Okafor, stood at the garden gate with her bicycle and a sack of letters. She looked at the lantern, then at the flowering beds, then at Mira, and her expression moved from surprise to the quiet pleasure of someone who had long suspected a secret and was glad to finally be trusted with it.",
            "They walked the paths together. Mrs. Okafor named the beds that had belonged to her mother's friend, the astronomer who had built the tower and planted every bulb by hand. She had died in the winter before Mira arrived, leaving no family, only the garden and a house full of clocks that no one had thought to wind.",
            "It was nearly noon before they reached the far wall. There, half buried beneath a collapsed lattice of rose canes, stood a second door. It was painted the deep green of an unripe pear and bore around its keyhole an intaglio of four petals. Mira touched the brass key in her pocket, but she did not open it yet.",
            "Some doors are better approached in their own season. She and Mrs. Okafor cleared the lattice, tied the strongest canes back to the wall, and carried a chair into the shade so the old postmistress could rest and watch the swallows. Mira brought tea, two cups, and the seed catalogue from the kitchen shelf. Together they opened it at page one.",
            "By evening the garden had gathered a small company. Neighbors came with gloves and pruning shears, carrying trays of seedlings and the names of flowers their own grandparents had grown. They worked until the first star showed above the dome. Then everyone paused, looking up as the brass lantern kindled itself and the paths turned softly gold beneath their feet.",
            "Mira locked the observatory only after the last guest had gone. She stood a moment in the doorway, listening to the garden breathe. Tomorrow there would be bulbs to sort, glass to mend, and a green door that might or might not wish to open. Tonight there was only the lantern, steady and kind above her, and the pleasant certainty of a place that had finally become familiar.",
        ],
    ),
]


def make_epub(path: Path) -> None:
    chapter_names = ["chapter01.xhtml", "chapter02.xhtml", "chapter03.xhtml"]
    nav_items = "\n".join(
        f'      <li><a href="text/{name}">{CHAPTERS[i][0]}</a></li>'
        for i, name in enumerate(chapter_names)
    )
    opf_items = "\n".join(
        f'    <item id="ch{i + 1}" href="text/{name}" media-type="application/xhtml+xml" properties="svg"/>'
        for i, name in enumerate(chapter_names)
    )
    spine_items = "\n".join(f'    <itemref idref="ch{i + 1}"/>' for i in range(len(chapter_names)))
    opf = f'''<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="book-id">urn:uuid:7a1c9d2e-4b88-4f61-9c3d-2e6a1f0b8d55</dc:identifier>
    <dc:title>The Observatory Garden</dc:title>
    <dc:creator>Ketab Demo Library</dc:creator>
    <dc:language>en</dc:language>
    <dc:publisher>Ketab original gallery demo</dc:publisher>
    <dc:rights>Original demonstration text and artwork created for Ketab. No third-party copyrighted material is used.</dc:rights>
    <meta property="dcterms:modified">2026-01-01T00:00:00Z</meta>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="cover" href="text/cover.xhtml" media-type="application/xhtml+xml" properties="svg"/>
    <item id="cover-image" href="images/cover.png" media-type="image/png" properties="cover-image"/>
    <item id="plate" href="images/plate.png" media-type="image/png"/>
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
  <svg:svg viewBox="0 0 900 1200" width="900" height="1200">
    <svg:image xlink:href="../images/cover.png" width="900" height="1200"/>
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
        ("OEBPS/images/plate.png", _plate_png()),
    ]
    for ci, (name, (title, paragraphs)) in enumerate(zip(chapter_names, CHAPTERS), start=1):
        body = []
        for pi, paragraph in enumerate(paragraphs):
            body.append(f"    <p>{paragraph}</p>")
            if ci == 2 and pi == 3:
                body.append('    <div style="text-align:center; margin:16px 0;"><img src="../images/plate.png" alt="An original geometric plan of the observatory garden" style="width:86%; height:auto;"/></div>')
        xhtml = (
            '<?xml version="1.0" encoding="utf-8"?>\n'
            '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>'
            + title
            + "</title></head><body>\n    <h1>"
            + title
            + "</h1>\n"
            + "\n".join(body)
            + "\n  </body></html>\n"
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
    if len(sys.argv) != 2:
        raise SystemExit("usage: python tools/gallery/make_demo_book.py OUTPUT.epub")
    out = Path(sys.argv[1])
    out.parent.mkdir(parents=True, exist_ok=True)
    make_epub(out)
    words = sum(len(p.split()) for _, paragraphs in CHAPTERS for p in paragraphs)
    print(f"wrote {out} ({out.stat().st_size} bytes; {words} words of original prose plus original geometric art)")


if __name__ == "__main__":
    main()
