---
name: release
description: Walks a maintainer through cutting an LrGeniusAI release — pre-flight on main, the release-note sorting of the merged PRs, the v* tag (the tag is the version), watching release.yml build the Windows/macOS installers, the plugin zip and the Docker images, and reviewing the draft release and its update manifest before the maintainer publishes it. Use when asked to release, tag, ship or publish a version, or to check why a release build failed.
disable-model-invocation: true
---

# Cut a release

**The tag is the version.** Nothing in the repository is bumped by hand: the
checked-in `Info.lua` keeps the placeholder `9.9.9` (build `99991212`), and
CI stamps the real numbers from the tag (`scripts/set_plugin_version.sh`
rewrites `Info.MAJOR/MINOR/REVISION/BUILD`; the backend gets
`LRG_BACKEND_VERSION`, `LRG_BACKEND_RELEASE_TAG` and `LRG_BACKEND_BUILD` at
build time, read by `option_env!` in `lrg-common/src/version.rs`). The plugin
and the backend must then carry the same version: `POST /version/check`
compares them exactly.

Pushing a tag starts a public release build and cannot be taken back quietly.
**Ask the maintainer before pushing it, and never publish the draft
release yourself** — that is their call after reading it.

## 1. Pre-flight

- The commit to release is on `main` and pushed. `validate-tag` in
  `.github/workflows/release.yml` fails a tag that `origin/main` does not
  contain.
- CI on that commit is green (lint-format, lua-tests, server-rs-tests). The
  last one runs only when `server-rs/` changed: if the last change there is
  further back, look at that commit's run.
- server-rs-platforms, which builds Windows and macOS the way the release does,
  is green for the current state of `server-rs/` and `native/`. It runs on
  `main` only weekly, so if either changed since its last green run there,
  start it and wait for it (one to two hours):
  `gh workflow run server-rs-platforms.yml --ref main`.
- The signing secrets are in place: `SIGNPATH_API_TOKEN` for Windows (only
  while `WINDOWS_SIGNING_ENABLED` at the top of `release.yml` is `"true"`; it
  is `"false"` for now, so the Windows installer ships unsigned and the run
  summary says so), and the Apple secrets all or none (a partial set fails
  `validate-tag`).
- The previous tag, for the version number and the notes:
  `git describe --tags --abbrev=0 origin/main`.

## 2. Read what goes into the notes

The release notes are generated from the PRs since the previous tag
(`scripts/generate_release_notes.py`; the rules are under *Release notes* in
`CONTRIBUTING.md`): the text is the `## Release note` section of each PR
description, or the PR title where that is missing; labels or the
`feat:`/`fix:`/`perf:` prefix decide the section. Preview them with the version
you are about to tag:

```bash
GITHUB_TOKEN=$(gh auth token) python3 scripts/generate_release_notes.py \
  --tag vX.Y.Z --target main --output -
```

Then, before the tag:

- draft a note for every PR stderr lists as having none, from its diff and
  description, not from its title alone;
- name the changes worth a highlight that are not marked as one, and draft the
  full text. A release with new features should have at least one highlight;
- point out notes only a developer would understand, notes that promise more
  than the PR ships, and entries in the wrong section (fix the label).

Show the maintainer the drafts. Once they agree, add them to the PR
descriptions (`gh pr edit <n> --body-file`, keeping the rest of the description
as it is) and run the preview again. Nothing in the repository changes.

The tracked `release_notes.md` at the repository root is not this text — CI
writes the real one on the runner. Leave it alone.

## 3. Pick the version and tag

- `vMAJOR.MINOR.PATCH`; a suffix with `-` (`v2.21.0-beta.1`) makes a
  prerelease.
- **Update inside Lightroom or full installer** is decided on each computer: an
  update replaces the plugin and the backend binary, so users whose installed
  MLX sidecar (macOS) or llama.cpp DLLs (Windows) differ from the release's are
  sent to the installer (`scripts/companion_id.py`). If a release changes
  anything else the installer places (the LaunchAgent, `run_hidden.vbs`), say so
  before tagging: `release.yml` can be started by hand on the tag with the
  `breaking_changes` input, which sends everyone to the installer.
- With the maintainer's go-ahead:

```bash
git fetch origin && git checkout main && git pull --ff-only
git tag vX.Y.Z && git push origin vX.Y.Z
```

## 4. Watch the build

`gh run watch` on the run `release.yml` started for the tag. The jobs:

| Job | Makes |
|---|---|
| `validate-tag` | the checks from step 1 |
| `build-and-release` | Windows x64 (`--features llamacpp`, Rust 1.99) and macOS arm64 (MLX only, no llamacpp) installers |
| `build-plugin-only` | the plugin zip (`LrGeniusAI.lrplugin`), for a Docker backend and for updates |
| `build-docker-images` | the images, through `docker-images.yml` |
| `create-release` | the update manifest, the notes, a **draft** release with the assets |
| `publish-docker-manifest` | `vX.Y.Z` and `latest` (plus `-vulkan`, `-cuda`) once the release exists |

On a failure, read the failing step's log (`gh run view --log-failed`), say
which job and why, and propose a fix as a normal PR to `main`. A fixed release
needs a **new** tag — never move or re-push an existing one.

## 5. Review the draft

Open the draft (`gh release view vX.Y.Z`) and check, then report to the
maintainer:

- the assets: the macOS `.pkg`, the Windows `.exe`, the Docker-backend plugin
  zip, one `lrgenius-server-<platform>` binary each for macOS and Windows, and
  `update-manifest-vX.Y.Z.json`;
- the manifest: `version`, `installer_required`, both `platforms` with a sha256
  and `companions` each, and `plugin` — the self-updater (`POST /update/apply`,
  `routes/update.rs`) reads exactly these keys;
- the notes: every user-facing PR under **New**, **Improved** or **Fixed**,
  written for a photographer, and the highlights in full at the top.

The maintainer edits the text if needed and publishes. Afterwards, the docs
that name a version (installation steps, the wiki home) may need a follow-up
PR — check them with `grep` for the previous version.
