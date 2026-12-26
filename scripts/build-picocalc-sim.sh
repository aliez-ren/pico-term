#!/usr/bin/env bash
# Builds picocalc-sim (https://github.com/sg/picocalc-sim, MIT), an instruction-level RP2350 and
# PicoCalc emulator, in poc/picocalc-sim: pinned upstream sources + patches/picocalc-sim/*.patch,
# linked with the PicoCalc drawn by crates/picocalc-chassis.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO="https://github.com/sg/picocalc-sim.git"
COMMIT="b26629637dfaec89d1bad9722d6c4df8c0d1e89e"
PATCH_DIR="$ROOT_DIR/patches/picocalc-sim"
SRC_DIR="$ROOT_DIR/poc/picocalc-sim"
BUILD_DIR="$SRC_DIR/build"

in_src() { git -C "$SRC_DIR" "$@"; }

# The patched sources are the index of $SRC_DIR, so `git diff` there shows edits made since.
# The stamp holds the pin and patches they came from, and that index as a tree.
ensure_sources() {
  local want stamp have="" tree=""
  want="$({ echo "$COMMIT"; cat "$PATCH_DIR"/*.patch; } | git hash-object --stdin)"
  stamp="$SRC_DIR/.git/pico-rex-stamp"

  if [[ -f "$stamp" ]]; then
    read -r have tree <"$stamp"
    [[ "$have" == "$want" ]] && return
    if ! in_src diff --quiet || [[ -n "$(in_src ls-files --others --exclude-standard)" ]] \
      || [[ "$(in_src write-tree)" != "$tree" ]]; then
      echo "The pinned version or its patches changed, but $SRC_DIR has edits of its own." >&2
      echo "Save them (git -C $SRC_DIR diff), remove that folder and run this again." >&2
      exit 1
    fi
  elif [[ -e "$SRC_DIR" && ! -e "$SRC_DIR/.git/pico-rex-incomplete" ]]; then
    echo "$SRC_DIR exists but was not made by this script; move it away first." >&2
    exit 1
  fi

  if [[ ! -d "$SRC_DIR/.git" ]]; then
    git init -q "$SRC_DIR"
    touch "$SRC_DIR/.git/pico-rex-incomplete"
  fi
  if ! in_src cat-file -e "$COMMIT^{commit}" 2>/dev/null; then
    echo "Downloading picocalc-sim ${COMMIT:0:7}..."
    in_src fetch -q --depth 1 "$REPO" "$COMMIT"
  fi
  touch "$SRC_DIR/.git/pico-rex-incomplete"
  rm -f "$stamp"
  in_src -c advice.detachedHead=false checkout -q --force "$COMMIT"
  for patch in "$PATCH_DIR"/*.patch; do
    echo "Applying ${patch##*/}"
    in_src apply --index --whitespace=nowarn "$patch"
  done
  echo "$want $(in_src write-tree)" >"$stamp"
  rm -f "$SRC_DIR/.git/pico-rex-incomplete"
}

ensure_sources

for tool in cmake ninja; do
  command -v "$tool" >/dev/null || { echo "$tool not found; run this in 'nix develop'" >&2; exit 1; }
done

(cd "$ROOT_DIR" && cargo build -q --release -p picocalc-chassis)

# SDL3 comes from the devShell; without it, picocalc-sim downloads and builds its own.
if [[ ! -f "$BUILD_DIR/build.ninja" ]]; then
  cmake -G Ninja -S "$SRC_DIR" -B "$BUILD_DIR" -DCMAKE_BUILD_TYPE=Release \
    -DPICOCALC_SIM_VERSION="${COMMIT:0:7}+pico-rex" \
    -DPICOCALC_SIM_CHASSIS_LIB="$ROOT_DIR/target/release/libpicocalc_chassis.a" \
    -DPICOCALC_SIM_CHASSIS_INCLUDE="$ROOT_DIR/crates/picocalc-chassis/include"
fi
ninja -C "$BUILD_DIR" --quiet picocalc-sim picocalc-sim-mkcard
