#!/usr/bin/env bash
# Merge upstream (LrGenius/LrGeniusAI) main into the fork's main and push it.
#
# The fork's main is upstream + fork-only commits + the changes we carry until
# upstream takes them. The push starts fork-image.yml (on: push to main), which
# publishes ghcr.io/<owner>/lrgeniusai:sha-<commit>-aarch64; `lrgenius update`
# then picks it up on the Lightroom Mac.
#
# The merge happens in a temporary worktree, so the checkout you run it from is
# not touched. On a conflict the worktree is kept and its path printed.
#
#   fork/sync.sh             merge and push
#   fork/sync.sh --dry-run   merge only; push nothing
set -euo pipefail

UPSTREAM_URL=https://github.com/LrGenius/LrGeniusAI.git
DRY_RUN=0
case "${1:-}" in
  "") ;;
  --dry-run) DRY_RUN=1 ;;
  *) echo "usage: fork/sync.sh [--dry-run]" >&2; exit 2 ;;
esac

repo=$(git rev-parse --show-toplevel)
cd "$repo"
git remote get-url upstream >/dev/null 2>&1 || git remote add upstream "$UPSTREAM_URL"
git fetch -q upstream main
git fetch -q origin main

behind=$(git rev-list --count origin/main..upstream/main)
if (( behind == 0 )); then
  echo "sync: main already has everything from upstream"
else
  wt=$(mktemp -d "${TMPDIR:-/tmp}/lrgenius-sync.XXXXXX")
  trap 'git -C "$repo" worktree remove --force "$wt" >/dev/null 2>&1 || true' EXIT
  git worktree add -q --detach "$wt" origin/main
  if ! git -C "$wt" merge -q --no-edit -m "Merge upstream main into the fork" upstream/main; then
    trap - EXIT
    echo "sync: upstream/main does not merge cleanly. Resolve it in $wt, commit," >&2
    echo "      and push with: git -C $wt push origin HEAD:main" >&2
    echo "      Then remove the worktree: git worktree remove --force $wt" >&2
    exit 1
  fi
  echo "sync: main takes $behind upstream commit(s)"
  if (( DRY_RUN )); then
    echo "sync: (dry run) nothing pushed"
  else
    if ! git -C "$wt" push -q origin HEAD:refs/heads/main; then
      echo "sync: push refused; most likely origin/main moved while this ran. Run fork/sync.sh again." >&2
      exit 1
    fi
    echo "sync: pushed main $(git -C "$wt" rev-parse --short=7 HEAD); fork-image.yml builds it"
  fi
fi

# What the fork carries on top of upstream, for the record. Commits upstream
# already has under another hash (a rebase or single-commit squash) are left out.
echo "sync: carried on top of upstream:"
git log --no-merges --cherry-pick --right-only --format='  %h %s' upstream/main...origin/main
