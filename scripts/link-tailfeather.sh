#!/usr/bin/env bash
# Links firmware/vendor/tailfeather to the patched sources, which the firmware needs to build.
# TAILFEATHER: a folder with your own to use instead.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LINK="$ROOT_DIR/firmware/vendor/tailfeather"

before="$(readlink "$LINK" || true)"
if [[ -n "${TAILFEATHER:-}" ]]; then
  ln -sfn "$(realpath "$TAILFEATHER")" "$LINK"
else
  # Nix does not replace a link to a folder of your own.
  [[ "$(readlink "$LINK" || true)" == /nix/store/* ]] || rm -f "$LINK"
  nix build "$ROOT_DIR#tailfeather" --out-link "$LINK"
fi

# Cargo looks for newer files, and all of Nix's are from 1970: it would go on with the old build.
if [[ "$(readlink "$LINK")" != "$before" ]]; then
  (cd "$ROOT_DIR/firmware" && cargo clean --quiet --release -p tailfeather -p tailfeather-reactor -p wirefeather)
fi
