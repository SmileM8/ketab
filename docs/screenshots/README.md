# Ketab screenshot provenance

These four PNGs are **real frames captured from Ketab 1.4.0's running OpenGL
window**, not mockups or separately drawn UI art. They show the same page in
the Day, Night, Light sepia and Dark sepia reading presets. Only the theme
changes between captures.

## Content shown

Everything inside the book page is original, project-owned demonstration
material created for Ketab:

- **Title and author:** *The Observatory Garden* by “Ketab Demo Library”.
- **Prose:** 1,326 words of original fiction in three chapters
  (`CHAPTERS` in the generator below). No book, web page, lyric, quotation or
  third-party manuscript was used as source material.
- **Cover artwork:** an original geometric twilight observatory with a brass
  lantern and botanical fronds, drawn from primitive shapes.
- **Inline bookplate:** an original geometric observatory-garden plan, also
  drawn from primitive shapes.
- **Generator:** [`tools/gallery/make_demo_book.py`](../../tools/gallery/make_demo_book.py)
  builds the complete deterministic demo EPUB using Pillow. The generated demo
  EPUB is not committed or shipped; only its original text, drawing code and
  the resulting screenshots are in the repository.

No third-party book covers, photographs, illustrations, logos, characters,
scans or document text appear in the screenshots. The app chrome shows Ketab's
own original interface and logo.

The reading text is rendered in **Literata**, a free and open-source typeface
redistributed by Ketab's optional font catalogue under the SIL Open Font
License 1.1 ([verbatim licence](../../assets/fonts/licenses/Literata-OFL.txt),
[font provenance](../../assets/fonts/README.md)). Literata is the only
third-party creative work visible, and its licence expressly permits use and
display. Generic system fonts are not shown in the page.

## Capture conditions

- **Application:** Ketab 1.4.0, development profile; identical UI code and
  rendering path to the release executable. A temporary local capture hook
  requested `ViewportCommand::Screenshot` after warm-up and saved the
  framebuffer; the hook was removed before committing and is not present in
  the source or either distributed executable.
- **Reader:** Flow mode, 2 fitted parallel columns, 80%.
- **Typography:** Literata Regular/Bold/Italic/Bold Italic installed from the
  repository's pinned optional-font assets; 31 pt, line spacing 1.50,
  paragraph spacing 10, letter spacing 0.0.
- **Rendering:** text contrast 45%, no dimmer, no sidebar or popup, default
  window chrome.
- **Start position:** source page 2 (Chapter I, *The Brass Key*); Flow
  continuous layout at canonical reading position.
- **Output:** 1438 × 764 RGBA PNGs straight from Ketab's OpenGL framebuffer
  at 125% Windows display scaling. No compositing, retouching, text replacement
  or screenshot post-processing was applied.

## Files

| Theme | File | Size | SHA-256 |
|-------|------|-----:|---------|
| Day | [`day.png`](day.png) | 445,841 bytes | `e234aace27d466e3bed876f42abab4fde84f25f95f72e1688e6f1741c1ea29a9` |
| Night | [`night.png`](night.png) | 562,031 bytes | `a66ea8a47de4e300ffac00899416fc7124a557519dce86225d0efbd41f1e17bc` |
| Light sepia | [`light-sepia.png`](light-sepia.png) | 747,480 bytes | `b72259844f7d7b50aa4ce3ce160151c05b0ad0a4a9774a9017d5fb1f7d99c157` |
| Dark sepia | [`dark-sepia.png`](dark-sepia.png) | 584,001 bytes | `edce06217c26ffff73dd071c33bb4fb7e088d4fe0d71cb2cd940231edcba4027` |

The screenshots are project documentation under Ketab's PolyForm
Noncommercial License 1.0.0; the Literata font program remains under SIL OFL
1.1.
