# Synthetic test fixtures

These files are **original, generated test data** for Ketab's test suite. They
contain no third-party books, images, personal data, or material from any
user's computer.

- `sample.pdf` — a two-page PDF (portrait + landscape) with two short lines of
  neutral placeholder text.
- `sample.epub` — a small EPUB 3 package with the original synthetic title
  *The Lantern Atlas*, a generated geometric cover, a navigation document, and
  seven chapters of neutral filler prose.

Regenerate both files from the repository root with:

```sh
python tests/fixtures/make_fixtures.py
```

The generator uses the Python standard library and Pillow for the generated
cover artwork. Both files are reproducible byte-for-byte.
