#!/usr/bin/env bash
# Gets what .github/workflows/firmware.yml builds with, the devShell `ci` and the sources of tailfeather,
# from a folder that GitHub caches, or makes both and that folder. From the folder it takes neither
# nixpkgs nor Zig. In the store there is then only what the build needs, 2 GB.
set -euo pipefail

if [[ $# -ne 1 || "$1" == -* ]]; then
  echo "Usage: $0 folder" >&2
  exit 2
fi
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CACHE="$(realpath -m "$1")"

if [[ ! -f "$CACHE/paths" ]]; then
  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT
  nix develop "$ROOT_DIR#ci" --profile "$work/shell" -c true
  shell="$(realpath "$work/shell")"
  tailfeather="$(nix build "$ROOT_DIR#tailfeather" --no-link --print-out-paths)"
  nix copy --to "file://$CACHE?compression=zstd&parallel-compression=true" "$shell" "$tailfeather"
  # Last, as this says that the folder is complete.
  printf '%s\n' "$shell" "$tailfeather" >"$CACHE/paths"
fi

mapfile -t paths <"$CACHE/paths"
# GitHub's cache is as trustworthy as this repository, whose workflows alone write to it.
nix copy --from "file://$CACHE" --no-check-sigs "${paths[@]}"
echo "CI_SHELL=${paths[0]}"
echo "TAILFEATHER=${paths[1]}"
