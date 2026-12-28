#!/usr/bin/env bash
# Formats every crate but those in firmware/vendor. With `--check` it only tells what is not formatted.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ $# -gt 1 || ( $# -eq 1 && "$1" != --check ) ]]; then
  echo "Usage: $0 [--check]"
  [[ "$1" == -h || "$1" == --help ]]
  exit
fi

status=0
(cd "$ROOT_DIR" && cargo fmt --all -- "$@") || status=1
# Not with `--all`, which takes what is in firmware/vendor too.
(cd "$ROOT_DIR/firmware" && cargo fmt -- "$@") || status=1
if [[ $status -ne 0 && "${1:-}" == --check ]]; then
  echo "Not formatted. Run ./scripts/fmt.sh" >&2
fi
exit $status
