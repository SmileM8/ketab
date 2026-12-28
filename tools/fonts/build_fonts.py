#!/usr/bin/env python3
"""Rebuild Ketab's optional reading-font assets from pinned upstream files.

This is maintenance tooling only: `cargo build` and `cargo test` never run it
and never download fonts at build time. The committed files under
`assets/fonts/` are the controlled download source served from Ketab's pinned
public commit; the app does not embed them. They are complete on their own:

    assets/fonts/<family>/<role>.deflate   compressed font face for download (see format below)
    assets/fonts/licenses/<Family>-OFL.txt exact upstream licence text
    assets/fonts/provenance.json           upstream revisions, URLs and hashes

Asset format
------------
A 4-byte little-endian unsigned uncompressed length, followed by a raw DEFLATE
stream (RFC 1951) created with zlib level 9 and wbits -15. Ketab reads the
length, inflates the stream with flate2 and parses the result with ab_glyph.
The upstream TTF/OTF bytes are stored unmodified inside the container; only the
container is ours. Ketab downloads the containers of selected families on
demand and installs only those the user chooses.

Usage
-----
    python tools/fonts/build_fonts.py            # download if needed, write assets/
    python tools/fonts/build_fonts.py --check    # verify assets/ matches the manifest
    python tools/fonts/build_fonts.py --cache DIR

Requires Python 3.9+ and only the standard library. Downloads are cached by
SHA-256 under `target/fonts-upstream-cache/` (git-ignored). Every download is
verified against the digest pinned in `tools/fonts/sources.json` before use.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import struct
import sys
import urllib.request
import zipfile
import zlib
from pathlib import Path
from typing import Any, NoReturn

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = ROOT / "tools" / "fonts" / "sources.json"
ASSETS = ROOT / "assets" / "fonts"
DEFAULT_CACHE = ROOT / "target" / "fonts-upstream-cache"
USER_AGENT = "ketab-fonts-asset-builder/1"
ROLES = ("regular", "bold", "italic", "bold-italic")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def fail(message: str) -> NoReturn:
    print(f"error: {message}", file=sys.stderr)
    raise SystemExit(1)


def download(url: str, destination: Path) -> bytes:
    """Fetch `url` into the cache, atomically, and return the cached bytes."""
    destination.parent.mkdir(parents=True, exist_ok=True)
    print(f"downloading {url}")
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=120) as response:
        data = response.read()
    temporary = destination.with_suffix(destination.suffix + ".part")
    temporary.write_bytes(data)
    temporary.replace(destination)
    return data


def bytes_for_digest(url: str, digest: str, cache: Path, suffix: str) -> bytes:
    """Return file bytes whose SHA-256 equals `digest`, from cache or the URL."""
    cached = cache / f"{digest}{suffix}"
    if cached.is_file():
        data = cached.read_bytes()
        if sha256(data) != digest:
            fail(f"cached file {cached} no longer matches its SHA-256; delete it and retry")
        return data
    data = download(url, cached)
    if sha256(data) != digest:
        cached.unlink(missing_ok=True)
        fail(f"downloaded {url} does not match the pinned SHA-256 {digest}")
    return data


def archive_member(family: dict[str, Any], member: str, cache: Path) -> bytes:
    archive = family["archive"]
    url, digest = archive["url"], archive["sha256"]
    archive_bytes = bytes_for_digest(url, digest, cache, ".zip")
    archive_path = cache / f"{digest}.zip"
    with zipfile.ZipFile(archive_path) as bundle:
        try:
            return bundle.read(member)
        except KeyError:
            fail(f"{member!r} is missing from the pinned archive {url}")


def verified_source(entry: dict[str, Any], family: dict[str, Any], cache: Path) -> bytes:
    if "archive_member" in entry:
        data = archive_member(family, entry["archive_member"], cache)
        origin = f'{family["archive"]["url"]} :: {entry["archive_member"]}'
    else:
        data = bytes_for_digest(entry["url"], entry["sha256"], cache, ".bin")
        origin = entry["url"]
    if sha256(data) != entry["sha256"]:
        fail(f"SHA-256 mismatch for {origin}")
    return data


def deflate_face(raw: bytes) -> bytes:
    compressor = zlib.compressobj(9, zlib.DEFLATED, -15)
    payload = compressor.compress(raw) + compressor.flush()
    return struct.pack("<I", len(raw)) + payload


def build(manifest: dict[str, Any], cache: Path) -> tuple[dict[str, bytes], dict[str, Any]]:
    """Return (relative output path -> bytes, provenance document)."""
    outputs: dict[str, bytes] = {}
    provenance: dict[str, Any] = {
        "schema": 1,
        "generated_by": "tools/fonts/build_fonts.py",
        "manifest": "tools/fonts/sources.json",
        "asset_format": manifest["asset_format"],
        "note": (
            "The font programs are unmodified upstream files stored verbatim inside the "
            "compressed asset payload for on-demand download. They are redistributed under the SIL Open Font "
            "License 1.1; the full licence texts are committed under assets/fonts/licenses/."
        ),
        "families": [],
    }
    total_raw = total_embedded = 0
    for family in manifest["families"]:
        key = family["key"]
        license_data = verified_source(family["license"], family, cache)
        outputs[family["license"]["output"]] = license_data
        out_family: dict[str, Any] = {
            "key": key,
            "name": family["name"],
            "category": family["category"],
            "repo": family["repo"],
            "license": {
                "spdx": family["license"]["spdx"],
                "file": family["license"]["output"],
                "sha256": sha256(license_data),
            },
            "faces": [],
        }
        for field in ("branch", "commit", "release"):
            if field in family:
                out_family[field] = family[field]
        if "archive" in family:
            out_family["archive"] = family["archive"]
        family_raw = family_embedded = 0
        for face_spec in family["faces"]:
            role = face_spec["role"]
            raw = verified_source(face_spec, family, cache)
            if len(raw) != face_spec["raw_bytes"]:
                fail(f"{key}/{role}: expected {face_spec['raw_bytes']} raw bytes, got {len(raw)}")
            if raw[:4] == b"ttcf":
                fail(f"{key}/{role}: TrueType collections are not supported")
            asset = deflate_face(raw)
            # Self-check: the payload must round-trip with a raw inflater.
            inflated = zlib.decompress(asset[4:], -15)
            if inflated != raw:
                fail(f"{key}/{role}: raw DEFLATE round-trip failed")
            rel = f"{key}/{role}.deflate"
            outputs[rel] = asset
            family_raw += len(raw)
            family_embedded += len(asset)
            out_family["faces"].append(
                {
                    "role": role,
                    "style": face_spec["style"],
                    "weight": face_spec["weight"],
                    "source": face_spec.get("archive_member", face_spec["url"]),
                    "upstream_sha256": face_spec["sha256"],
                    "raw_bytes": len(raw),
                    "embedded_bytes": len(asset),
                    "deflate_bytes": len(asset) - 4,
                    "deflate_sha256": sha256(asset[4:]),
                    "asset": f"assets/fonts/{rel}",
                    "asset_sha256": sha256(asset),
                }
            )
            print(
                f"  {key:16} {role:11} raw {len(raw):>8,} -> embedded {len(asset):>8,} "
                f"({len(asset) / len(raw):5.1%})"
            )
        out_family["raw_bytes"] = family_raw
        out_family["embedded_bytes"] = family_embedded
        provenance["families"].append(out_family)
        total_raw += family_raw
        total_embedded += family_embedded
    provenance["totals"] = {
        "families": len(manifest["families"]),
        "faces": sum(len(family["faces"]) for family in manifest["families"]),
        "raw_bytes": total_raw,
        "embedded_bytes": total_embedded,
        "deflate_bytes": total_embedded
        - 4 * sum(len(family["faces"]) for family in manifest["families"]),
    }
    outputs["provenance.json"] = (json.dumps(provenance, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    return outputs, provenance


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="verify committed assets without writing them")
    parser.add_argument("--cache", type=Path, default=DEFAULT_CACHE, help=f"download cache (default: {DEFAULT_CACHE})")
    args = parser.parse_args()

    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    outputs, provenance = build(manifest, args.cache)
    if args.check:
        problems = 0
        for rel, expected in outputs.items():
            path = ASSETS / rel
            actual = path.read_bytes() if path.is_file() else None
            if actual != expected:
                print(f"MISMATCH assets/fonts/{rel}", file=sys.stderr)
                problems += 1
        tracked = {p.relative_to(ASSETS).as_posix() for d in ("licenses",) for p in (ASSETS / d).glob("*")}
        tracked |= {
            p.relative_to(ASSETS).as_posix()
            for family in manifest["families"]
            for p in (ASSETS / family["key"]).glob("*.deflate")
        }
        for rel in sorted(tracked - outputs.keys()):
            print(f"STRAY assets/fonts/{rel}", file=sys.stderr)
            problems += 1
        if problems:
            print(f"FAILED: {problems} asset file(s) differ from the manifest", file=sys.stderr)
            return 1
        totals = provenance["totals"]
        print(
            f"OK: {totals['families']} families, {totals['faces']} faces, "
            f"{totals['raw_bytes']:,} raw bytes -> {totals['embedded_bytes']:,} embedded bytes"
        )
        return 0

    for rel, data in outputs.items():
        destination = ASSETS / rel
        destination.parent.mkdir(parents=True, exist_ok=True)
        if not destination.is_file() or destination.read_bytes() != data:
            destination.write_bytes(data)
            print(f"wrote {destination.relative_to(ROOT)}")
    totals = provenance["totals"]
    print(
        f"done: {totals['families']} families, {totals['faces']} faces, "
        f"{totals['raw_bytes']:,} raw bytes -> {totals['embedded_bytes']:,} embedded bytes"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
