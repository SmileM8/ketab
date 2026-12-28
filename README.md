# Ketab

**A fast, lightweight, local-first desktop reader for PDF, EPUB, CBZ/ZIP comics and images**, written in Rust with a custom CPU renderer and an OpenGL presentation layer. Ketab is designed for ordinary and older PCs: no Vulkan/DX12 requirement, no codec pack, no installer, no runtime and no telemetry.

> **Download for Windows:** [Ketab 1.4.0 release](https://github.com/SmileM8/ketab/releases/latest) — a single, sanitized, self-contained `Ketab-1.4.0-windows-x64.exe` (about 6.78 MB). No installer or runtime is needed. The executable contains no books, photographs, personal data, build-machine paths or embedded optional reading-font payloads. You can also build the source yourself with `cargo build --release`.

- **Author and maintainer:** [SmileM8](https://github.com/SmileM8)
- **License:** [PolyForm Noncommercial 1.0.0](LICENSE) — source-available; free for personal and other noncommercial use. Commercial use and resale are not permitted without a separate license from the copyright holder, SmileM8.
- **Language:** Rust (edition 2021)
- **UI / renderer:** `eframe` / `egui` with the `glow` OpenGL backend

## Screenshots

Real frames from Ketab 1.4.0 in Flow mode across the four built-in reading presets. The book shown is **The Observatory Garden**, an original demonstration written and illustrated for Ketab; its prose, cover artwork and bookplate are generated entirely from the project-owned script in [`tools/gallery/make_demo_book.py`](tools/gallery/make_demo_book.py). No third-party book text, photographs, cover art or copyrighted characters appear. The open-source Literata typeface shown is used under the SIL Open Font License from Ketab's optional font catalogue.

| Day | Night |
|:---:|:---:|
| [![Ketab in the Day theme: white paper, blue Flow accent and original Lantern Observatory cover](docs/screenshots/day.png)](docs/screenshots/day.png) | [![Ketab in the Night theme: dark paper with warm amber accent and original cover art](docs/screenshots/night.png)](docs/screenshots/night.png) |
| **Day** — crisp white paper, cool chrome and blue accent | **Night** — charcoal paper with soft warm ink and amber accent |
| **Light sepia** | **Dark sepia** |
| [![Ketab in the Light sepia theme: warm parchment paper, terracotta accent and original cover art](docs/screenshots/light-sepia.png)](docs/screenshots/light-sepia.png) | [![Ketab in the Dark sepia theme: dark walnut paper with amber accent and original cover art](docs/screenshots/dark-sepia.png)](docs/screenshots/dark-sepia.png) |
| **Light sepia** — warm parchment paper with terracotta accent | **Dark sepia** — walnut-dark paper with candlelit amber accent |

[Screenshot provenance, capture settings and checksums](docs/screenshots/README.md)

## Highlights

### Reading and navigation

- **Smooth, crisp zoom** — during a wheel or pinch gesture the current tiles are transformed on screen; about 110 ms after zooming stops, fresh tiles are rasterized at the new scale and swapped in without blank flashes or cross-fading. PDF and EPUB vector text stays sharp at any magnification; raster pages use mip pyramids.
- **Editable zoom percentage** — click the top-bar field, type a number such as `137`, press Enter (or drag it). Range: 1%–51,200%. `+`, `-`, `Reset`, `1:1`, and keyboard shortcuts are also available.
- **Previous / next navigation** — large translucent edge turner buttons appear as soon as the pointer approaches either side of the viewer (a generous zone reaching far into the page edges) and vanish over the middle. Their click area extends beyond the painted pill, so an easy click near the arrow turns the page. Top-bar Prev/Next and Left/Right or PgUp/PgDn are always available.
- **Multi-page view, 1–8 pages** — the bottom-right dial (`− [ n ] + pages`) opens up to eight pages in a responsive grid. Prev/Next moves by the whole batch, so three open pages advance from page 1 to page 4 to page 7. Every pane can be zoomed and panned on its own. Reset fits all pages again.
- **Whole-screen Flow mode (EPUB, 1–8 parallel text blocks)** — a fourth reading mode where there are no page cards, shadows or gaps: the paper-coloured background *is* the page and text fills the screen. In Flow mode the bottom-right dial becomes `− [ n ] + columns`: 1 column stays a continuous scroll, while **2–8 columns become discrete pages** — each screen shows one complete row of columns and is turned as a whole with Prev/Next, Left/Right, PgUp/PgDn, Space, the mouse wheel, swipe keys or the edge buttons. The next row never bleeds into the current page. **Zoom is pure magnification:** Ctrl+wheel/pinch at the cursor and the toolbar zoom controls magnify the same layout around what you are reading, so glyph shapes, line breaks, line spacing and paragraph spacing stay exactly as set in Text settings. Zooming never rebuilds the book layout or clears its cache — only the visible tiles are re-sharpened at the new scale. When magnified, drag or Shift+wheel/trackpad pans across the page; single-column Flow scrolls continuously, while a paged spread pans inside its own row and turns only at its edge (or with the explicit turn controls). Single-column Flow fits at a comfortable 115% by default; multi-column fits at 80% (lower on a narrow screen with many columns). Reset/Fit returns to that fitted scale. Text settings, Contents, notes, bookmarks and search jumps all keep working. Flow is offered for reflowable EPUBs only.
- **Crisp Flow and fixed-page text** — tile scales now use Q16.16 precision and every Flow column is snapped to physical pixels, so each tile maps 1:1 onto screen pixels even on 125%/150% displays and across many tiles. This removes the bilinear softness that previously made Flow text look blurry (and sharpens fixed pages too), with no extra GPU memory or supersampling cost.
- **Single page and continuous Scroll views** — switch with the top bar or `C` (Flow exits to Scroll).
- **Editable, faster scrolling** — the wheel scrolls at 1.8× the original baseline by default; Settings → Reading adjusts it from 0.5× to 4.0×.
- **Scroll zoom keeps your place** — zooming in or out in continuous Scroll view (toolbar buttons, the editable zoom field, keyboard, Ctrl+wheel or pinch) anchors the exact passage under the viewport centre or cursor. At 73% on page 71, zooming out to 58% keeps you on the same lines of page 71 instead of drifting to a later page.
- **Accurate page scrubber** — toggled from the top bar. Only its thumb responds; dragging maps accurately to pages in paged modes and to the real scroll range in Scroll view.
- **Scroll-mode double-click fix** — resets the view size to fit width while keeping the point under the cursor in place; it never jumps to page 1.
- **Fullscreen on/off** — top-bar **Fullscreen / Exit fullscreen** button, `F11`, and `Esc` to leave.
- **Integrated premium title bar** — the native Windows caption bar is replaced by a custom themed 36 pt title bar that is part of Ketab: logo mark, wordmark, document title, and custom minimize, maximize/restore and close buttons with hover/pressed states, plus drag-to-move, double-click maximize and invisible edge/corner resize grips. Its soft gradient ends on the toolbar colour and **no separator is painted anywhere under it**: both the title bar's own rules and egui's default panel separator lines are disabled for the title bar, toolbar and search strip. The whole top chrome reads as one uninterrupted surface. It follows every theme and custom palette, and hides automatically in fullscreen.
- **Collapse the toolbar for a bigger reading view** — the small button at the top-right folds the entire top toolbar away, giving the page more room. Click the same button (now floating below the title bar) or press `Esc` to bring the toolbar back.
- **Refined top toolbar** — grouped rounded capsules, custom vector-drawn icons (no missing-glyph boxes), accent active states, consistent 30 pt heights and a right-pinned utility cluster that stays aligned while the primary controls wrap on narrow windows.
- **Drag & drop and compact built-in file browser** — no native dialog is required to open a book. Open shows a small centred dialog whose path field and listing are bounded to the dialog width, so the title bar and its Close button never run off the right edge, even on the minimum-size window with a very long folder path.

### Formats

| Format | Extensions | Support |
|--------|------------|---------|
| PDF | `.pdf` | Glyph-outline text, images, stencil masks, paths, Type1/CFF/TrueType/CID fonts, page rotation, RC4/AES-128/AES-256 with empty user/owner password, outline TOC, text search |
| EPUB | `.epub` | Reflowable text with real fonts, illustrations, SVG-wrapped covers, EPUB2 NCX / EPUB3 nav TOC, cover metadata discovery, text search |
| Comics | `.cbz`, `.zip` | Natural page order, nested folders, mixed page sizes, WebP/PNG/JPG/GIF/TIFF pages, transparent pages composited on white |
| Images | `.jpg .jpeg .jpe .jfif .png .apng .webp .gif .bmp .tif .tiff .tga .dds .hdr .ico .pnm .ppm .pgm .pbm .avif .heic .heif .jxl` | Open as a one-page book |
| Folders | any directory | Every supported image becomes a page, sorted naturally |

Formats are sniffed by content as well as extension. On Windows, other formats supported by an installed Windows Imaging Component codec (AVIF, HEIC, JXL, some camera raw formats, …) are decoded through WIC without bundling codec DLLs.

### EPUB images

- Covers declared through `<meta name="cover">`, EPUB3 `properties="cover-image"`, guide references or safe fallbacks are located and drawn from page 1.
- SVG-wrapped images (`<svg:image xlink:href=…>`), namespaced tags, self-closing tags and intrinsic width/height are handled.
- Inline images are centered blocks that preserve aspect ratio and a sensible size: tiny decorative rules stay small, publisher logos stay modest, and ordinary illustrations are not stretched to the full text width or blown up beyond a modest cap.
- Each referenced image is decoded at most once per open; a missing or broken image never discards the chapter.

### Themes, dimming, typography and fonts

- **Themes:** Day, Night, Light sepia, Dark sepia and **Custom**.
- **Custom colours:** eight live colour pickers (app background, panels, cards, chrome text, muted text, accent, page paper, page ink). Editing a colour switches to Custom; selecting Custom from a preset starts from that preset's look.
- PDF and EPUB text, paper and vector shapes are rasterized directly in the active palette; embedded photographs keep their original colours. Changing the palette invalidates cached tiles automatically.
- **Window dimmer:** 0–75% dims the **entire Ketab window together** — title bar, toolbar, sidebars, dialogs and reading page — with one translucent layer over the whole app, so no bright frame is left around a dimmed page. 0% turns it off. It is paint-only and never blocks clicks, scrolling or window controls.
- **Text contrast:** Settings → Appearance has a **Text contrast** slider from 0% to 100% (default 0%, the original look). Raising it moves neutral book ink towards pure black on light papers and pure white on dark papers, keeping the theme's paper colour and warm sepia untouched. Both solid glyph cores and neutral antialiased edges gain separation, so text looks crisper and more accurate without changing font weight or spacing. Coloured artwork, tinted fills and photographs are left alone; genuinely neutral headings still strengthen with body text. The setting is saved with your preferences and refreshes the visible tiles automatically without reflowing or moving the page.
- **EPUB typography:** font family (Serif, Sans Serif, Monospace, seven optional downloadable reading fonts, or imported fonts), font size, line spacing, letter spacing and paragraph spacing. Changes reflow the current EPUB after a short pause while **keeping the exact passage you were reading under your eyes** in Single, Scroll and Flow modes — the reader no longer loses their line when font size or spacing changes. PDF pages keep their original layout.
- **Dedicated Text settings window:** the **Text settings** button beside Settings opens a compact popup (about 370 pt wide) with font family, font size, line spacing, letter spacing, paragraph spacing and a **Flow padding** control. As you pause or release a slider the book behind reflows live so you can judge comfort directly. A **Fade window** slider now spans **10–100%** (default 94%): at low values every part of the popup — background, title, text, controls, border and shadow — fades until it is almost invisible and the page behind shows through. Clicking anywhere outside the popup closes it automatically (clicks inside and in the font dropdown keep it open). Reset text restores comfortable defaults while keeping imported fonts.
- **Flow padding — from comfortable margins to true edge-to-edge text:** the Text settings popup's **Flow padding** slider runs from 100% (default, the original comfortable layout) down to **0%**, and now works for **every Flow column count, not just single-column Flow**, on all four outer sides. Lowering it progressively shrinks the outer left/right margins and the top/bottom margins while relaxing the readable-column width cap, so columns grow wider and the screen is used more fully. At **0%** there is zero outer padding: the first column starts flush at the left and top edges and the last column reaches the right and bottom edges — text spans the complete reader viewport. Internal gutters between parallel columns and gaps between consecutive single-column pages remain fixed so columns never run into one another. Dragging the slider reflows all Flow layouts live while preserving the canonical passage, source page and custom zoom; Reset/Fit returns to the fitted edge-to-edge camera. The setting is saved as a percentage and applies immediately when switching between 1 and multiple columns.
- **Optional downloadable reading fonts — light app, offline once installed:** seven popular open-source families are available on demand. **They are not embedded in the executable**: Ketab ships only their names, descriptions, expected sizes and SHA-256 digests (a few kilobytes), so the release program stays near its original size. Pick an optional family from either font selector (it is marked **“Family — download”** until installed) or use the catalogue in Settings → Reading. Ketab downloads the four faces of that family once from Ketab's immutable public asset commit over HTTPS, verifies each face's exact length, SHA-256 digest and font validity, and only then installs it atomically in your data folder. From then on the family works completely offline, appears by its plain name in both selectors, and can be removed at any time. Serif readers get **Lora**, **Literata**, **EB Garamond** and **Merriweather**; sans-serif readers get **Inter**, **Open Sans** and **Atkinson Hyperlegible** (designed by the Braille Institute for high legibility). Every family carries four distinct static faces — regular, bold, italic and bold italic — so `<b>`, `<i>`, `<b><i>` and headings render with the designers' real weights and italics instead of synthesised styles.

  | Family | Style | Reading character |
  |--------|-------|-------------------|
  | Lora | Serif | Contemporary serif with calligraphic warmth |
  | Literata | Serif | Long-form reading serif designed for screens |
  | EB Garamond | Serif | Graceful old-style Garamond revival |
  | Merriweather | Serif | Sturdy screen serif with a generous x-height |
  | Inter | Sans Serif | Crisp, versatile sans tuned for screens |
  | Open Sans | Sans Serif | Friendly humanist sans with open letterforms |
  | Atkinson Hyperlegible | Sans Serif | High-clarity sans built for low-vision readers |

  - **In both font drop-downs:** downloaded families appear as selectable names; a family still downloading shows its percentage; an uninstalled family reads **“Family — download”**. Clicking an uninstalled or downloading family starts (or joins) its download and selects it automatically when installation succeeds, then reflows the current EPUB through the normal typography path. Clicking an installed family behaves like any other font.
  - **In Settings → Reading:** an **Optional reading fonts** catalogue lists every family with its style, reading character, download size and current state — **Not downloaded**, **Downloading…** with a progress bar, or **Installed**. Each row has a **Download** button or, once installed, a **Remove** button. Downloading from here only installs the family; it does not disturb the book you are reading.
  - **Safe downloads:** downloads run on detached background threads and never block reading or drawing. Duplicate requests for the same family are ignored while a worker is active. A failed, interrupted, oversized, truncated or tampered download is rejected before installation, leaves the current font and settings untouched, reports a clear error in the active window and cleans up its staging files. Removing the family that is currently selected falls back to generic **Serif** and reflows the EPUB; removing any other downloaded family leaves the current book untouched. On Windows the downloader uses the operating system's WinHTTP/Schannel stack (no bundled TLS library). Automatic download is currently unavailable on non-Windows systems, where Ketab reports a clear message; imported custom fonts continue to work everywhere.
  - **On disk:** downloaded faces live under `%APPDATA%\Ketab\fonts\optional\<key>\<role>.deflate` (or the equivalent `KETAB_DATA_DIR` folder) with a small `.installed` marker written last. They add about **3.8 MB** in total to your data folder if you install all seven families (120 KB–1.2 MB per family); nothing is added to the executable for them. The generic Serif/Sans Serif/Monospace choices keep using system fonts exactly as before, and `serif` remains the default.
- **User fonts:** add `.ttf` or `.otf` files (up to 48 MB). Each font is validated, copied into Ketab's data folder, and listed in the font selector (after the optional families, under **Your fonts**). A custom font still uses its single face for every role. Custom fonts can be removed from the same panel. Imported fonts with their own ids are never confused with optional keys; a custom entry whose id matches an optional key (for example `lora`) is selected only through its explicit `custom:lora` reference.

### Text search

- **In-document search** (`Search` or `Ctrl+F`) for EPUB and PDF. Enter/Find shows all matches; the current match is highlighted and jumped to. Next/Enter/F3 and Previous/Shift+Enter/Shift+F3 cycle through matches with wrapping. The bar reports `N of M` or `No matches`.
- EPUB search is case-insensitive and matches words and phrases across line breaks using actual laid-out word rectangles.
- PDF search extracts real text using `/ToUnicode`, standard encodings, CID fonts, ligatures and page rotations; highlight rectangles align with display pages, including rotated ones.
- **Library search** filters by book title or author.

### Contents, notes and bookmarks

- **Contents tab:** EPUB (NCX / EPUB3 nav) and PDF outlines (`/Outlines`, nested entries, named destinations when available), with click-to-jump.
- **Notes tab:** a note attached to the current page, autosaved shortly after typing and listed under “All notes in this book” with jump links and delete buttons. Marked pages show a small note icon.
- **Bookmarks tab:** bookmark or unbookmark the current page, see a ribbon marker on bookmarked pages, jump to bookmarks, and remove them.
- **Notes and bookmarks remember your text settings:** each EPUB note/bookmark saves the typography used when it was created plus a typography-independent semantic passage token. Clicking it later restores those font/spacing settings, reflows if necessary, and lands precisely on the saved passage — even after you have changed font size or spacing in the meantime. Legacy page-only notes/bookmarks still work.
- Notes and bookmarks are saved per document by canonical path and work even with the library disabled.

### Optional library

The library is **off by default** to keep the reader light. Open **Library** and choose “Enable library”, or use Settings → Library. When disabled, no catalogue or cover data is loaded.

- Cascading sidebar: **All**, **Recently Read**, **Favorites**, collapsible **Categories** with counts and delete buttons, **+ Add new category**, **Read**, **Deleted**.
- Responsive card grid with covers, titles, and authors in a lighter style (“Unknown author” fallback). Deleted entries are soft-deleted and can be restored.
- Cover thumbnails are generated lazily on one background worker, cached as 240×360 PNGs, served from an LRU texture cache; only visible cards are drawn.
- Search by title or author (all whitespace-separated words must match).
- Right-click a card for Open, Favorite, **Add to Read / Remove from Read**, category membership, Move to Deleted/Restore, and Remove from library.
- **Read is explicit:** a book is marked as read only when you right-click it and choose **Add to Read**. Opening a book or reaching its last page never adds it to Read automatically. Reading progress, last-read time and favorites are saved automatically.
- **Import / Export** uses a portable, human-readable `.ketablib.json` envelope containing metadata, categories, reading state and available cover PNGs (base64). Import merges by id/canonical path, unions categories, keeps newer progress and never drops unmentioned books. Invalid files leave the library unchanged.
- Removing an entry from the library **never deletes the book file**.

## Controls

| Input | Action |
|-------|--------|
| Mouse wheel (single / multi-page) | Zoom at the cursor |
| Wheel (Scroll, or single-column Flow) | Scroll the column at the configured speed |
| Wheel (paged Flow, 2–8 columns) | Turn one whole screen at the fitted scale; when magnified, first pan vertically inside the current row, then turn at its edge |
| Ctrl + wheel or pinch | Zoom at the cursor; Flow magnifies the same laid-out text and keeps the point under the cursor fixed |
| Shift + wheel / horizontal trackpad | Pan sideways when magnified in Flow |
| Drag | Pan; Scroll and single-column Flow scroll the strip (both axes when magnified); paged Flow pans only its active spread and never reveals another row |
| Double-click | Reset / fit view. In Scroll view keeps the page point under the cursor; in Flow returns to the fitted zoom (115% single column, 80% multi-column) around the reading position without rebuilding text |
| `+` / `-` | Zoom in / out |
| Zoom field | Click, type percentage, Enter (Esc cancels); drag also works |
| `0` or `R` | Reset fit (all panes in multi-page view) |
| `1` | 100% |
| `F` / `W` | Fit page / fit width (in Flow, return to default flow zoom) |
| `C` | Toggle Single ↔ Scroll (leaves multi-page view; from Flow enters Scroll) |
| `←` `→`, PgUp/PgDn, Space | Previous/next page, batch, screen or whole Flow spread; scroll in Scroll view and single-column Flow |
| `Home` / `End` | First / last page (or first/last text position in Flow) |
| `O` / `Ctrl+O` | Open file browser (drag & drop also works) |
| `Ctrl+F` | Find in document |
| Enter / F3, Shift+Enter / Shift+F3 | Next / previous match |
| Contents / Notes / Bookmarks buttons | Open the document sidebar tabs |
| Text settings button | Open the compact, fade-able typography popup |
| Collapse toolbar button (top-right) | Hide the top toolbar for a larger reading view; the same button or `Esc` restores it |
| Near left/right edges | Large edge turners fade in from far in advance; click the pill or just beside it to turn page/screen. The scrubber thumb keeps priority |
| Scrubber button | Show/hide page scrubber; drag its thumb only |
| Fullscreen button / `F11` | Turn fullscreen on/off; `Esc` exits fullscreen or closes dialogs |
| `Ctrl+,` | Open Settings |
| Drag & drop | Open a dropped file in the reader |

The custom title bar sits above the primary controls, which wrap inside the left side of the first row while the reading tools wrap on the second row. The small utility cluster (Library, Text settings, Settings, Help and Collapse) stays pinned to the top-right, and the app remains usable at its minimum window size (560×420).

## Performance and older PCs

- **Stable tile cache:** tiles are keyed by document epoch, page, render scale and tile coordinates. Zooming keeps the previous/coarser layer visible underneath until target tiles arrive. Only visible tiles are requested, nearest the viewport center first; stale queued jobs are discarded when the target scale changes.
- **Bounded memory:** LRU texture budgets are approximately 25 MB (Low memory), 51 MB (Balanced) and 74 MB (Quality) for 256×256 RGBA tiles. Decoded raster pages are cached in a count-limited cache with mip pyramids.
- **Faster sampling:** the bilinear/mip sampler has a 100% copy fast path and a compact integer-friendly path. The included dev-profile benchmark (`cargo test --offline decode::tests::perf_ -- --nocapture`) measured bilinear `sample_into` at 150% at ~0.35 ms per 256×256 tile versus ~1.85 ms for the original floating-point reference, and `halve` on 2048×2048 at ~2.65 ms versus ~22.24 ms. Timings depend on your CPU and are printed by the test.
- **Flow zoom does no layout work:** the whole-book column layout is built only when the viewport, column count, Flow padding or typography really changes. A zoom gesture moves a camera over that immutable layout: it does not re-break a single line, does not bump the tile epoch and does not throw away cached textures or queued jobs. The existing tile scale slot keeps the previous scale stretched under the gesture, then re-rasterizes only visible tiles from the same cached vector scenes at the new scale. Whole-layout rebalancing on structural changes still takes only a few milliseconds; panning and zooming magnified pages request only the viewport slice, never offscreen tiles from the rest of the spread or book. Magnification is bounded to 0.25×–16× of the fitted scale for every column count.
- **Unified scroll zoom anchoring:** toolbar/field zoom in Scroll view converts the viewport centre to page coordinates before changing scale, adjusts the scroll offset to keep that point fixed, and updates the current page from the same anchor. There is no jump to a different page when pages become shorter or taller.
- **Sidebar-safe Reset zoom and Contents navigation:** Scroll-mode Fit Width is tied to the full reader window rather than the temporary width left beside Contents/Notes. Opening or closing the sidebar therefore never changes the Reset zoom, and a Contents jump to a chapter stays on that chapter when the sidebar closes. Fit-driven changes from real window resizes or toolbar collapse still re-project the same passage under the viewport centre.
- **Typographic anchoring:** EPUB notes, bookmarks and live typography changes use canonical word/image tokens (`w:<word>:<offset>` / `i:<image>`) that survive pagination, font changes and Flow reflow; lookups use lazy indexes and binary search with no extra layout pass.
- **Optional fonts keep the executable light:** no optional reading-font bytes are embedded in the program (only egui's small built-in interface glyph set remains for the surrounding chrome); the sanitized Windows release build measured **6,782,464 bytes (about 6.78 MB / 6.47 MiB)** — down from 10,635,264 bytes (about 10.64 MB) when the reading fonts were bundled — including the catalogue metadata and the small WinHTTP downloader. A family is fetched only when you explicitly request it: its 28 static faces are stored in the repository as raw-DEFLATE assets totalling **3,947,329 bytes (3.76 MiB)** versus 8,265,972 bytes of raw TTF, so downloading all seven families transfers about 3.8 MB. Installed faces are read from local verified `.deflate` files, inflated and parsed once on first selection, and cached as decoded `FontArc`s for the session; later selection changes only clone cached handles (reference-count bumps) with no decompression, no disk I/O and no network access. In the final dev-profile live-network smoke test, first local verification and decode after installation cost about **9–43 ms per family** (SHA-256 verification, inflate and parse; timings vary with CPU, load and build), and warming all seven cached families back up took under 1 ms. A failed or missing file is never cached. Decoded faces remain in memory only for families actually used (0.2–2.5 MB for one family, at most ~7.9 MB raw if every family is visited). Generic Serif/Sans Serif/Monospace still come from the system-font cache. Run `cargo test --offline real_network_downloads_pinned_fonts -- --ignored --nocapture` to verify all pinned download URLs, SHA-256 checks, WinHTTP and local resolution end to end.
- **Settings → Performance:**
  - **Automatic** — selects the low-memory profile on machines with 2 or fewer logical CPUs or ≤4 GB RAM; otherwise balanced.
  - **Low memory (older PCs)** — one render worker, smaller tile/page caches, decoded image edge limit 4096 px, pyramid depth 8.
  - **Quality (fast PCs)** — more workers and larger caches, edge limit 8192 px, pyramid depth 12.
  - Changing the profile reloads the current document with the new limits.
- **Compatibility profile:** `ketab.exe --safe-mode` (also `KETAB_SAFE_MODE=1`; `KETAB_SOFTWARE_GL=1` is accepted as an alias) forces the low-memory profile for that run without saving over your settings. OpenGL selection stays on eframe's “prefer hardware, fall back to software” path. eframe requires OpenGL 3.1+; Windows' built-in generic software OpenGL is only 1.1, so for GPUs without OpenGL 3.1 support place a Mesa OpenGL 3.1+ software `opengl32.dll` beside the executable, where it will be loaded automatically. If no suitable context can be created, Ketab shows an explanatory dialog.

## Build

### Requirements

- A standard Rust toolchain (stable, edition 2021).
- **Windows:** the Windows SDK (`rc.exe`) so `build.rs` can embed the icon and version metadata via `winresource`. `rc.exe` is found automatically from `RC_PATH`, `WindowsSdkVerBinPath`, a standard Windows Kits installation, or `PATH`.
- **Linux / macOS:** only the Rust toolchain; the Windows resource build step is skipped.

```sh
cargo build --release
```

The executable is written to `target/release/ketab.exe` on Windows (or `target/release/ketab` elsewhere). Source builds on Windows embed `distro/ketab.ico` (16–256 px) and version metadata, so Explorer, shortcuts and the taskbar show the Ketab mark. The same vector mark is used in the app and for the window icon.

### Sanitized Windows release

For a redistributable build, run the release wrapper from the repository root:

```powershell
pwsh tools/release/build_sanitized.ps1
```

It remaps the maintainer's home directory and checkout path out of Rust panic locations and generated bindings before compiling, then writes `release-artifacts/Ketab-<version>-windows-x64.exe` and prints its size and SHA-256. The published 1.4.0 executable was built this way: **6,782,464 bytes**, SHA-256 `098fdd1e30353da8a412aa5cdc31b0c6453c8d6032cdb923b19b014ea70597c7`. Its embedded path strings use only neutral remapped prefixes such as `build-home` and `ketab`, and it contains no username, checkout path, private test data, book content, screenshot data or optional reading-font payload.

No packaged binary or release artifact is committed to this repository.

## Test

```sh
cargo test
```

The suite runs without any third-party books or files from anyone's computer. All fixtures needed by the tests are original and synthetic:

- `tests/fixtures/sample.pdf` — a two-page placeholder PDF.
- `tests/fixtures/sample.epub` — *The Lantern Atlas*, a small generated EPUB with a generated geometric cover, navigation document, seven chapters of neutral original prose and placeholder metadata.

Regenerate them with `python tests/fixtures/make_fixtures.py` (requires Pillow). Synthetic EPUB packages are also built inside the EPUB tests themselves.

Optional extra coverage for a real-world PDF is available locally without changing the tests:

```sh
KETAB_TEST_PDF=/path/to/your.pdf cargo test
```

(On PowerShell: `$env:KETAB_TEST_PDF = 'C:\path\to\file.pdf'; cargo test`.) These optional checks skip cleanly when the variable is unset.

## Command line

```text
ketab.exe [file]                       open a file or folder in the viewer
ketab.exe --safe-mode [file]           low-memory / compatibility profile for this run
ketab.exe --info book.epub             title, author, page count, TOC entries, page sizes
ketab.exe --search book.pdf "phrase"   matching pages and short previews
ketab.exe --render book.pdf 3 2.0 out.png
ketab.exe --tile book.pdf 3 0 0 256 256 2 tile.png
ketab.exe --icon ketab.ico             regenerate the multi-size application icon
```

## Where data is stored

Default: `%APPDATA%\Ketab` on Windows; `$XDG_CONFIG_HOME/ketab` or `~/.config/ketab` elsewhere. Set `KETAB_DATA_DIR` to use a different or portable folder.

| File / folder | Purpose |
|---------------|---------|
| `settings.json` | Theme and custom colours, whole-window dimmer, text contrast, scroll speed, pages per view, Flow columns and outer padding, typography and downloadable/imported fonts, library opt-in, performance profile, scrubber visibility |
| `annotations.json` | Per-document page notes and page bookmarks |
| `library.json` | Optional library catalogue, categories, flags and reading progress |
| `covers/<id>.png` | Lazy 240×360 cover thumbnails |
| `fonts/<id>.ttf/.otf` | Imported custom fonts |
| `fonts/optional/<key>/<role>.deflate` + `.installed` | Optional reading fonts downloaded on demand via Settings or a font selector; verified raw-DEFLATE face containers and the marker written last by an atomic install. Removing them (or using **Remove**) returns the family to Not downloaded. |

Writes are atomic where the filesystem permits. Loading tolerates missing or unknown fields and corrupt files. Settings and library files are plain JSON. Ketab is local-first: reading, search, notes, the library, generic fonts and custom fonts never use the network. The only network activity is an optional-font download explicitly started by the user, from the pinned HTTPS asset commit listed below. If a selected optional family's files are missing or fail verification, Ketab renders generic Serif with an explanatory current-font label (for example `Serif (Lora not downloaded)`); the optional key stays saved so the family resumes as soon as it is installed.

## Project layout

```text
src/
  main.rs         entry point, CLI helpers, window creation, safe mode
  app.rs          reader shell: toolbar, viewer, tiles, input, library hookup
  book.rs         unified document model over PDF/EPUB/comics/images
  tiles.rs        tile job pool and scheduling
  decode.rs       image decoding, mip pyramids and sampling
  raster.rs       CPU rasterizer (paths, fills, images, blending)
  pdf/            PDF parser, fonts, content interpreter, search, outlines
  epub.rs         EPUB package parsing, fixed-page layout, whole-book Flow column layout, images, TOC and search
  theme.rs        colour themes, contrast-aware render palette and WCAG luminance helpers
  settings.rs     persistent settings (theme, dimmer, text contrast, Flow columns/padding, typography, performance) and data paths
  fonts.rs        font catalogue: generic system families, small optional-font metadata with pinned sizes/SHA-256, verified local store and decoded-face cache, custom font import
  font_download.rs on-demand downloader: validation/atomic staging core, duplicate-safe detached workers, Windows WinHTTP/Schannel transport
  library.rs      optional library backend, persistence, export/import
  library_ui.rs   library sidebar, virtualised card grid, lazy covers
  annotations.rs  per-document notes and bookmarks storage
  doc_panel.rs    Contents / Notes / Bookmarks sidebar
  controls.rs     editable zoom field, pages dial, scrubber, nav buttons
  ui_kit.rs       theme-aware toolbar buttons, capsules and 28 vector icons
  text_settings.rs compact 10–100% fade-able typography + Flow padding popup
  title_bar.rs    seamless custom themed title bar and resize grips
  prefs_ui.rs     Settings window
  dialogs.rs      native Windows file dialogs
  logo.rs         vector mark, window icon and multi-size ICO writer
  search.rs       shared search hit/preview helpers
  toc.rs          shared table-of-contents entry type
  util.rs         LRU cache, natural sort, path helpers
  zip.rs          streaming ZIP reader
build.rs          Windows icon/version resource embedding
assets/fonts/     controlled download source: raw-DEFLATE reading-font faces served from a pinned public commit, verbatim OFL licence texts, provenance and format notes (not compiled into Ketab)
tools/fonts/      maintenance-only asset generator and pinned upstream manifest (never run by cargo)
tools/gallery/    original demonstration-book generator used for README screenshots
tools/release/    sanitized Windows release wrapper (path remapping and versioned artifact)
docs/screenshots/ real Ketab theme screenshots, provenance and SHA-256 checksums
distro/
  ketab.ico       generated multi-size application icon used by build.rs
tests/fixtures/   original synthetic test documents and generator
```

## Scope and limitations

- Typography controls reflow **EPUB** only. PDF, CBZ and image pages keep their fixed layout; replacing PDF fonts would break page geometry.
- **Flow mode** applies to reflowable EPUB books. Its columns are left-aligned without hyphenation. The layout is reflowed only when the viewport shape, column count, Flow padding or text settings change — never when zooming. Pure magnification scales glyphs, line spacing, paragraph gaps and gutters together, keeps wrapping identical, and leaves the canonical reading position and displayed source page stable; Reset/Fit returns to the fitted scale. Flow padding controls outer margins on all four sides for every column count: at 0% text spans the full viewport between its edges. Internal column gutters and row gaps are structural and stay fixed, so at 0% adjacent parallel columns still have their normal separating gutter. With 2–8 columns Flow is paged: each fitted screen is one complete row and turns as a whole (mouse wheel, Left/Right, PgUp/PgDn, Space, top-bar Prev/Next or edge buttons), and adjacent rows are never drawn together. When magnified beyond fit, drag or the wheel scrolls inside the active row to reach every column and line before turning. In Flow, search and Contents jumps bring the matching source page/screen/column into view, but search highlight rectangles and note/bookmark edge markers are drawn only in fixed-page and Scroll modes (the sidebar lists and jumps still work).
- PDF search depends on embedded text / Unicode maps. Type3 fonts and two-byte CID fonts without `/ToUnicode` or a recognized Unicode encoding are not searchable; scanned image PDFs require OCR, which Ketab does not include. Matches are within visual lines; phrases split across a line break or end-of-line hyphenation are not joined. Reading order is baseline/direction based, not full multi-column analysis.
- In-document search applies to EPUB and PDF; comics and standalone images have no text layer.
- Notes and bookmarks are stored by document path and page index plus, for EPUB, a saved typography snapshot and semantic anchor; returning to a marked passage restores the saved typography and relocates the passage. Moving or renaming a document can still make its old path key point at the previous location. In Flow mode the displayed source page follows the passage near the reading focus line and is approximate at column boundaries.
- The custom title bar replaces native window decorations on all platforms. Windows remains opaque with square outer corners (no transparent-window artifacts); dragging, double-click maximize/restore, caption buttons and edge/corner resize grips are provided by the app.
- Library progress is page-based. Import merges by id/canonical path; files moved to a different path show as missing until re-added. Export embeds covers that are already cached; missing covers regenerate lazily after import.
- Native file dialogs (Add books, Import/Export library, Add font) are Windows dialogs. The main Open browser and drag-and-drop are cross-platform.
- Kernel/OS-level features such as PDF encryption support only empty user/owner passwords. Unsupported or corrupt files produce an error instead of crashing; some malformed or exotic documents may render incompletely.
- **Optional font coverage, network and storage:** the seven optional families target Latin reading. All cover basic Latin, Western European accents and common typographic punctuation. EB Garamond and Open Sans cover all of Latin Extended-A; Lora, Literata, Merriweather and Inter omit only one or two rare letters, while Atkinson Hyperlegible covers 84 of 128 Latin Extended-A letters (Latin-1 is complete) and has no Cyrillic. The other six include at least 94 of the 96 basic Cyrillic letters; Greek is only partial in Inter, EB Garamond, Literata and Open Sans and effectively absent from the rest. None covers Arabic, Persian, Hebrew, Devanagari or CJK — import a custom font for those scripts. Optional faces are compressed static fonts downloaded on demand: they add nothing to the executable and about 3.8 MB to the data folder for all seven families, and are not subsetted, so every glyph in the upstream font is preserved. Internet is needed once per downloaded family; after installation, resolving and rendering it is entirely local. Automatic download uses Windows WinHTTP/Schannel and is currently Windows-only (non-Windows builds show an unsupported message and keep custom font import). Full coverage numbers, hashes, licences and the pinned download source are in [assets/fonts/README.md](assets/fonts/README.md).

## Optional font licences and credits

The optional reading fonts are unmodified upstream static TrueType files, compressed into raw-DEFLATE containers without changing the font programs, redistributed under the [SIL Open Font License, Version 1.1](https://openfontlicense.org/). They are separate works: Ketab's own PolyForm Noncommercial licence does not apply to these font programs. Runtime downloads are served only from Ketab's immutable public commit `dfd7dd4d2551efd9bc9ecb652f75bce7b787c144` at `https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts/`. The verbatim upstream licence texts are also committed under [`assets/fonts/licenses/`](assets/fonts/licenses/):

| Family | Upstream project (pinned revision) | Licence |
|--------|-------------------------------------|---------|
| Lora | [Cyreal / Lora-Cyrillic](https://github.com/cyrealtype/Lora-Cyrillic) @ `2d53b449` | [OFL 1.1](assets/fonts/licenses/Lora-OFL.txt) |
| Literata | [Google Fonts / Literata](https://github.com/googlefonts/literata) @ `0c2761b7` | [OFL 1.1](assets/fonts/licenses/Literata-OFL.txt) |
| EB Garamond | [EB Garamond Project](https://github.com/octaviopardo/EBGaramond12) @ `106a4a6d` | [OFL 1.1](assets/fonts/licenses/EBGaramond-OFL.txt) |
| Merriweather | [Sorkin Type / Merriweather](https://github.com/SorkinType/Merriweather) @ `4481226b` | [OFL 1.1](assets/fonts/licenses/Merriweather-OFL.txt) |
| Inter | [Rasmus Andersson / Inter](https://github.com/rsms/inter) release `v4.1` | [OFL 1.1](assets/fonts/licenses/Inter-OFL.txt) |
| Open Sans | [Google Fonts / Open Sans](https://github.com/googlefonts/opensans) @ `6cbc400d` | [OFL 1.1](assets/fonts/licenses/OpenSans-OFL.txt) |
| Atkinson Hyperlegible | [Braille Institute / Google Fonts](https://github.com/google/fonts) @ `d50d12f1` | [OFL 1.1](assets/fonts/licenses/AtkinsonHyperlegible-OFL.txt) |

Exact upstream URLs, archive members, full commit hashes and SHA-256 digests for every raw and compressed face are recorded in [`assets/fonts/provenance.json`](assets/fonts/provenance.json), with copyright lines at the top of each licence file. Asset format, coverage tables and regeneration/audit instructions are in [`assets/fonts/README.md`](assets/fonts/README.md). The repository assets are regenerated only by the maintenance script `tools/fonts/build_fonts.py` when explicitly run by a maintainer — never by Cargo. At runtime, Ketab downloads only the pre-built compressed containers for the specific optional family the user asks for.

## Author

Created and maintained by **SmileM8**.

## License

Copyright © 2026 **SmileM8**. All rights not expressly granted are reserved.

Ketab is source-available under the [PolyForm Noncommercial License 1.0.0](LICENSE), not an open-source license. The full terms are in [LICENSE](LICENSE).

- **Allowed without a separate license:** personal use for research, personal study, private entertainment, hobby projects and similar noncommercial purposes; use by charities, educational institutions, public research organizations, public safety or health organizations, environmental protection organizations and government institutions, as defined in the license.
- **Not allowed:** selling Ketab or any modified version, charging for access to it, or using it in a commercial product or paid service. Commercial use requires a separate written commercial license.
- **Commercial rights:** the copyright holder, **SmileM8**, retains the exclusive right to commercially license and exploit Ketab. No one else may sell it or represent themselves as authorised to do so.
