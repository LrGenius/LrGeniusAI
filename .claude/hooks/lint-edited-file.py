#!/usr/bin/env python3
"""PostToolUse hook: lint the files Claude just changed and feed any problems
straight back into the conversation.

The goal is to close the feedback loop *during* editing instead of waiting for
pre-commit or CI. Whatever the just-touched file is, we run the same checks CI
runs — but only on that one file, so it is fast:

  * plugin/**/*.lua        -> luacheck (uses the repo .luacheckrc) + stylua --check
  * server-rs/**/*.rs      -> cargo fmt --check (whole workspace; cheap) + clippy on the touched package
  * *.py                   -> ruff, syntax errors and pyflakes only (E9, F): the
                              repo has no Python style policy, so wider rule sets
                              would report old findings on every edit
  * the files behind a hard failure in scripts/check-docs.py (routes, the API
    doc, APISearchIndex.lua, CLAUDE.md/AGENTS.md, the READMEs wiki pages are
    built from) -> check-docs.py, its errors only

Clippy on one package does not see a break in the crates that depend on it;
pre-commit and CI still run the whole workspace. Without a build directory yet
(a fresh clone or worktree) clippy is left to them altogether: it would compile
every dependency first and only run into its timeout here.

Edit and Write name their file. A shell command does not (`sed -i`, a heredoc,
a formatter), so after one the hook asks git which files in the checkout the
command ran in are uncommitted and were written while it ran. A failed command
counts too (PostToolUseFailure): `sed … && cargo test` changes the file whether
or not the test passes. What it cannot see: files written by a command that was
sent to the background, or committed by that same command — pre-commit lints
the latter.

The checkout is the one the file is in, so a worktree Claude entered during the
session is linted as well, although CLAUDE_PROJECT_DIR still names the old one.

It also names the wiki pages that document the edited file (per
`docs/doc-sources.toml`), so the docs get updated in the same session as the
code instead of drifting until someone notices. That reminder fires at most
once per page per session, and not at all once the page itself has been edited.

Exit codes (per the Claude Code hook protocol):
  0  -> silent success, nothing to report
  2  -> blocking; stderr is shown back to Claude so it fixes the issue now

The hook is deliberately fail-open: if a linter binary is missing or crashes
for an unrelated reason, we stay quiet (exit 0) rather than derail the session.
"""

import json
import os
import subprocess
import sys
import tempfile
import time

try:
    import tomllib
except ImportError:  # Python < 3.11: clippy falls back to the whole workspace
    tomllib = None

# Edits that can break a hard failure in scripts/check-docs.py: the route ↔
# API-doc and plugin ↔ backend contracts, the wiki pages generated from
# READMEs, and CLAUDE.md importing AGENTS.md.
CHECK_DOCS_FILES = frozenset(
    {
        "CLAUDE.md",
        "AGENTS.md",
        "README.md",
        "plugin/README.md",
        "server-rs/README.md",
        "docs/doc-sources.toml",
        "docs/wiki/Dev-Backend-API.md",
        "plugin/LrGeniusAI.lrdevplugin/APISearchIndex.lua",
        "server-rs/crates/lrg-api/src/lib.rs",
        "server-rs/crates/lrg-chat/src/routes.rs",
    }
)
CHECK_DOCS_DIRS = ("server-rs/crates/lrg-api/src/routes/",)

# Added to a command's duration when looking for the files it wrote: the hook
# starts a moment after the command ends, and some file systems keep whole
# seconds only. Too much merely lints a file a second time.
SHELL_SLACK_SECONDS = 2


def _project_dir() -> str:
    return os.environ.get("CLAUDE_PROJECT_DIR") or os.getcwd()


def _run(cmd, cwd, timeout=60):
    """Run a command. Returns (ran, returncode, output) where ran is False if
    the binary was not found (so we can fail-open)."""
    try:
        proc = subprocess.run(
            cmd,
            cwd=cwd,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=timeout,
        )
        return True, proc.returncode, proc.stdout
    except FileNotFoundError:
        return False, 0, ""
    except subprocess.TimeoutExpired:
        return False, 0, ""


def _git(args, cwd):
    """The output of a git command, or None when it fails. Never takes the
    index lock, which would make a git command running next to it fail."""
    try:
        proc = subprocess.run(
            ["git", *args],
            cwd=cwd,
            capture_output=True,
            text=True,
            timeout=20,
            env={**os.environ, "GIT_OPTIONAL_LOCKS": "0"},
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    return proc.stdout if proc.returncode == 0 else None


def _checkout(directory: str) -> str:
    """The checkout of this project that `directory` is in — the main one or a
    worktree — and the project directory for anything outside the project.
    Always a real path, which is what git names a checkout by."""

    def locate(where):
        out = _git(
            ["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"], where
        )
        lines = (out or "").splitlines()
        return (lines[0], os.path.realpath(lines[1])) if len(lines) == 2 else (None, None)

    project = _project_dir()
    top, common = locate(directory)
    return os.path.realpath(top if top and common == locate(project)[1] else project)


def changed_by_command(repo: str, seconds: float) -> list:
    """The uncommitted files of `repo` written in the last `seconds`."""
    out = _git(["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all"], repo)
    entries = [(line[:2], line[3:]) for line in (out or "").split("\0") if line]
    # In the middle of a merge the files are mostly the other branch's work.
    if any("U" in code or code in ("AA", "DD") for code, _ in entries):
        return []
    since = time.time() - seconds - SHELL_SLACK_SECONDS
    changed = []
    for _, rel in entries:
        path = os.path.join(repo, rel)
        try:
            if os.path.isfile(path) and os.stat(path).st_mtime >= since:
                changed.append(path)
        except OSError:
            continue
    return changed


def _cargo_package(path: str, repo: str):
    """The cargo package owning `path`, or None outside `server-rs/crates/`."""
    crates = os.path.join(repo, "server-rs", "crates")
    rel = os.path.relpath(path, crates)
    if tomllib is None or rel.startswith(".."):
        return None
    manifest = os.path.join(crates, rel.split(os.sep)[0], "Cargo.toml")
    try:
        with open(manifest, "rb") as fh:
            return tomllib.load(fh).get("package", {}).get("name")
    except (OSError, tomllib.TOMLDecodeError):
        return None


def _check_docs_errors(repo: str):
    """The `error:` lines of scripts/check-docs.py, with their indented detail."""
    checker = os.path.join(repo, "scripts", "check-docs.py")
    if not os.path.exists(checker):
        return None
    ran, rc, out = _run([sys.executable, checker], cwd=repo, timeout=90)
    if not ran or rc == 0:
        return None
    kept, keep = [], False
    for line in out.splitlines():
        if line.startswith("error:"):
            keep = True
        elif not line.startswith((" ", "\t")):
            keep = False
        if keep:
            kept.append(line)
    return "\n".join(kept) or None


def lint(paths: list, repo: str):
    """Return a list of problem strings for the given files (empty == clean)."""
    problems = []
    rels = {path: os.path.relpath(path, repo).replace(os.sep, "/") for path in paths}

    lua = [p for p, rel in rels.items() if p.endswith(".lua") and rel.startswith("plugin/")]
    rust = [p for p, rel in rels.items() if p.endswith(".rs") and rel.startswith("server-rs/")]
    python = [p for p in paths if p.endswith(".py")]

    if lua:
        ran, rc, out = _run(["luacheck", *lua], cwd=repo)
        if ran and rc != 0:
            problems.append(f"luacheck:\n{out.strip()}")
        for path in lua:
            ran, rc, out = _run(["stylua", "--check", path], cwd=repo)
            if ran and rc != 0:
                rel = rels[path]
                problems.append(f"stylua: {rel} is not formatted. Run `stylua {rel}`.")

    if rust:
        server_rs = os.path.join(repo, "server-rs")
        ran, rc, out = _run(["cargo", "fmt", "--all", "--", "--check"], cwd=server_rs)
        if ran and rc != 0:
            problems.append(f"cargo fmt: not formatted.\n{out.strip()}")
        if os.environ.get("CARGO_TARGET_DIR") or os.path.isdir(os.path.join(server_rs, "target")):
            packages = {_cargo_package(path, repo) for path in rust}
            if None in packages:
                scope = ["--workspace"]
            else:
                scope = [arg for name in sorted(packages) for arg in ("-p", name)]
            ran, rc, out = _run(
                ["cargo", "clippy", *scope, "--all-targets", "--", "-D", "warnings"],
                cwd=server_rs,
                timeout=180,
            )
            if ran and rc != 0:
                problems.append(f"cargo clippy:\n{out.strip()}")

    if python:
        ran, rc, out = _run(
            [
                "ruff",
                "check",
                "--isolated",
                "--select",
                "E9,F",
                "--output-format",
                "concise",
                *python,
            ],
            cwd=repo,
        )
        if ran and rc != 0:
            problems.append(f"ruff:\n{out.strip()}")

    if any(rel in CHECK_DOCS_FILES or rel.startswith(CHECK_DOCS_DIRS) for rel in rels.values()):
        errors = _check_docs_errors(repo)
        if errors:
            problems.append(f"scripts/check-docs.py:\n{errors}")

    # The TranslatedStrings_*.txt parity check that used to live here was
    # dropped along with the translation files themselves: the plugin now
    # ships LOC() defaults only, so there is nothing left to keep in parity.

    return problems


def _seen_path(session: str) -> str:
    """Per-session scratch file recording which pages we already mentioned."""
    return os.path.join(
        tempfile.gettempdir(), f"lrgenius-docs-reminded-{session or 'nosession'}"
    )


def _seen(session: str) -> set:
    try:
        with open(_seen_path(session)) as fh:
            return {line.strip() for line in fh if line.strip()}
    except OSError:
        return set()


def _remember(session: str, pages) -> None:
    try:
        with open(_seen_path(session), "a") as fh:
            for page in pages:
                fh.write(page + "\n")
    except OSError:
        pass


def docs_reminder(path: str, repo: str, session: str):
    """Name the wiki pages documenting `path`, once per page per session.

    Editing a page counts as handling it, so touching the page first and the
    code afterwards does not produce a reminder for work already done.
    """
    rel = os.path.relpath(path, repo)
    checker = os.path.join(repo, "scripts", "check-docs.py")
    if not os.path.exists(checker):
        return None

    # Editing a page (or the README a page is generated from) counts as
    # having handled it.
    if rel.startswith("docs/wiki/") or rel.endswith("README.md"):
        _remember(session, [rel])
        return None

    ran, rc, out = _run([sys.executable, checker, "--for", rel], cwd=repo, timeout=20)
    if not ran or rc != 0:
        return None

    already = _seen(session)
    pages = [p for p in out.split() if p and p not in already]
    if not pages:
        return None

    _remember(session, pages)
    listed = ", ".join(pages)
    return (
        f"{rel} is documented by {listed}. Check whether this change makes the "
        "page wrong, and update it in this session if so — do not leave it for "
        "later. If the page is still accurate, say so and move on."
    )


def main():
    try:
        payload = json.load(sys.stdin)
    except Exception:
        return 0

    tool_input = payload.get("tool_input") or {}
    named = tool_input.get("file_path")
    if named:
        path = os.path.join(_project_dir(), named)  # `named` alone when absolute
        if not os.path.exists(path):
            return 0
        folder = os.path.realpath(os.path.dirname(path))
        repo = _checkout(folder)
        paths = [os.path.join(folder, os.path.basename(path))]
    else:
        repo = _checkout(payload.get("cwd") or _project_dir())
        paths = changed_by_command(repo, (payload.get("duration_ms") or 0) / 1000)
    if not paths:
        return 0

    problems = lint(paths, repo)
    session = payload.get("session_id") or ""
    # Pages first: a command that changed code and its page needs no reminder.
    paths.sort(key=lambda path: not path.endswith(".md"))
    reminders = [r for r in (docs_reminder(path, repo, session) for path in paths) if r]
    if not problems and not reminders:
        return 0

    rels = [os.path.relpath(path, repo) for path in paths]
    listed = ", ".join(rels[:5]) + (f" and {len(rels) - 5} more" if len(rels) > 5 else "")
    if not problems:
        header = f"Follow-up on {listed}:"
    elif named:
        header = f"Lint issues in {listed} (introduced by this edit). Please fix before continuing:"
    else:
        header = f"Lint issues after the last command, which changed {listed}. Please fix them now:"
    sys.stderr.write(header + "\n\n" + "\n\n".join(problems + reminders) + "\n")
    return 2


if __name__ == "__main__":
    sys.exit(main())
