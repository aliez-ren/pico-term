#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="1.1.0"
POC_DIR="$ROOT_DIR/poc"
SRC_DIR="$POC_DIR/libghostty-vt"
DEPS_DIR="$POC_DIR/zig-deps/libghostty-vt-$VERSION-deps"

FEATURES="-all,+snapshot,+render-state,+input-encode"
TARGET_MODE="${1:-all}"

ensure_sources() {
  mkdir -p "$POC_DIR"
  if [[ ! -f "$SRC_DIR/build.zig" ]]; then
    echo "Downloading libghostty-vt $VERSION source tarball..."
    curl -fSL "https://release.files.ghostty.org/libghostty-vt/$VERSION/libghostty-vt-$VERSION.tar.gz" \
      -o "$POC_DIR/libghostty-vt-$VERSION.tar.gz"
    mkdir -p "$SRC_DIR"
    tar -xzf "$POC_DIR/libghostty-vt-$VERSION.tar.gz" -C "$SRC_DIR" --strip-components=1
  fi
  if [[ ! -d "$DEPS_DIR" ]]; then
    echo "Downloading libghostty-vt $VERSION deps tarball..."
    curl -fSL "https://release.files.ghostty.org/libghostty-vt/$VERSION/libghostty-vt-$VERSION-deps.tar.gz" \
      -o "$POC_DIR/libghostty-vt-$VERSION-deps.tar.gz"
    mkdir -p "$POC_DIR/zig-deps"
    tar -xzf "$POC_DIR/libghostty-vt-$VERSION-deps.tar.gz" -C "$POC_DIR/zig-deps"
  fi
}

patch_freestanding() {
  # On freestanding microcontrollers (RP2350, 520 KiB SRAM, no virtual memory),
  # libghostty-vt's desktop defaults preheat 4 x ~400 KiB (1.6 MiB!) per PageList
  # in physical SRAM, causing immediate OOM in `Terminal::from_snapshot`.
  # Gate preheat=0 and compact 80x48 std_capacity strictly on `.freestanding`.
  python3 - "$SRC_DIR/src/terminal/PageList.zig" "$SRC_DIR/src/terminal/page.zig" <<'PY'
import sys

pl_path, pg_path = sys.argv[1], sys.argv[2]

with open(pl_path, "r", encoding="utf-8") as f:
    pl = f.read()
old_pl = "const page_preheat = 4;"
new_pl = "const page_preheat = if (native_freestanding) 0 else 4;"
if old_pl in pl:
    pl = pl.replace(old_pl, new_pl, 1)
    with open(pl_path, "w", encoding="utf-8") as f:
        f.write(pl)
elif new_pl not in pl:
    raise SystemExit(f"Expected `{old_pl}` not found in {pl_path}")

with open(pg_path, "r", encoding="utf-8") as f:
    pg = f.read()
old_pg = """pub const std_capacity: Capacity = .{
    .cols = 215,
    .rows = 215,
    .styles = 128,
    .grapheme_bytes = if (builtin.is_test) 512 else 8192,
};"""
new_pg = """pub const std_capacity: Capacity = if (builtin.target.os.tag == .freestanding and !builtin.target.cpu.arch.isWasm()) .{
    .cols = 80,
    .rows = 48,
    .styles = 64,
    .grapheme_bytes = 1024,
} else .{
    .cols = 215,
    .rows = 215,
    .styles = 128,
    .grapheme_bytes = if (builtin.is_test) 512 else 8192,
};"""
if old_pg in pg:
    pg = pg.replace(old_pg, new_pg, 1)
    with open(pg_path, "w", encoding="utf-8") as f:
        f.write(pg)
elif new_pg not in pg:
    raise SystemExit(f"Expected std_capacity block not found in {pg_path}")
PY
}

build_rp2350() {
  patch_freestanding
  echo "Building libghostty-vt $VERSION for RP2350 (thumb-freestanding-eabihf / cortex_m33)..."
  local cache_dir="$POC_DIR/zig-cache-rp2350"
  local out_dir="$POC_DIR/out-rp2350"
  rm -rf "$cache_dir" "$out_dir"
  mkdir -p "$cache_dir" "$out_dir"
  (
    cd "$SRC_DIR"
    ZIG_GLOBAL_CACHE_DIR="$cache_dir" zig build \
      --system "$DEPS_DIR" \
      --prefix "$out_dir" \
      -Dtarget=thumb-freestanding-eabihf \
      -Dcpu=cortex_m33 \
      -Doptimize=ReleaseSmall \
      -Dsimd=false \
      -Dvt-features="$FEATURES"
  )
  echo "RP2350 output: $out_dir/lib/libghostty-vt.a"
}

build_host() {
  echo "Building libghostty-vt $VERSION for host..."
  local cache_dir="$POC_DIR/zig-cache-host"
  local out_dir="$POC_DIR/out-host"
  rm -rf "$cache_dir" "$out_dir"
  mkdir -p "$cache_dir" "$out_dir"
  (
    cd "$SRC_DIR"
    ZIG_GLOBAL_CACHE_DIR="$cache_dir" zig build \
      --system "$DEPS_DIR" \
      --prefix "$out_dir" \
      -Doptimize=ReleaseFast \
      -Dsimd=false \
      -Dvt-features="$FEATURES"
  )
  echo "Host output: $out_dir/lib/libghostty-vt.a"
}

ensure_sources
case "$TARGET_MODE" in
  rp2350) build_rp2350 ;;
  host)   build_host ;;
  all)    build_rp2350; build_host ;;
  *)
    echo "Usage: $0 [rp2350|host|all]" >&2
    exit 1
    ;;
esac
