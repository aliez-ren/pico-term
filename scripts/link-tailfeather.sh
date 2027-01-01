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
  # scripts/test-tailscale/run.sh has folders of its own. With --target-dir Cargo would refuse those that
  # it did not make itself.
  for target in "$ROOT_DIR"/firmware/target{,/tailscale,/tailscale-relay}; do
    [[ ! -d "$target" ]] || (cd "$ROOT_DIR/firmware" && CARGO_TARGET_DIR="$target" cargo clean --quiet --release \
      -p tailfeather -p tailfeather-reactor -p wirefeather -p embedded-tls \
      -p embassy-net -p smoltcp -p curve25519-dalek@4.1.4 -p curve25519-dalek@5.1.1)
  done
fi
