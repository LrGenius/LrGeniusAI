# Fork only: `lrgenius`, which runs the backend container only while Lightroom
# Classic needs it, from a checkout of the fork kept on main (see fork/README.md).
#
#   lrgenius          start the backend, open Lightroom Classic; stop and back up when it quits
#   lrgenius up       start the backend only
#   lrgenius down     stop the backend
#   lrgenius status   checkout commit, image, container state and /ping
#   lrgenius update   fast-forward the checkout (plugin) to origin/main and pull its image
#   lrgenius token    print the access token (Plug-in Manager > Backend Server)
#   lrgenius logs     follow the backend log
#   lrgenius backup   stop the backend and copy the index volume to LRGENIUS_BACKUPS (keeps 5)
#
# Machine settings: ~/.config/lrgenius/env (zsh syntax, quoted values):
#   LRGENIUS_CHECKOUT    the checkout, kept on main; Lightroom loads its plugin folder
#   LRGENIUS_INDEX_DIR   the plugin's custom DB location (an empty folder on the Mac)
#   LRGENIUS_ORIGINALS   folder holding the originals, mounted read-only
#   LRGENIUS_MODELS      model files (plain files, any filesystem)
#   LRGENIUS_BACKUPS     where `backup` writes .tgz files
#   LRGENIUS_REQUIRE     optional: a path that must exist before starting (an external drive);
#                        also checked from a container, flushing a stale view after a remount
#   LRGENIUS_IMAGE       optional: pin the image (normally derived from the checkout)
#
# The image is ghcr.io/<owner>/lrgeniusai:sha-<commit>-<arch>, where <commit> is
# the newest first-parent commit of the checkout that touched what
# fork-image.yml builds (server-rs, plugin, the workflow). Those are the commits
# its push trigger builds; one that touches only fork/ or docs gets no image,
# and doesn't need one. So plugin and backend come from the same code. Not
# main-aarch64: that tag can lag behind, or be mid-build.

lrgenius() {
  local envfile=~/.config/lrgenius/env
  [[ -r $envfile ]] || { print -u2 "lrgenius: $envfile is missing; see fork/README.md"; return 1; }
  local LRGENIUS_CHECKOUT LRGENIUS_INDEX_DIR LRGENIUS_ORIGINALS LRGENIUS_MODELS \
        LRGENIUS_BACKUPS LRGENIUS_REQUIRE LRGENIUS_IMAGE LRGENIUS_PREVIEWS
  source "$envfile" || return 1
  local pinned=$LRGENIUS_IMAGE   # set in the env file: `update` must not replace or delete it
  local checkout=$LRGENIUS_CHECKOUT
  [[ -d $checkout/fork ]] || { print -u2 "lrgenius: no fork checkout at $checkout (or it is on a branch without fork/); see fork/README.md"; return 1; }
  local compose=$checkout/fork/compose.yml
  local url="http://127.0.0.1:19819"
  local app="Adobe Lightroom Classic"
  # fork-image.yml builds only aarch64 on a push; x64 needs a manual run per commit.
  [[ $(uname -m) == arm64 ]] || { print -u2 "lrgenius: only Apple silicon gets an image on every push; see fork-image.yml"; return 1; }
  local arch=aarch64
  local owner; owner=$(git -C "$checkout" remote get-url origin | sed -E 's#^.*github\.com[:/]##; s#/.*##' | tr '[:upper:]' '[:lower:]')

  # The image fork-image.yml built for commit $1 (see the header).
  _lrgenius_image_for() {
    local built
    built=$(git -C "$checkout" log -1 --first-parent --format=%H "$1" -- \
      server-rs plugin .github/workflows/fork-image.yml) || return 1
    [[ -n $built ]] || { print -u2 "lrgenius: no commit at ${1[1,7]} touches what fork-image.yml builds"; return 1; }
    print "ghcr.io/$owner/lrgeniusai:sha-${built[1,7]}-$arch"
  }

  # Lightroom renders view_photo JPEGs into the per-user temp folder; the compose
  # file mounts it. Resolved each time, created if macOS cleaned it away.
  local tmp; tmp="$(getconf DARWIN_USER_TEMP_DIR)"
  LRGENIUS_PREVIEWS="${tmp%/}/lrgenius-agent-previews"
  mkdir -p "$LRGENIUS_PREVIEWS"
  [[ -n $LRGENIUS_IMAGE ]] || LRGENIUS_IMAGE=$(_lrgenius_image_for HEAD) || return 1
  export LRGENIUS_IMAGE LRGENIUS_INDEX_DIR LRGENIUS_ORIGINALS LRGENIUS_MODELS LRGENIUS_PREVIEWS
  local dc=(docker compose -f "$compose")

  _lrgenius_mounted() {
    [[ -z $LRGENIUS_REQUIRE ]] && return 0
    [[ -d $LRGENIUS_REQUIRE ]] ||
      { print -u2 "lrgenius: $LRGENIUS_REQUIRE is not there (drive not mounted?)"; return 1; }
    # The probes run the backend image; pull it first so a failed pull isn't
    # taken for a stale mount.
    docker image inspect "$LRGENIUS_IMAGE" >/dev/null 2>&1 || docker pull -q "$LRGENIUS_IMAGE" >/dev/null ||
      { print -u2 "lrgenius: could not pull $LRGENIUS_IMAGE"; return 1; }
    _lrgenius_vm_sees "$LRGENIUS_REQUIRE" && return 0
    # After the drive is ejected and mounted again, OrbStack's VM keeps a stale
    # cache entry for the old mount: the Mac sees the drive, every container gets
    # "Bad file descriptor" (and compose fails creating the mount). Dropping the
    # VM's dentry/inode cache clears it without restarting OrbStack, which would
    # stop every other container too.
    print "lrgenius: the Docker VM has a stale view of $LRGENIUS_REQUIRE (drive remounted?); flushing its file cache"
    docker run --rm --privileged --network none --entrypoint sh "$LRGENIUS_IMAGE" \
      -c 'sync; echo 2 > /proc/sys/vm/drop_caches' >/dev/null || true
    _lrgenius_vm_sees "$LRGENIUS_REQUIRE" && return 0
    print -u2 "lrgenius: containers still can't read $LRGENIUS_REQUIRE; restart OrbStack (orb restart) and try again"
    return 1
  }

  # Whether a container can list $1, i.e. the Docker VM's view of it is current.
  _lrgenius_vm_sees() {
    docker run --rm --network none -v "$1:/probe:ro" --entrypoint ls "$LRGENIUS_IMAGE" /probe >/dev/null 2>&1
  }

  # The image is derived from the checked-out commit, and only main's commits
  # get one; elsewhere the plugin and the backend would not match.
  _lrgenius_on_main() {
    git -C "$checkout" rev-parse -q --git-dir >/dev/null 2>&1 ||
      { print -u2 "lrgenius: $checkout is not a git checkout"; return 1; }
    local branch; branch=$(git -C "$checkout" symbolic-ref --short -q HEAD)
    [[ $branch == main ]] && return 0
    print -u2 "lrgenius: $checkout is on ${branch:-a detached HEAD}, not main; git switch main first"
    print -u2 "          (or pin LRGENIUS_IMAGE in $envfile to run this branch's plugin on purpose)"
    return 1
  }

  _lrgenius_up() {
    [[ -n $pinned ]] || _lrgenius_on_main || return 1
    _lrgenius_mounted || return 1
    mkdir -p "$LRGENIUS_MODELS" || return 1
    "${dc[@]}" up -d || return 1
    local i
    for i in {1..30}; do
      curl -gsf "$url/ping" >/dev/null && { print "lrgenius: backend up at $url"; return 0; }
      sleep 1
    done
    print -u2 "lrgenius: backend did not answer /ping; see: lrgenius logs"; return 1
  }

  # Stop the backend (so the index is consistent) and tar the volume. The stop
  # comes first: a missing drive skips only the backup, never the stop.
  _lrgenius_backup() {
    "${dc[@]}" stop >/dev/null 2>&1
    _lrgenius_mounted || { print -u2 "lrgenius: backend stopped, backup skipped"; return 1; }
    mkdir -p "$LRGENIUS_BACKUPS" || return 1
    local file="lrgenius-data-$(date +%Y%m%d-%H%M%S).tgz"
    # Written under another name and renamed when complete, so a failed tar
    # never counts as one of the 5 kept backups.
    docker run --rm --network none -v lrgenius-data:/data:ro -v "$LRGENIUS_BACKUPS:/backup" \
      --entrypoint tar "$LRGENIUS_IMAGE" czf "/backup/$file.partial" -C /data . &&
      mv -f "$LRGENIUS_BACKUPS/$file.partial" "$LRGENIUS_BACKUPS/$file" ||
      { rm -f "$LRGENIUS_BACKUPS/$file.partial"; print -u2 "lrgenius: backup failed"; return 1; }
    ls -1t "$LRGENIUS_BACKUPS"/lrgenius-data-*.tgz(N) | tail -n +6 | while read -r old; do rm -f -- "$old"; done
    print "lrgenius: index backed up to $LRGENIUS_BACKUPS/$file"
  }

  # Everything that can refuse runs first, then the image is pulled, and only
  # then does the checkout move: a build that isn't published yet leaves the
  # checkout (plugin) and the running image as they were.
  _lrgenius_update() {
    if pgrep -xq "$app"; then
      print -u2 "lrgenius: quit Lightroom Classic first (its plugin folder is about to change)"; return 1
    fi
    _lrgenius_on_main || return 1
    if [[ -n $(git -C "$checkout" status --porcelain --untracked-files=no) ]]; then
      print -u2 "lrgenius: $checkout has uncommitted changes; commit or stash them first"; return 1
    fi
    git -C "$checkout" fetch -q origin main || return 1
    local target; target=$(git -C "$checkout" rev-parse FETCH_HEAD)
    local current; current=$(git -C "$checkout" rev-parse HEAD)
    # Local main ahead of (or beside) origin/main: the plugin would be code no
    # image was built from.
    git -C "$checkout" merge-base --is-ancestor "$current" "$target" || {
      print -u2 "lrgenius: local main has commits origin/main doesn't; push them (by PR) or drop them first"
      return 1
    }
    local image; image=$(_lrgenius_image_for "$target") || return 1
    # A pinned image is used whatever the commit, so its absence only warns.
    docker pull -q "$image" >/dev/null || {
      print -u2 "lrgenius: $image is not published yet. Is its build done? gh run list -R $owner/LrGeniusAI -w fork-image.yml"
      [[ -n $pinned ]] || return 1
    }
    if [[ $target == "$current" ]]; then
      print "lrgenius: already at ${target[1,7]}"
    else
      # Only an untracked file in the way can stop it now; git names it.
      git -C "$checkout" merge -q --ff-only "$target" || return 1
      print "lrgenius: main ${current[1,7]} -> ${target[1,7]}"
      git -C "$checkout" log --oneline --first-parent "$current..$target" | sed 's/^/  /'
    fi
    local rc=0
    if [[ -n $pinned ]]; then
      print "lrgenius: LRGENIUS_IMAGE is set in $envfile; still running $pinned, not $image"
    else
      LRGENIUS_IMAGE=$image
    fi
    if docker ps -q --filter name='^geniusai-server$' | grep -q .; then _lrgenius_up || rc=$?; fi
    # Images of earlier commits pile up otherwise; keep the current one. Not when
    # an image is pinned, which may be one of them (or only exist locally).
    if [[ -z $pinned ]]; then
      docker images --format '{{.Repository}}:{{.Tag}}' "ghcr.io/$owner/lrgeniusai" |
        grep -vxF "$image" | xargs -r docker rmi >/dev/null 2>&1
    fi
    return $rc
  }

  case "${1:-run}" in
    run)
      _lrgenius_up || return 1
      open -a "$app" || return 1
      # Wait for Lightroom to appear, then stop the backend once it quits. If it
      # never shows up, leave the backend running rather than stop it under a
      # slow start; `lrgenius down` stops it by hand.
      (
        local i seen=0
        for i in {1..300}; do pgrep -xq "$app" && { seen=1; break; }; sleep 1; done
        (( seen )) || exit 0
        while pgrep -xq "$app"; do sleep 15; done
        _lrgenius_backup
      ) &>/dev/null &!
      print "lrgenius: backend will stop (and back up its index) when Lightroom Classic quits"
      ;;
    up)     _lrgenius_up ;;
    down)   "${dc[@]}" stop ;;
    update) _lrgenius_update ;;
    backup) _lrgenius_backup ;;
    status)
      local branch; branch=$(git -C "$checkout" symbolic-ref --short -q HEAD)
      print "${branch:-HEAD}: $(git -C "$checkout" log -1 --format='%h %s (%cr)')"
      [[ $branch == main ]] || print "        not main: the plugin Lightroom loads is this branch's"
      local running; running=$(docker inspect -f '{{.Config.Image}}' geniusai-server 2>/dev/null)
      print "image:  $LRGENIUS_IMAGE${running:+ (container: $running)}"
      git -C "$checkout" fetch -q origin main 2>/dev/null &&
        [[ $(git -C "$checkout" rev-parse FETCH_HEAD) != $(git -C "$checkout" rev-parse HEAD) ]] &&
        print "        origin/main has moved on; run: lrgenius update"
      "${dc[@]}" ps; curl -gs "$url/ping" && print ;;
    token)  docker exec geniusai-server /app/geniusai-server token ;;
    logs)   "${dc[@]}" logs -f ;;
    *)      print -u2 "usage: lrgenius [run|up|down|status|update|token|logs|backup]"; return 2 ;;
  esac
}
