#!/bin/sh
# Moves the device branch onto a new upstream Oxigram release.
#
#   tools/sync-upstream.sh                 # which tags are newer than our base
#   tools/sync-upstream.sh v0.5.0          # rebase our commits onto that tag
#   tools/sync-upstream.sh v0.5.0 --patch  # ... and export patches/ for the record
#
# Our commits only touch the hunks listed in DEVICE.md, so a rebase normally goes
# through untouched. If it stops, resolve it in the files that carry an `XREAL:`
# comment and continue with `git rebase --continue`.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

TAG=${1:-}
if [ -z "$TAG" ]; then
    echo "base we sit on: $(git describe --tags --abbrev=0 "$(git merge-base HEAD origin/main 2>/dev/null || echo HEAD)" 2>/dev/null || echo '?')"
    echo
    git fetch --tags upstream
    echo "upstream tags:"
    git tag --list 'v*' --sort=-v:refname | head -15
    echo
    echo "run: tools/sync-upstream.sh <tag>"
    exit 0
fi

git fetch --tags upstream
if ! git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then
    echo "no such tag: $TAG" >&2
    exit 1
fi

OLD=$(git merge-base HEAD "$TAG")
COUNT=$(git rev-list --count "$OLD..HEAD")
echo "rebasing $COUNT of our commits from $OLD onto $TAG"
git rebase --onto "$TAG" "$OLD"

echo
echo "our hunks that touch upstream files (the ones a rebase can trip on):"
git diff --stat "$TAG" HEAD -- native/src/main.rs native/Cargo.toml \
    native/src/single.rs native/src/files.rs native/src/sending.rs native/src/audio.rs

if [ "${2:-}" = "--patch" ]; then
    mkdir -p patches
    rm -f patches/*.patch
    git format-patch "$TAG"..HEAD -o patches >/dev/null
    echo "patches written to patches/"
fi

echo
echo "next: tools/build-device.sh  (or let the device workflow build it)"
