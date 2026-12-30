Ketab 1.5.0 - a light, fast reader for PDF, CBZ/ZIP, EPUB and images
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
  Drag               Select text in PDF/EPUB (the default). On comics, photos
                     and image-only pages it moves the picture/page instead.
  Ctrl + Drag        Temporarily pan the page while in Select mode.
  Pan (P)            Toolbar toggle (also P): primary drag moves the page in
                     every mode. A fresh launch starts in Select mode again.
  Ctrl + C           Copy the selected text. Selection alone never touches the
                     clipboard. Copies keep logical reading order, single
                     spaces between words and one newline between paragraphs.
  H / Highlighter    Open a compact highlighter palette: six preset inks plus
                     a custom colour square/mixer. Pick an ink to highlight
                     the selection; chosen colours are saved with the mark.
  Right-click        Copy/highlight a selection, or recolour/remove an existing
                     highlight under the pointer.
  Esc                Close dialogs/palettes or clear the selection.
  Shift + wheel      Pan sideways when magnified in Flow
  Double-click       Reset to fit on the reading surface. In Scroll view it
                     keeps your place; in Flow it returns to the fitted scale
                     around your passage. Toolbar/edge Next and Prev buttons
                     never trigger double-click zoom.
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
                     touches neither the layout nor its tile cache. Default
                     drag selects text; Ctrl+drag, Pan mode or Shift+wheel
                     moves the page. EPUB books only, crisp pixel-snapped
                     rendering. Changing font family, size or spacing keeps
                     the passage at your reading focus in place.
  Text settings      Compact window near Settings: font, size, line spacing,
                     letter spacing, paragraph spacing, Flow width and Fade
                     window (10-100%; low = almost invisible see-through).
                     Flow width runs 0% (default, classic comfortable layout)
                     to 100%: raising it thins margins/gutters and trades
                     parallel columns for longer lines until 100% is one
                     edge-to-edge full-page column for every column dial.
                     Old 1.4 Flow padding settings migrate automatically.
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
  Help (?)           Themed Shortcuts & Help card with grouped key/mouse/button
                     chips; two columns on desktop and a scrollable compact
                     card on the smallest windows.

Select, highlights, PDF zoom and right-to-left reading
------------------------------------------------------
  * PDF zoom memory: the first single-page open of a PDF is actual 100%, with
    a tall page aligned to its top so the opening lines are visible. Zooming
    saves that book's percentage (in view_state.json, no library required);
    reopening restores it. Resizing the window never refits the page. The
    Contents/Search/Notes jumps keep your fixed zoom. Scroll and multi-page
    grid keep their own fit rules.
  * Persistent highlighter: custom-colour marks work in Single, Scroll,
    multi-page and Flow views. EPUB marks are anchored to canonical source
    words, so they survive font family, size, spacing, pagination, zoom and
    mode changes; PDF marks are normalized page rectangles. Marks save
    immediately in annotations.json and return after restart. Repeating the
    same range recolours it; partially overlapping marks layer in creation
    order.
  * Right-to-left EPUB: true Unicode Bidirectional Algorithm and OpenType
    shaping using rustybuzz, giving joined Arabic/Persian letters, lam-alef
    ligatures, harakat, tatweel, ZWNJ, Persian digits, mirrored punctuation
    and mixed Persian/English/RTL lines in fixed pages and Flow. Paragraphs
    align to the right for RTL; copy/search/highlights stay in logical order.
    Selected Latin-only fonts fall back to an installed Arabic-capable system
    font (Segoe UI/Tahoma/Arial etc.); no font is embedded in ketab.exe.
    PDF pages keep their producer's layout; selectable PDF text needs a text
    layer (no OCR).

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
  * Flow width (Text settings) is your line-length freedom: 0% keeps the
    classic layout unchanged (1.15x fit zoom for one column, 0.8x multi).
    Higher values shrink outer margins, narrow gutters/row gaps, relax the
    readable width cap and merge parallel columns; 100% gives one full-page
    edge-to-edge column for every dial count. Zoom remains pure magnification.
  * EPUB font family (Serif, Sans Serif, Monospace, seven optional downloadable
    reading fonts, or your own imported fonts), font size, line spacing, letter
    spacing and paragraph spacing are editable in Settings and in the
    dedicated Text settings popup. Changes reflow the current book live after
    a short pause and keep the exact passage under your eyes in Single,
    Scroll and Flow — even after Ctrl+wheel/pinch zooming.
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
  * PDFs keep their original embedded layout. Arabic/Persian PDFs display as
    authored; selection/copy uses extracted Unicode text.

Optional library
----------------
  The library is OFF by default to keep Ketab lightweight. Open Library and
  click "Enable library" (or use Settings > Library) when you want it.
  It has All, Recently Read, Favorites, your own categories (+ Add new
  category), Read and Deleted views; covers, titles and lighter author names;
  search by title or author; favorites, read status, progress, soft delete and
  restore. A book is added to Read only when you right-click it and choose
  "Add to Read"; opening it or finishing it never does that automatically.
  Adding books while inside one of your categories files them into that
  category and All at once.
  Import/Export uses a portable .ketablib.json file. Removing a book
  from the library never deletes the book file. Everything stays on this PC.

Where your data lives
---------------------
  %APPDATA%\Ketab\settings.json      preferences
  %APPDATA%\Ketab\annotations.json   notes, page bookmarks and colour highlights
  %APPDATA%\Ketab\view_state.json    remembered zoom percentage per PDF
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
  * Search/selection need a text layer: EPUB and PDF text are searchable and
    selectable; scanned image PDFs and comics are not (no OCR). PDF selection
    is within one page at a time.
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
