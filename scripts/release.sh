#!/usr/bin/env bash
# Makes a new version: writes it into firmware/Cargo.toml, commits that, and pushes it to `main` with the
# tag. GitHub then builds the release that devices update to, see .github/workflows/firmware.yml.
set -euo pipefail

if [[ $# -ne 1 || ! "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Usage: $0 1.2.3" >&2
  exit 2
fi
VERSION="$1"
cd "$(dirname "${BASH_SOURCE[0]}")/.."

fail() { echo "$1" >&2; exit 1; }
[[ "$(git branch --show-current)" == main ]] || fail "This is not the branch main"
[[ -z "$(git status --porcelain --untracked-files=no)" ]] || fail "There are changes that are not committed"
git fetch --quiet --tags origin main
git merge-base --is-ancestor origin/main HEAD || fail "origin/main has commits that are not here"
! git rev-parse --quiet --verify "refs/tags/v$VERSION" >/dev/null || fail "There is a v$VERSION already"

current="$(sed -n 's/^version = "\(.*\)"/\1/p' firmware/Cargo.toml | head -1)"
if [[ "$current" != "$VERSION" ]]; then
  # The first one is that of the package.
  awk -v version="$VERSION" '!done && /^version = / { $0 = "version = \"" version "\""; done = 1 } 1' \
    firmware/Cargo.toml >firmware/Cargo.toml.new
  mv firmware/Cargo.toml.new firmware/Cargo.toml
  # Writes it into Cargo.lock.
  (cd firmware && cargo metadata --format-version 1 >/dev/null)
  git commit --quiet -m "Release $VERSION" firmware/Cargo.toml firmware/Cargo.lock
fi
git tag "v$VERSION"
git push --atomic origin main "v$VERSION"
echo "GitHub builds it now: gh run watch"
