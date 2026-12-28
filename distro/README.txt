Ketab 1.4.0 - a light, fast reader for PDF, CBZ/ZIP, EPUB and images
=====================================================================

Packaging notes for a locally built executable
----------------------------------------------
  This folder contains ketab.ico (application icon, 16-256 px), which build.rs
  embeds on Windows. No executable is committed to the repository.
  To make a portable package yourself, run `cargo build --release` and copy
  target\release\ketab.exe next to ketab.ico, LICENSE and this read-me.

Contents of a locally packed folder
-----------------------------------
  ketab.exe   the reader (single portable file, no installer, no runtime)
  ketab.ico   application icon (16, 24, 32, 48, 64, 128, 256 px)
  README.txt  this file
  LICENSE     PolyForm Noncommercial License 1.0.0 (with copyright notice)

Run
---
  ketab.exe                  open the library / reader
  ketab.exe book.pdf         open a file or folder directly
  ketab.exe --safe-mode      low-memory / compatibility profile for this run
  ketab.exe --info book.epub print title, author, pages, TOC entries
  ketab.exe --search book.pdf "phrase"
  ketab.exe --render book.pdf 3 2.0 out.png
  ketab.exe --icon out.ico   regenerate the icon file

Reading controls
----------------
  Mouse wheel        Zoom at the cursor (in Scroll/Flow view: scroll the text)
  Ctrl + wheel/pinch Zoom at the pointer. In Scroll view the passage stays put;
                     in Flow the same laid-out text magnifies with no reflow.
  Drag               Pan. Scroll and single-column Flow move both axes when
                     magnified. Paged Flow pans only its current row.
  Shift + wheel      Pan sideways when magnified in Flow
  Double-click       Reset to fit. In Scroll view it keeps your place; in Flow
                     it returns to the fitted scale around your passage.
  Zoom field         Click the percentage, type a number (e.g. 137), press Enter
  + / -              Zoom in / out       0 or R: reset     1: 100%
  F / W              Fit page / fit width
  C                  Toggle Single page <-> continuous Scroll (leaves Flow)
  Prev / Next or side buttons or Left/Right
                     Previous / next page, batch or screenful. Side buttons
                     appear only when the mouse is near or over them.
  Pages dial         Bottom-right: 1 to 8 pages shown at once.
                     With 3 pages open, Next opens the next 3 pages together.
                     Each pane zooms/pans on its own; Reset fits them all again.
  Flow mode          Whole-screen reading: the background is the page and
                     there are no page cards. In this mode the bottom-right
                     dial creates 1-8 parallel text columns ("columns").
                     One column is a continuous page; 2 or more columns are
                     paged - each screen holds one row of columns and turns
                     as a whole with Prev/Next, Left/Right, PgUp/PgDn, Space,
                     wheel or edge buttons. Zoom only magnifies: line breaks,
                     glyph look, line spacing and paragraph spacing never
                     change with zoom; only Text settings reflow them. Zoom
                     touches neither the layout nor its tile cache. When
                     magnified, wheel/drag first pans inside the active row
                     to its edge, then turns. EPUB books only, crisp
                     Q16.16/pixel-snapped rendering.
  Text settings      Compact window near Settings: font, size, line spacing,
                     letter spacing, paragraph spacing, Flow padding and Fade
                     window (10-100%; low = almost invisible see-through).
                     Flow padding applies to every Flow column count and all
                     outer sides: 100% default, lower widens columns and thins
                     margins, 0% removes all outer padding so text spans the
                     entire screen edge-to-edge (internal gutters stay fixed).
                     Clicking outside closes it. The
                     family menu shows the generic choices and all seven
                     optional reading fonts without scrolling; downloaded
                     families appear by name, others as "Family — download".
                     Settings > Reading shows the same list with descriptions,
                     sizes, download state and Download/Remove buttons.
  Collapse (top-right chevron button)
                     Hides the top toolbar for a bigger reading view; click
                     the same small floating button below the title bar or
                     press Esc to restore.
  Title bar          Seamless themed in-app window bar: soft gradient ending
                     in the toolbar colour with no dividing line at all - the
                     title bar's own rules and egui's default panel separator
                     under it are disabled, as is the toolbar separator.
                     Logo/title, custom minimize/maximize/close, drag to move,
                     double-click maximize/restore and edge/corner resize.
                     Hides in fullscreen.
  Scrubber button    Shows/hides the accurate page scrubber (drag its thumb only)
  Search             Ctrl+F: find text in EPUB/PDF. Enter or F3 = next match,
                     Shift+Enter / Shift+F3 = previous match.
  Contents / Notes / Bookmarks
                     Document sidebar: table of contents when available,
                     notes saved to each page, and page bookmarks.
  Fullscreen / F11   Turn fullscreen on and off (Esc also leaves fullscreen)
  O or Ctrl+O        Open a file in a compact centred browser with a visible
                     Close button. F11: fullscreen. Esc: close dialog.
  Drag & drop        Drop a file anywhere in the window
  Settings button    Theme, custom colours, whole-window dimmer, text contrast,
                     scroll speed, typography, optional downloaded/imported fonts,
                     library, performance profile

EPUB, themes and typography
---------------------------
  * EPUB covers (including SVG-wrapped covers) show first. Illustrations keep
    their aspect ratio and a sensible size; decorative rules are not stretched.
  * Five themes: Day, Night, Light sepia, Dark sepia, Custom. Custom exposes
    eight colour pickers.
  * Window dimmer (0-75%) dims the entire program together - title bar,
    toolbar, panels, dialogs and page - one uniform layer, never blocking
    clicks. Text contrast (Settings > Appearance, 0-100%, default 0%) pushes
    neutral book ink towards pure black on light themes or pure white on dark
    themes for crisper, easier reading. Paper colour, sepia warmth, coloured
    artwork and photos stay untouched. Changing contrast refreshes the tiles
    without reflowing or moving the page.
  * Flow padding (Text settings) now works in every Flow mode: 1-8 columns,
    left/right/top/bottom outer margins. Lower it for wider columns and thinner
    margins; 0% gives edge-to-edge full-screen Flow text. Only the outer padding
    is removed - the fixed gutters between parallel columns remain.
  * EPUB font family (Serif, Sans Serif, Monospace, seven optional downloadable
    reading fonts, or your own imported fonts), font size, line spacing, letter
    spacing and paragraph spacing are editable in Settings and in the
    dedicated Text settings popup. Changes reflow the current book live after
    a short pause and keep the exact passage under your eyes in Single,
    Scroll and Flow.
  * Zooming in/out in Scroll view keeps the same passage and page under the
    viewport centre - you never lose your place when zooming out. In Flow the
    layout is frozen under zoom, so text looks and spaces identically at every
    magnification; zoom only re-sharpens the visible tiles.
  * Opening/closing Contents or Notes never changes Scroll Reset zoom, and a
    Contents chapter jump stays put when the sidebar closes.
  * Notes and bookmarks remember the typography used when created and the
    semantic passage, restoring both when you jump back to them.
  * Optional reading fonts are NOT embedded in ketab.exe; the small catalogue
    lists Lora, Literata, EB Garamond and Merriweather (serifs) plus Inter,
    Open Sans and Atkinson Hyperlegible (sans-serifs). Each family has real
    regular, bold, italic and bold-italic faces and is about 120 KB-1.2 MB.
    Pick one in Settings > Reading (Download button) or in either font menu,
    where not-yet-downloaded families read "Family — download". Ketab fetches
    the four faces once over HTTPS from its pinned public asset commit, checks
    size and SHA-256, and installs them under your data folder. Once installed
    the family works offline; clicking it in a font menu selects it normally.
    Downloading shows progress; a failure leaves your current font untouched
    and reports the error. Remove deletes only Ketab's downloaded copy and
    falls back to Serif if that font was active. All seven together add about
    3.8 MB to your data folder and nothing to the executable. Automatic
    download uses Windows WinHTTP/Schannel (Windows only); you can still add
    .ttf/.otf fonts manually in Settings on any platform.
  * PDFs keep their original embedded layout.

Optional library
----------------
  The library is OFF by default to keep Ketab lightweight. Open Library and
  click "Enable library" (or use Settings > Library) when you want it.
  It has All, Recently Read, Favorites, your own categories (+ Add new
  category), Read and Deleted views; covers, titles and lighter author names;
  search by title or author; favorites, read status, progress, soft delete and
  restore. A book is added to Read only when you right-click it and choose
  "Add to Read"; opening it or finishing it never does that automatically.
  Import/Export uses a portable .ketablib.json file. Removing a book
  from the library never deletes the book file. Everything stays on this PC.

Where your data lives
---------------------
  %APPDATA%\Ketab\settings.json      preferences
  %APPDATA%\Ketab\annotations.json   notes and page bookmarks
  %APPDATA%\Ketab\library.json       optional library catalogue
  %APPDATA%\Ketab\covers\            cover thumbnails
  %APPDATA%\Ketab\fonts\             imported .ttf/.otf fonts
  %APPDATA%\Ketab\fonts\optional\    downloaded optional reading fonts
  Set KETAB_DATA_DIR to keep these in a different/portable folder.

Older PCs and fallback
----------------------
  * Settings > Performance: Automatic (recommended), Low memory (older PCs) or
    Quality. Low memory uses one worker, smaller caches and lower image limits.
    Automatic picks it on <=2 CPU threads or <=4 GB RAM.
  * Ketab draws pages on the CPU and only uses OpenGL 3.1 to present them.
    It prefers hardware OpenGL and lets the driver fall back to software when
    available. Try "ketab.exe --safe-mode" (or set KETAB_SAFE_MODE=1) for one
    worker, smaller caches and lower image-resolution limits for that run.
    Windows' built-in generic software OpenGL is only 1.1, so if the GPU
    driver cannot provide OpenGL 3.1 at all, put Mesa's OpenGL 3.1+ software
    opengl32.dll next to ketab.exe; Ketab loads it automatically.

Notes
-----
  * Recognised formats: .pdf .cbz .zip .epub and images .jpg .jpeg .jpe .jfif
    .png .apng .webp .gif .bmp .tif .tiff .tga .dds .hdr .ico .pnm .ppm .pgm
    .pbm, plus folders of images. Anything else Windows has a codec for
    (AVIF, HEIC, JXL, raw camera files...) goes through Windows Imaging
    Component without extra DLLs.
  * Search needs a text layer: EPUB and PDF text are searchable; scanned
    image PDFs and comics are not (no OCR).
  * Typography settings apply to reflowable EPUB books; PDFs stay fixed.
    Text contrast applies to neutral rendered text and graphics in both.
  * The Ketab icon is embedded in ketab.exe for Explorer, shortcuts and the
    taskbar, and is also used for the window and inside the app.

License
-------
  Ketab is Copyright (c) 2026 SmileM8 and is source-available under the
  PolyForm Noncommercial License 1.0.0 (see LICENSE). Personal and other
  noncommercial use is allowed under those terms. Commercial use, including
  selling Ketab, modified versions or compiled copies, requires a separate
  written commercial license from SmileM8. SmileM8 retains all commercial
  rights. This is not an open-source license.
  Copies obtained earlier under the MIT License remain governed by MIT.

  Optional reading fonts (Lora, Literata, EB Garamond, Merriweather, Inter,
  Open Sans and Atkinson Hyperlegible) are unmodified upstream fonts
  redistributed under the SIL Open Font License 1.1. They are separate works
  and are not covered by Ketab's PolyForm license. Downloaded copies come
  from Ketab's immutable public asset commit
  dfd7dd4d2551efd9bc9ecb652f75bce7b787c144 and are verified by SHA-256 before
  installation. Their verbatim licence texts, upstream revisions and hashes
  are in assets/fonts/ in the Ketab source repository.
