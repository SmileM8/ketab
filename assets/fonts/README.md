# Optional reading fonts (download source and licences)

Ketab offers seven popular open-source reading families as **optional on-demand
downloads**. The font programs in this directory are **not embedded in the
executable**: `src/fonts.rs` carries only small static metadata (key, label,
category, description, expected container size and SHA-256 digest of each face),
and the release program stays near its original size. When the user asks for a
family, Ketab downloads its four faces from the immutable public commit below,
verifies them and installs them locally; the family then works offline.

Every family includes **four distinct static faces**: Regular (400), Bold (700),
Italic (400) and Bold Italic (700). `ab_glyph` does not apply variable-font axes,
so the catalogue uses the designers' static TrueType instances rather than a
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
Optional keys stay valid saved selections even before download; if their files
are absent or fail verification, Ketab falls back to generic Serif with an
explanatory label.

## Licensing

All optional fonts are redistributed unmodified under the **SIL Open Font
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

## Pinned upstream provenance and controlled download source

Upstream sources are pinned to exact commits; every upstream file is checked
against a SHA-256 digest before it is packed. Exact per-face URLs, archive
members, byte counts and SHA-256 digests of both the upstream file and the
compressed asset are recorded in [`provenance.json`](provenance.json); the
download manifest with permissions/digests is
[`tools/fonts/sources.json`](../../tools/fonts/sources.json).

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
recorded in the manifest; the other files are fetched from
`raw.githubusercontent.com` at the exact upstream commit shown above.

**Runtime downloads are served from this repository itself**, at one immutable
public commit — not from GitHub releases, tags, branches or mutable mirrors:

```text
https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts/<key>/<role>.deflate
```

`src/fonts.rs` pins both the base URL and the expected container size and
SHA-256 of every face (`OPTIONAL_FONTS`). The background downloader
(`src/font_download.rs`) rejects any non-HTTPS URL or non-200 response, enforces
the expected length while streaming, verifies SHA-256, checks that the payload
inflates to a valid `FontArc`, and atomically installs the family only after all
four faces pass. Downloading all seven families transfers 3,947,329 bytes
(about 3.76 MiB). To update a font, a maintainer must publish a new public
commit containing the new assets and update the URL constant, sizes and digests
together; the existing pin never moves.

## Asset format, local storage and loading

Each file `assets/fonts/<key>/<role>.deflate` is:

```text
offset  size  contents
0       4     uncompressed byte length, unsigned little-endian (u32)
4       n     raw DEFLATE stream (RFC 1951), zlib level 9, window bits -15
```

The payload inflates to the exact upstream static TTF bytes. Downloaded files
are stored at `<data dir>/fonts/optional/<key>/<role>.deflate` with an
`.installed` marker containing the catalogue version, key and four SHA-256
digests. An install is staged in a private `.staging-*` sibling folder, written
there in full (including the marker), and moved into place as one directory
rename. Interrupted, oversized, truncated, tampered or non-font downloads never
produce an installed family; failed attempts clean up their staging folder, and
start-up removes any staging folder left by a previous crash.

On first resolution of an installed family, `fonts.rs` reads the four local
files, re-checks sizes and SHA-256 digests, inflates them with `flate2` (never
accepting more than the declared size plus one byte) and parses them with
`ab_glyph::FontArc::try_from_vec`. Decoded faces are cached per process keyed
by data directory and family; later selection changes only clone the cached
`FontArc`s (reference-count increments). Installing or removing a family
invalidates its cache entry. Resolution never accesses the network; generic
system families never touch the optional storage at all. Missing, truncated or
damaged files fall back to generic Serif with a label such as
`Serif (Lora not downloaded)` or `Serif (Lora font unavailable)` instead of
panicking. **Remove** in Settings (or the `remove_optional_font` API) deletes
only Ketab's managed copy.

| Family | Faces | Raw TTF bytes | Download container bytes (payload + 4-byte header/face) | Ratio | First local verify + decode¹ |
|--------|------:|--------------:|-------------------------------------------------------:|------:|-----------------------------:|
| Lora | 4 | 837,492 | 411,549 | 49.1% | ~5 ms |
| Literata | 4 | 1,274,260 | 578,278 | 45.4% | ~17 ms |
| EB Garamond | 4 | 2,548,532 | 1,246,719 | 48.9% | ~15 ms |
| Merriweather | 4 | 1,109,796 | 423,982 | 38.2% | ~12 ms |
| Inter | 4 | 1,674,752 | 822,257 | 49.1% | ~15 ms |
| Open Sans | 4 | 601,356 | 341,745 | 56.8% | ~9 ms |
| Atkinson Hyperlegible | 4 | 219,784 | 122,799 | 55.9% | ~17 ms |
| **Total** | **28** | **8,265,972** (7.88 MiB) | **3,947,329** (3.76 MiB) | **47.8%** | **~88 ms** |

¹ Indicative first local resolve after installation (SHA-256 verification of all
four files, bounded inflate and `FontArc` parse), measured by the ignored
live-network smoke test in the dev test profile (`opt-level = 1`) on the
development machine. Timings vary widely with CPU, scheduling and build
profile; in the same run, re-resolving all seven families from the warm decoded
cache took about 0.9 ms total. Downloaded families are cached for the process
lifetime: at most about 7.9 MiB of raw font data if every family is used,
typically 0.2–2.5 MiB for one active family. Nothing here is added to the
executable: the compressed containers total 3.76 MiB on disk only for the
families the user chooses to install.

## Script coverage

Coverage was measured on the optional static faces. Counts are code points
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

**Limitations:** all optional families are Latin-first. Six include substantial
Cyrillic coverage; Atkinson Hyperlegible has none and also omits 44 of the 128
Latin Extended-A letters (mostly Central and Eastern European letters), by
design concentrating on its high-legibility Latin set. Greek is partial in four
families and effectively absent from the other three. None of the optional
fonts covers Arabic, Persian, Hebrew, Devanagari or CJK scripts — import a
custom `.ttf`/`.otf` font for those. The omitted Latin Extended-A characters are
rare or archaic (`ĸ`, `ŉ`, `ſ`, etc.); no glyphs are removed from the faces —
the gaps are simply absent from the pinned upstream files. Automatic download
is currently Windows-only (WinHTTP/Schannel); other systems report a clear
unsupported message and keep custom font import.

## Regenerating or auditing the repository assets

The Rust build **never** runs the generator and never downloads font files.
The committed files in this directory are complete and checked into git; they
are the controlled source served at the pinned public commit above. Runtime
downloads happen only when the user explicitly starts one from the app. The
maintenance script is only needed to update a font or audit the committed data:

```text
python tools/fonts/build_fonts.py            # fetch pinned files if needed, rewrite assets/
python tools/fonts/build_fonts.py --check    # verify committed assets byte-for-byte
```

It requires Python 3.9+ and only the standard library. Downloads are cached by
SHA-256 under `target/fonts-upstream-cache/` (git-ignored). `--check` confirms
that every asset, licence file and `provenance.json` still match the pinned
manifest and hashes without modifying tracked files.

Unit tests in `src/fonts.rs` read these repository assets from disk (the app
never embeds them) and cross-check them against `provenance.json`: inflated
bytes must match the pinned SHA-256 and parse as `FontArc`; each family must
carry real 400/700 weights and upright/italic flags in its OS/2, `head` and
`post` tables; family and subfamily names must match the catalogue; the four
role outlines must differ; and Latin coverage is exercised on every face. A
source guard test asserts that `fonts.rs`, `font_download.rs`, `prefs_ui.rs` and
`text_settings.rs` contain no `include_bytes!`, `include_str!` or `OnceLock`.
Downloader tests inject local fixture transports and cover progress, success,
SHA/length rejection, cleanup, duplicate/unknown keys and worker polling without
network access. An ignored Windows-only smoke test
(`cargo test --offline real_network_downloads_pinned_fonts -- --ignored --nocapture`)
performs real WinHTTP downloads of all seven families from the pinned URLs into
a temporary folder and resolves their four distinct faces locally.
