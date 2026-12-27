# Ketab

**A fast, lightweight, local-first desktop reader for PDF, EPUB, CBZ/ZIP comics and images**, written in Rust with a custom CPU renderer and an OpenGL presentation layer. Ketab is designed for ordinary and older PCs: no Vulkan/DX12 requirement, no codec pack, no installer, no runtime and no telemetry.

> **Project status:** source repository only — no packaged binaries or releases are published yet. Build it yourself with `cargo build --release`.

- **Author and maintainer:** [SmileM8](https://github.com/SmileM8)
- **License:** [PolyForm Noncommercial 1.0.0](LICENSE) — source-available; free for personal and other noncommercial use. Commercial use and resale are not permitted without a separate license from the copyright holder, SmileM8.
- **Language:** Rust (edition 2021)
- **UI / renderer:** `eframe` / `egui` with the `glow` OpenGL backend

## Highlights

### Reading and navigation

- **Smooth, crisp zoom** — during a wheel or pinch gesture the current tiles are transformed on screen; about 110 ms after zooming stops, fresh tiles are rasterized at the new scale and swapped in without blank flashes or cross-fading. PDF and EPUB vector text stays sharp at any magnification; raster pages use mip pyramids.
- **Editable zoom percentage** — click the top-bar field, type a number such as `137`, press Enter (or drag it). Range: 1%–51,200%. `+`, `-`, `Reset`, `1:1`, and keyboard shortcuts are also available.
- **Previous / next navigation** — edge turner buttons on the left and right of the viewer appear only when the pointer comes near them and vanish when it moves away. Top-bar Prev/Next and Left/Right or PgUp/PgDn are always available.
- **Multi-page view, 1–8 pages** — the bottom-right dial (`− [ n ] + pages`) opens up to eight pages in a responsive grid. Prev/Next moves by the whole batch, so three open pages advance from page 1 to page 4 to page 7. Every pane can be zoomed and panned on its own. Reset fits all pages again.
- **Whole-screen Flow mode (EPUB, 1–8 parallel text blocks)** — a fourth reading mode where there are no page cards, shadows or gaps: the paper-coloured background *is* the page and text fills the screen. In Flow mode the bottom-right dial becomes `− [ n ] + columns`: 1–8 reflow the entire book into parallel text columns side by side. Wheel/drag scrolls continuously through the columns; Ctrl+wheel or pinch and the zoom controls reflow around the passage you are reading. Text settings, Contents, notes, bookmarks and search jumps all keep working. Flow is offered for reflowable EPUBs only.
- **Single page and continuous Scroll views** — switch with the top bar or `C` (Flow exits to Scroll).
- **Editable, faster scrolling** — the wheel scrolls at 1.8× the original baseline by default; Settings → Reading adjusts it from 0.5× to 4.0×.
- **Scroll zoom keeps your place** — zooming in or out in continuous Scroll view (toolbar buttons, the editable zoom field, keyboard, Ctrl+wheel or pinch) anchors the exact passage under the viewport centre or cursor. At 73% on page 71, zooming out to 58% keeps you on the same lines of page 71 instead of drifting to a later page.
- **Accurate page scrubber** — toggled from the top bar. Only its thumb responds; dragging maps accurately to pages in paged modes and to the real scroll range in Scroll view.
- **Scroll-mode double-click fix** — resets the view size to fit width while keeping the point under the cursor in place; it never jumps to page 1.
- **Fullscreen on/off** — top-bar **Fullscreen / Exit fullscreen** button, `F11`, and `Esc` to leave.
- **Collapse the toolbar for a bigger reading view** — the small button at the top-right folds the entire top toolbar away, giving the page more room. Click the same button (now floating at the top-right) or press `Esc` to bring the toolbar back.
- **Refined top toolbar** — grouped rounded capsules, custom vector-drawn icons (no missing-glyph boxes), accent active states, consistent 30 pt heights and a right-pinned utility cluster that stays aligned while the primary controls wrap on narrow windows.
- **Drag & drop and built-in file browser** — no native dialog is required to open a book.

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
- **Reading dimmer:** 0–75% dims the reading area below the toolbar.
- **EPUB typography:** font family (Serif, Sans Serif, Monospace, or imported fonts), font size, line spacing, letter spacing and paragraph spacing. Changes reflow the current EPUB after a short pause while preserving relative reading position. PDF pages keep their original layout.
- **Dedicated Text settings window:** the **Text settings** button beside Settings opens a compact popup (about 370 pt wide) with font family, font size, line spacing, letter spacing and paragraph spacing. As you pause or release a slider the book behind reflows live so you can judge comfort directly. A **Fade window** slider (45–100%, default 94%) makes the popup translucent, and Reset text restores comfortable defaults while keeping imported fonts.
- **User fonts:** add `.ttf` or `.otf` files (up to 48 MB). Each font is validated, copied into Ketab's data folder, and listed in the font selector. Custom fonts can be removed from the same panel.

### Text search

- **In-document search** (`Search` or `Ctrl+F`) for EPUB and PDF. Enter/Find shows all matches; the current match is highlighted and jumped to. Next/Enter/F3 and Previous/Shift+Enter/Shift+F3 cycle through matches with wrapping. The bar reports `N of M` or `No matches`.
- EPUB search is case-insensitive and matches words and phrases across line breaks using actual laid-out word rectangles.
- PDF search extracts real text using `/ToUnicode`, standard encodings, CID fonts, ligatures and page rotations; highlight rectangles align with display pages, including rotated ones.
- **Library search** filters by book title or author.

### Contents, notes and bookmarks

- **Contents tab:** EPUB (NCX / EPUB3 nav) and PDF outlines (`/Outlines`, nested entries, named destinations when available), with click-to-jump.
- **Notes tab:** a note attached to the current page, autosaved shortly after typing and listed under “All notes in this book” with jump links and delete buttons. Marked pages show a small note icon.
- **Bookmarks tab:** bookmark or unbookmark the current page, see a ribbon marker on bookmarked pages, jump to bookmarks, and remove them.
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
| Wheel (Scroll or Flow view) | Scroll the column / text blocks at the configured speed |
| Ctrl + wheel or pinch | Zoom at the cursor |
| Drag | Pan; in Scroll/Flow views scrolls the column and pans horizontally when zoomed in Scroll |
| Double-click | Reset / fit view. In Scroll view keeps the page point under the cursor; in Flow returns to the default 80% flow zoom |
| `+` / `-` | Zoom in / out |
| Zoom field | Click, type percentage, Enter (Esc cancels); drag also works |
| `0` or `R` | Reset fit (all panes in multi-page view) |
| `1` | 100% |
| `F` / `W` | Fit page / fit width (in Flow, return to default flow zoom) |
| `C` | Toggle Single ↔ Scroll (leaves multi-page view; from Flow enters Scroll) |
| `←` `→`, PgUp/PgDn, Space | Previous/next page, batch or screenful; scroll in Scroll/Flow view |
| `Home` / `End` | First / last page (or first/last text position in Flow) |
| `O` / `Ctrl+O` | Open file browser (drag & drop also works) |
| `Ctrl+F` | Find in document |
| Enter / F3, Shift+Enter / Shift+F3 | Next / previous match |
| Contents / Notes / Bookmarks buttons | Open the document sidebar tabs |
| Text settings button | Open the compact, fade-able typography popup |
| Collapse toolbar button (top-right) | Hide the top toolbar for a larger reading view; the same button or `Esc` restores it |
| Near left/right edges | Edge page turners fade in only near or over them; click to turn page or screen |
| Scrubber button | Show/hide page scrubber; drag its thumb only |
| Fullscreen button / `F11` | Turn fullscreen on/off; `Esc` exits fullscreen or closes dialogs |
| `Ctrl+,` | Open Settings |
| Drag & drop | Open a dropped file in the reader |

The primary controls wrap inside the left side of the first row and the reading tools wrap on the second row, while the small utility cluster (Library, Text settings, Settings, Help and Collapse) stays pinned to the top-right. The app remains usable at its minimum window size (560×420).

## Performance and older PCs

- **Stable tile cache:** tiles are keyed by document epoch, page, render scale and tile coordinates. Zooming keeps the previous/coarser layer visible underneath until target tiles arrive. Only visible tiles are requested, nearest the viewport center first; stale queued jobs are discarded when the target scale changes.
- **Bounded memory:** LRU texture budgets are approximately 25 MB (Low memory), 51 MB (Balanced) and 74 MB (Quality) for 256×256 RGBA tiles. Decoded raster pages are cached in a count-limited cache with mip pyramids.
- **Faster sampling:** the bilinear/mip sampler has a 100% copy fast path and a compact integer-friendly path. The included dev-profile benchmark (`cargo test --offline decode::tests::perf_ -- --nocapture`) measured bilinear `sample_into` at 150% at ~0.35 ms per 256×256 tile versus ~1.85 ms for the original floating-point reference, and `halve` on 2048×2048 at ~2.65 ms versus ~22.24 ms. Timings depend on your CPU and are printed by the test.
- **Fast Flow reflow:** the whole-book column layout re-breaks paragraphs in a single pass, caches no glyph scenes until a column is visible, and only reflows after a zoom gesture settles. On a real full-length novel the dev-profile build computes a complete new column layout in roughly 13–20 ms; tiles are still rendered lazily on the existing worker pool and old layouts are previewed during the brief settle delay.
- **Unified scroll zoom anchoring:** toolbar/field zoom in Scroll view converts the viewport centre to page coordinates before changing scale, adjusts the scroll offset to keep that point fixed, and updates the current page from the same anchor. There is no jump to a different page when pages become shorter or taller.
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
| `settings.json` | Theme and custom colours, dimmer, scroll speed, pages per view, typography, library opt-in, performance profile, scrubber visibility |
| `annotations.json` | Per-document page notes and page bookmarks |
| `library.json` | Optional library catalogue, categories, flags and reading progress |
| `covers/<id>.png` | Lazy 240×360 cover thumbnails |
| `fonts/` | Imported `.ttf` / `.otf` files |

Writes are atomic where the filesystem permits. Loading tolerates missing or unknown fields and corrupt files. Settings and library files are plain JSON. Ketab is local-only and makes no network requests.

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
  theme.rs        colour themes and render palette
  settings.rs     persistent settings (including Flow column count) and data paths
  fonts.rs        font resolution and custom font import
  library.rs      optional library backend, persistence, export/import
  library_ui.rs   library sidebar, virtualised card grid, lazy covers
  annotations.rs  per-document notes and bookmarks storage
  doc_panel.rs    Contents / Notes / Bookmarks sidebar
  controls.rs     editable zoom field, pages dial, scrubber, nav buttons
  ui_kit.rs       theme-aware toolbar buttons, capsules and 28 vector icons
  text_settings.rs compact fade-able typography popup
  prefs_ui.rs     Settings window
  dialogs.rs      native Windows file dialogs
  logo.rs         vector mark, window icon and multi-size ICO writer
  search.rs       shared search hit/preview helpers
  toc.rs          shared table-of-contents entry type
  util.rs         LRU cache, natural sort, path helpers
  zip.rs          streaming ZIP reader
build.rs          Windows icon/version resource embedding
distro/
  ketab.ico       generated multi-size application icon used by build.rs
tests/fixtures/   original synthetic test documents and generator
```

## Scope and limitations

- Typography controls reflow **EPUB** only. PDF, CBZ and image pages keep their fixed layout; replacing PDF fonts would break page geometry.
- **Flow mode** applies to reflowable EPUB books. Its columns are left-aligned without hyphenation; the entire book is reflowed whenever the zoom, column count or viewport shape changes, and a short settle delay keeps zoom gestures smooth. In Flow, search and Contents jumps bring the matching source page into view, but search highlight rectangles and note/bookmark edge markers are drawn only in paged and Scroll modes (the sidebar lists still work).
- PDF search depends on embedded text / Unicode maps. Type3 fonts and two-byte CID fonts without `/ToUnicode` or a recognized Unicode encoding are not searchable; scanned image PDFs require OCR, which Ketab does not include. Matches are within visual lines; phrases split across a line break or end-of-line hyphenation are not joined. Reading order is baseline/direction based, not full multi-column analysis.
- In-document search applies to EPUB and PDF; comics and standalone images have no text layer.
- Notes and bookmarks are stored by document path and page index. Moving/renaming a document, or changing EPUB typography (which re-paginates), can make previous page numbers point to different content. In Flow mode the displayed source page follows the passage near the reading focus line and is approximate at column boundaries.
- Library progress is page-based. Import merges by id/canonical path; files moved to a different path show as missing until re-added. Export embeds covers that are already cached; missing covers regenerate lazily after import.
- Native file dialogs (Add books, Import/Export library, Add font) are Windows dialogs. The main Open browser and drag-and-drop are cross-platform.
- Kernel/OS-level features such as PDF encryption support only empty user/owner passwords. Unsupported or corrupt files produce an error instead of crashing; some malformed or exotic documents may render incompletely.

## Author

Created and maintained by **SmileM8**.

## License

Copyright © 2026 **SmileM8**. All rights not expressly granted are reserved.

Ketab is source-available under the [PolyForm Noncommercial License 1.0.0](LICENSE), not an open-source license. The full terms are in [LICENSE](LICENSE).

- **Allowed without a separate license:** personal use for research, personal study, private entertainment, hobby projects and similar noncommercial purposes; use by charities, educational institutions, public research organizations, public safety or health organizations, environmental protection organizations and government institutions, as defined in the license.
- **Not allowed:** selling Ketab or any modified version, charging for access to it, or using it in a commercial product or paid service. Commercial use requires a separate written commercial license.
- **Commercial rights:** the copyright holder, **SmileM8**, retains the exclusive right to commercially license and exploit Ketab. No one else may sell it or represent themselves as authorised to do so.

This license applies to version 1.1.1 and later versions published under it. Copies obtained earlier under the MIT License remain governed by that earlier license; those prior grants cannot be revoked. If you need commercial permission, obtain a separate written license from SmileM8 before using Ketab commercially.
