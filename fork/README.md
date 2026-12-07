# Fork tooling

This folder exists only in the zookanalytics fork. It never goes upstream, and
nothing upstream touches it, so merging upstream never conflicts here.

## Branches

Whatever is on the fork's `main` is what runs on the Lightroom Mac.

| Branch | What it is | How it moves |
| --- | --- | --- |
| `main` | upstream `main` + fork-only commits (this folder, `fork-image.yml`, CI fixes for a fork) + the features the fork carries until upstream takes them | `fork/sync.sh` merges upstream in; everything else arrives by PR |
| feature branches (`feat/…`) | one change each, based on **upstream** `main`, opened as a PR to `LrGenius/LrGeniusAI` | by hand; rebase onto `upstream/main` when it conflicts |

Feature branches never contain fork tooling, so a PR to upstream shows only
the change.

Every push to `main` that touches `server-rs/`, `plugin/` or `fork-image.yml`
builds `ghcr.io/zookanalytics/lrgeniusai:sha-<commit>-aarch64` (and moves
`main-aarch64`). The Lightroom Mac runs the plugin from a checkout kept on `main`
and the image built from the newest commit there that touched those paths, so
the two always match.

## Carrying a change

1. Branch from `upstream/main`, make the change, open the PR upstream.
2. Open a PR from the same branch to the fork's `main` and merge it. That
   push builds the image.
3. If upstream asks for changes, add them to the branch as new commits and
   open another PR from it to the fork's `main`. If the branch had to be
   rebased, its commits have new hashes and merging it again would bring the
   change in twice: bring only the new commits over instead (a PR from a
   branch off the fork's `main` with them cherry-picked).
4. Once upstream merges it, nothing to do: the next `sync.sh` brings it in,
   and git sees the same change on both sides.
5. If upstream rejects it and the fork should drop it, revert it on `main`
   (`git revert`, by PR). A squash-merged PR is one commit to revert; a
   merge commit needs `git revert -m 1 <merge>`.

What the fork carries is printed by every `sync.sh` run, or:

```bash
git fetch upstream main && git fetch origin main
git log --no-merges --cherry-pick --right-only --format='%h %s' upstream/main...origin/main
```

## Updating

From a dev checkout of the fork:

```bash
fork/sync.sh            # merge upstream/main into main and push; the push starts the build
fork/sync.sh --dry-run  # the same merge in a scratch worktree; pushes nothing
```

A merge that conflicts stops `sync.sh` with its scratch worktree left in
place and the commands to finish it printed.

When the build is done (about 20–30 minutes cold), on the Lightroom Mac, with
Lightroom closed:

```bash
lrgenius update         # fast-forwards the checkout to origin/main, pulls its image
```

`update` pulls the image before it touches the checkout, so if the build isn't
finished, nothing changes. Watch the build with
`gh run list -R zookanalytics/LrGeniusAI -w fork-image.yml`.

## One-time setup on the Lightroom Mac

1. The checkout Lightroom runs from is `~/Code/ZookAnalytics/LrGeniusAI`,
   kept on `main`. Development happens elsewhere (isolated agent
   environments, which push branches and open PRs), so this checkout only
   follows `main`. `lrgenius`, `up` and `update` refuse to run on another
   branch (only `main`'s commits get an image), unless `LRGENIUS_IMAGE` is
   pinned; `update` also refuses with uncommitted changes or with local
   commits that aren't on `origin/main`. Checking out another branch here
   changes the plugin Lightroom loads, and a branch without `fork/` takes the
   helper away.

2. `~/.config/lrgenius/env`, plain `NAME="value"` lines (no `export`):

   ```zsh
   LRGENIUS_CHECKOUT="$HOME/Code/ZookAnalytics/LrGeniusAI"
   LRGENIUS_INDEX_DIR="$HOME/Library/Application Support/LrGeniusAI-index"
   LRGENIUS_ORIGINALS="/Volumes/T7 Shield"
   LRGENIUS_MODELS="/Volumes/T7 Shield/Photography/LrGeniusAI/models"
   LRGENIUS_BACKUPS="/Volumes/T7 Shield/Photography/LrGeniusAI/index-backups"
   LRGENIUS_REQUIRE="/Volumes/T7 Shield/Photography"
   ```

3. Load the helper from the checkout, e.g. `~/.zsh/lrgenius.zsh`:

   ```zsh
   [[ -r ~/Code/ZookAnalytics/LrGeniusAI/fork/lrgenius.zsh ]] &&
     source ~/Code/ZookAnalytics/LrGeniusAI/fork/lrgenius.zsh
   ```

4. Lightroom loads the plugin from the checkout: Plug-in Manager → Add →
   `LrGeniusAI/plugin/LrGeniusAI.lrdevplugin`. Remove any other copy
   first (e.g. one in `~/Library/Application Support/Adobe/Lightroom/Modules`):
   two plugins with the same ID conflict. Settings carry over, since they are
   keyed by the plugin's ID.

5. The ghcr package is private when it's first created. Make it public in its
   package settings on GitHub, or `docker login ghcr.io` once.

`LRGENIUS_REQUIRE` is also checked from inside a container. Ejecting and
remounting the drive leaves OrbStack's VM with a stale view of it: the Mac
sees the drive, containers get "Bad file descriptor". When that happens the
helper flushes the VM's file cache (no OrbStack restart, so other containers
keep running) and checks again; only if that fails does it ask for
`orb restart`.

Plugin settings, as before: Backend Server URL `http://localhost:19819`,
custom DB location = `LRGENIUS_INDEX_DIR` written out in full (no `~`).

Access token: with a `localhost` URL the plugin reads
`~/Library/Application Support/LrGeniusAI/api-token` if it exists, and sends
that instead of a pasted token. That file belongs to a native backend; with
the container, either remove it or write the container's token into it:
`lrgenius token > ~/Library/Application\ Support/LrGeniusAI/api-token`.

## Versions

The fork build carries dev versions on purpose: the backend reports
`0.0.0-dev` and the plugin keeps the `9.9.9` placeholder it has in git. The
backend accepts that pair, and the plugin never offers an upstream release
over it. Decline any "update backend" offer anyway: it would patch the
container, not the image.

## Don't

- Run `docker-compose-dev.yml` while this backend is up: both use the
  container name `geniusai-server` and port 19819.
- Leave this checkout on another branch while Lightroom runs: the plugin
  is whatever is checked out.
- Put this folder's files outside `fork/`, or change upstream files for fork
  reasons other than CI: every such line is a future merge conflict.
