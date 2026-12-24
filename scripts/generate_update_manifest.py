#!/usr/bin/env python3
"""
Generate the update manifest of a LrGeniusAI release.

An update inside Lightroom takes two files: the plugin zip and the backend
binary for the user's platform. The manifest names both, with their SHA-256;
`POST /update/apply` (server-rs/crates/lrg-api/src/routes/update.rs) reads it.

Whether an installation can take the update is decided there, per platform, by
comparing `companions` (see scripts/companion_id.py). `--installer-required`
turns the update off for everyone.

Usage (in CI):
    python3 scripts/generate_update_manifest.py \
        --version v2.16.0 \
        --repo LrGenius/LrGeniusAI \
        --plugin release-assets/LrGeniusAI-plugin-docker-backend-v2.16.0.zip \
        --binary macos-arm64=release-assets/lrgenius-server-macos-arm64 \
        --binary windows-x64=release-assets/lrgenius-server-windows-x64.exe \
        --output update-manifest.json
"""

import argparse
import hashlib
import json
from pathlib import Path

from companion_id import companion_id


def asset(path: Path, download_base: str) -> dict:
    if not path.is_file():
        raise SystemExit(f"ERROR: file not found: {path}")
    return {
        "url": f"{download_base}/{path.name}",
        "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        "size": path.stat().st_size,
    }


def main():
    parser = argparse.ArgumentParser(description="Generate the LrGeniusAI update manifest")
    parser.add_argument("--version", required=True, help="Version tag (e.g. v2.16.0)")
    parser.add_argument("--repo", default="LrGenius/LrGeniusAI", help="GitHub repo in owner/name format")
    parser.add_argument("--output", default="update-manifest.json", help="Output JSON file path")
    parser.add_argument("--plugin", required=True, type=Path, help="The release's plugin zip")
    parser.add_argument(
        "--binary",
        action="append",
        required=True,
        metavar="PLATFORM=PATH",
        help="A platform's backend binary, e.g. macos-arm64=path/to/lrgenius-server-macos-arm64. Repeatable.",
    )
    parser.add_argument(
        "--installer-required",
        action="store_true",
        help="Send every user to the full installer instead of updating inside Lightroom.",
    )
    args = parser.parse_args()

    tag = args.version
    download_base = f"https://github.com/{args.repo}/releases/download/{tag}"

    platforms = {}
    for entry in args.binary:
        platform, separator, path = entry.partition("=")
        if not separator:
            raise SystemExit(f"ERROR: --binary must be PLATFORM=PATH, got: {entry}")
        platforms[platform] = asset(Path(path), download_base) | {"companions": companion_id(platform)}

    manifest = {
        "version": tag.removeprefix("v"),
        "tag": tag,
        "release_url": f"https://github.com/{args.repo}/releases/tag/{tag}",
        "installer_required": args.installer_required,
        # Read only by versions up to 3.7.6, whose updater cannot install any
        # release: it has no rights to the installation folder. This sends
        # them to the installer. Newer versions read `installer_required`.
        "breaking_changes": True,
        "platforms": platforms,
        "plugin": asset(args.plugin, download_base),
    }

    Path(args.output).write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"Manifest written to: {args.output}")
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
