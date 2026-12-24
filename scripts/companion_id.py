#!/usr/bin/env python3
"""Print the id of what a platform's installer ships beside the backend binary.

    python3 scripts/companion_id.py macos-arm64

The self-updater replaces the plugin and the backend binary, nothing else. The
MLX sidecar (macOS) and the llama.cpp DLLs (Windows) stay as installed, so a
new binary only fits an installation with the same ones. `release.yml` bakes
this id into the binary (LRG_BACKEND_COMPANIONS) and
`generate_update_manifest.py` puts it into the manifest; where the two differ,
the backend asks for the full installer (`routes/update.rs`).
"""

import hashlib
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SIDECAR = "native/mlx-sidecar"


def _mlx_sidecar() -> str:
    # Blob hashes rather than file contents: the same on every runner,
    # whatever git does to line endings there.
    listing = subprocess.run(
        ["git", "ls-tree", "-r", "HEAD", SIDECAR], cwd=ROOT, capture_output=True, text=True, check=True
    ).stdout
    lines = [line for line in listing.splitlines() if not line.endswith(".md")]
    if not lines:
        raise SystemExit(f"ERROR: no files under {SIDECAR} at HEAD")
    return "mlx-sidecar-" + hashlib.sha256("\n".join(lines).encode()).hexdigest()[:16]


def _llama_dlls() -> str:
    lock = (ROOT / "server-rs/Cargo.lock").read_text(encoding="utf-8")
    match = re.search(r'name = "llama-cpp-sys-2"\s+version = "([^"]+)"', lock)
    if not match:
        raise SystemExit("ERROR: llama-cpp-sys-2 not found in server-rs/Cargo.lock")
    return f"llama-cpp-sys-2-{match.group(1)}"


PLATFORMS = {"macos-arm64": _mlx_sidecar, "windows-x64": _llama_dlls}


def companion_id(platform: str) -> str:
    if platform not in PLATFORMS:
        raise SystemExit(f"ERROR: unknown platform {platform}; expected one of {', '.join(PLATFORMS)}")
    return PLATFORMS[platform]()


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: companion_id.py PLATFORM")
    print(companion_id(sys.argv[1]))
