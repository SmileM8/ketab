# Optional-font asset tooling

This folder is maintenance tooling for the optional reading fonts. Cargo never
runs anything here and the Rust build never downloads fonts.

- `sources.json` pins every upstream font and licence file to an exact commit
  (or the pinned Inter release archive), its URL/member and its raw SHA-256.
- `build_fonts.py` fetches those pinned files into the git-ignored
  `target/fonts-upstream-cache/`, verifies their digests, compresses each face
  into Ketab's raw-DEFLATE container and writes `assets/fonts/`.

```text
python tools/fonts/build_fonts.py            # rewrite assets/fonts/ from pinned upstream files
python tools/fonts/build_fonts.py --check    # audit committed assets against the manifest
```

## How the assets reach users

Ketab does **not** embed these files. The committed `assets/fonts/` tree is the
controlled download source, served from the immutable public commit pinned in
`src/fonts.rs` (`FONT_SOURCE_BASE`):

```text
https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts/<key>/<role>.deflate
```

When the user downloads an optional family in Ketab, the background worker in
`src/font_download.rs` fetches those four URLs over HTTPS (WinHTTP/Schannel on
Windows), checks HTTP status, expected length and the SHA-256 digest held in
the tiny `OPTIONAL_FONTS` metadata table in `src/fonts.rs`, decodes the font to
prove it is valid, and atomically installs it under
`<data_dir>/fonts/optional/<key>/`. Source, archive member, raw and compressed
hashes, licence files and format details live in
[`assets/fonts/README.md`](../../assets/fonts/README.md) and
[`assets/fonts/provenance.json`](../../assets/fonts/provenance.json).

## Updating the catalogue

1. Run `build_fonts.py` after updating `sources.json`.
2. Commit the new `assets/fonts/` files and publish that public commit.
3. Update `FONT_SOURCE_COMMIT` / `FONT_SOURCE_BASE` and every expected size and
   SHA-256 in `OPTIONAL_FONTS` in `src/fonts.rs` (unit tests compare them with
   `provenance.json` and the repository asset files).
4. Run the offline suite and the ignored live-network smoke test:

```text
cargo test --offline
cargo test --offline real_network_downloads_pinned_fonts -- --ignored --nocapture
```

Runtime downloads point only at the pinned commit; never publish a moving
branch, tag or GitHub release URL in `FONT_SOURCE_BASE`.
