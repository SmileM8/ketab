# Bundled reading fonts

Ketab ships seven popular open-source reading families inside the executable so
EPUB typography works out of the box on every Windows PC — no font installation,
no download at build time and no network access at runtime.

Every family includes **four distinct static faces**: Regular (400), Bold (700),
Italic (400) and Bold Italic (700). `ab_glyph` does not apply variable-font axes,
so the bundle uses the designers' static TrueType instances rather than a
variable font's default weight. Italic and bold-italic faces are true drawn
italics, not slanted or emboldened copies.

| Family | Key | Category | Reading character | Copyright / project | Licence |
|--------|-----|----------|-------------------|---------------------|---------|
| **Lora** | `lora` | Serif | Contemporary serif with calligraphic warmth | The Lora Project Authors (Cyreal) | [OFL 1.1](licenses/Lora-OFL.txt) |
| **Literata** | `literata` | Serif | Long-form reading serif designed for screens | The Literata Project Authors (Google Fonts) | [OFL 1.1](licenses/Literata-OFL.txt) |
| **EB Garamond** | `eb-garamond` | Serif | Graceful old-style Garamond revival | The EB Garamond Project Authors | [OFL 1.1](licenses/EBGaramond-OFL.txt) |
| **Merriweather** | `merriweather` | Serif | Sturdy screen serif with a generous x-height | The Merriweather Project Authors (Sorkin Type) | [OFL 1.1](licenses/Merriweather-OFL.txt) |
| **Inter** | `inter` | Sans Serif | Crisp, versatile sans tuned for screens | The Inter Project Authors (Rasmus Andersson) | [OFL 1.1](licenses/Inter-OFL.txt) |
| **Open Sans** | `opensans` | Sans Serif | Friendly humanist sans with open letterforms | The Open Sans Project Authors (Google Fonts) | [OFL 1.1](licenses/OpenSans-OFL.txt) |
| **Atkinson Hyperlegible** | `atkinson` | Sans Serif | High-clarity sans built for low-vision readers | Braille Institute of America, Inc. | [OFL 1.1](licenses/AtkinsonHyperlegible-OFL.txt) |

The three original generic keys — `serif`, `sans`, `mono` — are unchanged and
still resolve to system fonts through the PDF engine's cache. Imported user
fonts are also unchanged: each remains a single face shared by all four roles.

## Licensing

All bundled fonts are redistributed unmodified under the **SIL Open Font
License, Version 1.1**. The verbatim upstream licence texts are committed in
[`licenses/`](licenses/) next to this file; they are not amended by Ketab. The
font files remain separate works under the OFL and are not covered by Ketab's
own source licence.

- **Lora** and **Merriweather** declare Reserved Font Names in their OFL
  notices. Ketab redistributes the unmodified upstream files, decompressed
  byte-for-byte identical to the pinned sources below, so the names are used
  only to identify the unmodified fonts, as the licence permits.
- Each compressed face is a verbatim embedding of the upstream font program:
  only the raw-DEFLATE container described below is added around it. No glyphs
  are removed, renamed, subsetted or otherwise modified.
- Full copyright lines are at the top of each licence file.

## Pinned upstream provenance

Sources are pinned to exact commits; every downloaded file is checked against a
SHA-256 digest before it is packed. Exact per-face URLs, archive members, byte
counts and SHA-256 digests of both the upstream file and the embedded asset are
recorded in [`provenance.json`](provenance.json); the download manifest with
permissions/digests is [`tools/fonts/sources.json`](../../tools/fonts/sources.json).

| Family | Upstream repository | Pinned revision | Files used |
|--------|---------------------|-----------------|------------|
| Lora | [cyrealtype/Lora-Cyrillic](https://github.com/cyrealtype/Lora-Cyrillic) | `main` @ `2d53b449b60e185b39f671b44fded83e0910ad30` | `OFL.txt`, `fonts/ttf/Lora-{Regular,Bold,Italic,BoldItalic}.ttf` |
| Literata | [googlefonts/literata](https://github.com/googlefonts/literata) | `main` @ `0c2761b727a1b3a7cffd313c37f0f5163dfc7a63` | `OFL.txt`, `fonts/ttf/Literata-{Regular,Bold,Italic,BoldItalic}.ttf` |
| EB Garamond | [octaviopardo/EBGaramond12](https://github.com/octaviopardo/EBGaramond12) | `master` @ `106a4a6d377987459ae5e68673a4570f13b957fb` | `OFL.txt`, `fonts/ttf/EBGaramond-{Regular,Bold,Italic,BoldItalic}.ttf` |
| Merriweather | [SorkinType/Merriweather](https://github.com/SorkinType/Merriweather) | `master` @ `4481226b336843648b5b2ee64f75737f262ded15` | `OFL.txt`, `fonts/ttf/Merriweather-{Regular,Bold,Italic,BoldItalic}.ttf` |
| Inter | [rsms/inter](https://github.com/rsms/inter) | release `v4.1` (commit `e3a3d4c57d5ecc01453a575621882a384c1995a3`) | `Inter-4.1.zip` → `LICENSE.txt`, `extras/ttf/Inter-{Regular,Bold,Italic,BoldItalic}.ttf` |
| Open Sans | [googlefonts/opensans](https://github.com/googlefonts/opensans) | `main` @ `6cbc400d4855abee59d85c4ed871d510399bce7b` | `OFL.txt`, `fonts/ttf/OpenSans-{Regular,Bold,Italic,BoldItalic}.ttf` |
| Atkinson Hyperlegible | [google/fonts](https://github.com/google/fonts) | `main` @ `d50d12f162efc7bde4ce60f64b03949c56c9f317` | `ofl/atkinsonhyperlegible/OFL.txt`, `ofl/atkinsonhyperlegible/AtkinsonHyperlegible-{Regular,Bold,Italic,BoldItalic}.ttf` |

The Inter archive is pinned to its release tag `v4.1` and its SHA-256 is
recorded in the manifest; the other files are fetched from `raw.githubusercontent.com`
at the exact commit shown above.

## Asset format, size and loading

Each file `assets/fonts/<key>/<role>.deflate` is:

```text
offset  size  contents
0       4     uncompressed byte length, unsigned little-endian (u32)
4       n     raw DEFLATE stream (RFC 1951), zlib level 9, window bits -15
```

The payload inflates to the exact upstream static TTF bytes. At runtime
`fonts.rs` reads the length, inflates with `flate2` while never accepting more
than the declared size plus one byte, checks the exact length, and parses the
bytes once with `ab_glyph::FontArc::try_from_vec`. Each face has its own
`OnceLock` cache slot; resolving a family the first time inflates its four
faces, and every later resolution just clones cached `FontArc`s (reference-count
increments). Generic and bundled families never touch the filesystem. A damaged
embedded face falls back to the generic serif with an explanatory label instead
of panicking.

| Family | Faces | Raw TTF bytes | Embedded bytes (payload + 4-byte header/face) | Ratio | First-load decode, all 4 faces¹ |
|--------|------:|--------------:|----------------------------------------------:|------:|-------------------------------:|
| Lora | 4 | 837,492 | 411,549 | 49.1% | ~3.6 ms |
| Literata | 4 | 1,274,260 | 578,278 | 45.4% | ~4.6 ms |
| EB Garamond | 4 | 2,548,532 | 1,246,719 | 48.9% | ~9.8 ms |
| Merriweather | 4 | 1,109,796 | 423,982 | 38.2% | ~3.2 ms |
| Inter | 4 | 1,674,752 | 822,257 | 49.1% | ~6.4 ms |
| Open Sans | 4 | 601,356 | 341,745 | 56.8% | ~2.8 ms |
| Atkinson Hyperlegible | 4 | 219,784 | 122,799 | 55.9% | ~1.0 ms |
| **Total** | **28** | **8,265,972** (7.88 MiB) | **3,947,329** (3.76 MiB) | **47.8%** | **~31–32 ms** |

¹ Measured with `cargo test --offline -- --ignored --nocapture bench_bundled_decode`
in the dev profile (`opt-level = 1`) on the development machine; numbers are
the sum of per-face median cold inflate-and-parse times and vary with CPU and
build profile. The benchmark also reports the warm resolve cost (cached faces,
no I/O), measured at about 0.1 µs per call in the same dev-profile run: it is
just four `OnceLock` lookups and `FontArc` reference-count bumps. The embedded
size is the best estimate of the stripped executable
growth: these bytes are static read-only data, about 3.8 MB on every platform,
with no separate font files to ship. Decoded faces are cached for the process
lifetime: at most about 7.9 MiB of raw font data if every family is visited,
typically 0.2–2.5 MiB for one selected family.

## Script coverage

Coverage was measured on the bundled static faces. Counts are code points
present in the font's Unicode cmap; values are for the upright faces unless a
difference in the true italics is noted.

| Family | Basic Latin (95) | Latin-1 printable (96)² | Latin Extended-A (128) | Cyrillic U+0400–045F (96) | Greek U+0370–03FF (144)³ |
|--------|-----------------:|------------------------:|-----------------------:|--------------------------:|-------------------------:|
| Lora | 95 | 95 (no soft hyphen) | 127 | 96 | 6 |
| Literata | 95 | 96 | 127 | 94 | 87 |
| EB Garamond | 95 | 96 (93 in italics: no `¹²³`) | 128 | 96 | 94 upright / 89 italic |
| Merriweather | 95 | 96 | 126 | 96 | 4 |
| Inter | 95 | 95 (no soft hyphen) | 127 | 96 | 105 |
| Open Sans | 95 | 96 | 128 | 96 | 75 |
| Atkinson Hyperlegible | 95 | 96 | 84 | 0 | 4 |

² `U+00A0..U+00FF`; `U+00AD` is the soft hyphen (invisible unless line-broken).
³ The block includes unassigned code points, so this column indicates partial
Greek support only; Greek is not advertised as a complete script.

All seven families cover basic Latin, common Western European accents (French,
German, Spanish, Portuguese, Italian, the Nordic languages and `Œ/œ`) and
common typographic punctuation (curly quotes, en/em dashes, ellipsis, bullet,
middle dot, guillemets, euro, pound, copyright, registered, trademark, degree,
plus-minus, multiplication and division signs).

**Limitations:** all bundled families are Latin-first. Six include substantial
Cyrillic coverage; Atkinson Hyperlegible has none and also omits 44 of the 128
Latin Extended-A letters (mostly Central and Eastern European letters), by
design concentrating on its high-legibility Latin set. Greek is partial in four
families and effectively absent from the other three. None of the bundled fonts
covers Arabic, Persian, Hebrew, Devanagari or CJK scripts — import a custom
`.ttf`/`.otf` font for those. The omitted Latin Extended-A characters are rare
or archaic (`ĸ`, `ŉ`, `ſ`, etc.); no glyphs are removed from the bundled
faces — the gaps are simply absent from the pinned upstream files.

## Regenerating or auditing the assets

The Rust build **never** runs the generator and never downloads anything. The
committed files in this directory are complete and checked into git. The
maintenance script is only needed to update a font or audit the committed data:

```text
python tools/fonts/build_fonts.py            # fetch pinned files if needed, rewrite assets/
python tools/fonts/build_fonts.py --check    # verify committed assets byte-for-byte
```

It requires Python 3.9+ and only the standard library. Downloads are cached by
SHA-256 under `target/fonts-upstream-cache/` (git-ignored). `--check` confirms
that every asset, licence file and `provenance.json` still match the pinned
manifest and hashes without modifying the worktree.

Unit tests in `src/fonts.rs` cross-check the compiled `include_bytes!` assets
against `provenance.json`: inflated bytes must match the pinned SHA-256 and parse
as `FontArc`; each family's embedded file must carry real 400/700 weights and
upright/italic flags in its OS/2, `head` and `post` tables; family and subfamily
names must match the catalogue; the four role outlines must differ; and Latin
coverage is exercised on every face.
