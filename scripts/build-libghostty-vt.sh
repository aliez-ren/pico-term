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
  # On freestanding microcontrollers (RP2350, 520 KiB SRAM, no virtual memory):
  # 1. PageList.zig: preheat=4 x ~400 KiB = 1.6 MiB/screen in physical SRAM -> OOM.
  # 2. page.zig: std_capacity=215x215 (~400 KiB/page) -> compact 80x48 (~36 KiB/page).
  # 3. snapshot/grid.zig:
  #    - Remap(u16) allocates 2 x 136 KiB = 272 KiB flat [65536]u16 arrays per page
  #      decode -> replace with AutoHashMapUnmanaged (~1 KiB) on freestanding.
  #    - Add decodeWithSkip(..., skip_rows) so incidental history rows above the active
  #      viewport inside a desktop server's 200-500 row active page are discarded on the
  #      wire with 0 bytes of SRAM instead of allocating 200-300 KiB per screen.
  # 4. snapshot/page.zig & snapshot/screen.zig:
  #    - Call decoder.setMaxRows(options.rows) on freestanding so each screen's page only
  #      allocates the tail rows needed to cover the active viewport, and clamp over-
  #      provisioned desktop capacity hints (styles/hyperlinks/graphemes/strings).
  # 5. render.zig: size each row's cells exactly. `resize` over-allocates by half for growth
  #    that never comes: ~50 KiB of the render state's ~150 KiB at 80x39.
  python3 - \
    "$SRC_DIR/src/terminal/PageList.zig" \
    "$SRC_DIR/src/terminal/page.zig" \
    "$SRC_DIR/src/terminal/snapshot/grid.zig" \
    "$SRC_DIR/src/terminal/snapshot/page.zig" \
    "$SRC_DIR/src/terminal/snapshot/screen.zig" \
    "$SRC_DIR/src/terminal/render.zig" <<'PY'
import sys

pl_path, pg_path, grid_path, spg_path, scr_path, rnd_path = sys.argv[1:7]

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
    .rows = 40,
    .styles = 48,
    .grapheme_bytes = 512,
} else .{
    .cols = 215,
    .rows = 215,
    .styles = 128,
    .grapheme_bytes = if (builtin.is_test) 512 else 8192,
};"""
prev_pg = """pub const std_capacity: Capacity = if (builtin.target.os.tag == .freestanding and !builtin.target.cpu.arch.isWasm()) .{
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
elif prev_pg in pg:
    pg = pg.replace(prev_pg, new_pg, 1)
    with open(pg_path, "w", encoding="utf-8") as f:
        f.write(pg)
elif new_pg not in pg:
    raise SystemExit(f"Expected std_capacity block not found in {pg_path}")

with open(grid_path, "r", encoding="utf-8") as f:
    gr = f.read()
gr_changed = False

marker = "fn Remap(comptime Id: type) type {\n    if (@import(\"builtin\").target.os.tag == .freestanding"
old_gr = "fn Remap(comptime Id: type) type {\n    return struct {"
new_gr = """fn Remap(comptime Id: type) type {
    if (@import("builtin").target.os.tag == .freestanding and !@import("builtin").target.cpu.arch.isWasm()) {
        return struct {
            const Self = @This();
            pub const capacity = std.math.maxInt(Id) + 1;
            map: std.AutoHashMapUnmanaged(Id, Id),
            alloc: ?Allocator,

            pub const empty: Self = .{ .map = .empty, .alloc = null };

            pub fn init(alloc: Allocator) Allocator.Error!Self {
                return .{ .map = .empty, .alloc = alloc };
            }

            pub fn deinit(self: *Self, alloc: Allocator) void {
                self.map.deinit(alloc);
                self.* = undefined;
            }

            pub fn put(self: *Self, encoded: Id, native: Id) void {
                if (self.alloc) |a| {
                    self.map.put(a, encoded, native) catch {};
                }
            }

            pub fn contains(self: *const Self, encoded: Id) bool {
                return self.map.contains(encoded);
            }

            pub inline fn get(self: *const Self, encoded: Id) Id {
                return self.map.get(encoded) orelse 0;
            }
        };
    }
    return struct {"""
if marker not in gr:
    if old_gr not in gr:
        raise SystemExit(f"Expected Remap(Id) not found in {grid_path}")
    gr = gr.replace(old_gr, new_gr, 1)
    gr_changed = True

old_gdec = """pub fn decode(
    page: *TerminalPage,
    reader: *std.Io.Reader,
    style_remap: *const StyleRemap,
    hyperlink_remap: *const HyperlinkRemap,
) DecodeError!void {
    for (0..page.size.rows) |y| {"""
new_gdec = """pub fn decode(
    page: *TerminalPage,
    reader: *std.Io.Reader,
    style_remap: *const StyleRemap,
    hyperlink_remap: *const HyperlinkRemap,
) DecodeError!void {
    return decodeWithSkip(page, reader, style_remap, hyperlink_remap, 0);
}

pub fn decodeWithSkip(
    page: *TerminalPage,
    reader: *std.Io.Reader,
    style_remap: *const StyleRemap,
    hyperlink_remap: *const HyperlinkRemap,
    skip_rows: u16,
) DecodeError!void {
    for (0..skip_rows) |_| {
        var row_header_bytes: [3]u8 = undefined;
        if (reader.bufferedLen() >= 3) {
            row_header_bytes = reader.buffered()[0..3].*;
            reader.toss(3);
        } else {
            try reader.readSliceAll(&row_header_bytes);
        }
        const row_header: Row = @bitCast(row_header_bytes[0]);
        const count = std.mem.readInt(u16, row_header_bytes[1..3], .little);
        if (count > page.size.cols) return error.InvalidRowCellCount;
        if (count > 0) {
            try reader.discardAll(@as(usize, count) * row_header.cell_width.size());
        }
    }

    for (0..page.size.rows) |y| {"""
if "pub fn decodeWithSkip(" not in gr:
    if old_gdec not in gr:
        raise SystemExit(f"Expected grid.decode signature not found in {grid_path}")
    gr = gr.replace(old_gdec, new_gdec, 1)
    gr_changed = True

old_gcall = "    try decodeGraphemes(page, reader);"
new_gcall = "    try decodeGraphemes(page, reader, skip_rows);"
if new_gcall not in gr:
    if old_gcall not in gr:
        raise SystemExit(f"Expected decodeGraphemes call not found in {grid_path}")
    gr = gr.replace(old_gcall, new_gcall, 1)
    gr_changed = True

old_gfn = """fn decodeGraphemes(
    page: *TerminalPage,
    reader: *std.Io.Reader,
) DecodeError!void {"""
new_gfn = """fn decodeGraphemes(
    page: *TerminalPage,
    reader: *std.Io.Reader,
    skip_rows: u16,
) DecodeError!void {"""
if new_gfn not in gr:
    if old_gfn not in gr:
        raise SystemExit(f"Expected decodeGraphemes fn not found in {grid_path}")
    gr = gr.replace(old_gfn, new_gfn, 1)
    gr_changed = True

old_gy = """            if (y >= page.size.rows or x >= page.size.cols) {
                break :target null;
            }
            const row = page.getRow(y);"""
new_gy = """            if (y < skip_rows or y - skip_rows >= page.size.rows or x >= page.size.cols) {
                break :target null;
            }
            const row = page.getRow(y - skip_rows);"""
if new_gy not in gr:
    if old_gy not in gr:
        raise SystemExit(f"Expected decodeGraphemes y bounds check not found in {grid_path}")
    gr = gr.replace(old_gy, new_gy, 1)
    gr_changed = True

if gr_changed:
    with open(grid_path, "w", encoding="utf-8") as f:
        f.write(gr)

with open(spg_path, "r", encoding="utf-8") as f:
    spg = f.read()
spg_changed = False

old_rel = """    var style_it = style_remap.seen.iterator(.{});
    while (style_it.next()) |encoded_id| {
        const id = style_remap.entries[encoded_id];
        if (id != 0) page.styles.release(page.memory, id);
    }

    // Hyperlink insertion likewise creates one temporary reference for every
    // accepted wire table entry. Release through the encoded-ID remap rather
    // than the native set so duplicate values which deduplicated to the same
    // native ID each surrender their own reference.
    var hyperlink_it = hyperlink_remap.seen.iterator(.{});
    while (hyperlink_it.next()) |encoded_id| {
        const id = hyperlink_remap.entries[encoded_id];
        if (id != 0) page.hyperlink_set.release(page.memory, id);
    }"""
new_rel = """    if (@hasField(@TypeOf(style_remap), "map")) {
        var style_it = style_remap.map.valueIterator();
        while (style_it.next()) |id_ptr| {
            if (id_ptr.* != 0) page.styles.release(page.memory, id_ptr.*);
        }
        var hyperlink_it = hyperlink_remap.map.valueIterator();
        while (hyperlink_it.next()) |id_ptr| {
            if (id_ptr.* != 0) page.hyperlink_set.release(page.memory, id_ptr.*);
        }
    } else {
        var style_it = style_remap.seen.iterator(.{});
        while (style_it.next()) |encoded_id| {
            const id = style_remap.entries[encoded_id];
            if (id != 0) page.styles.release(page.memory, id);
        }
        var hyperlink_it = hyperlink_remap.seen.iterator(.{});
        while (hyperlink_it.next()) |encoded_id| {
            const id = hyperlink_remap.entries[encoded_id];
            if (id != 0) page.hyperlink_set.release(page.memory, id);
        }
    }"""
if old_rel in spg:
    spg = spg.replace(old_rel, new_rel, 1)
    spg_changed = True
elif new_rel not in spg:
    raise SystemExit(f"Expected remap release loop not found in {spg_path}")

old_dec_struct = """pub const Decoder = struct {
    record_reader: record.Reader,
    header: Header,"""
new_dec_struct = """pub const Decoder = struct {
    record_reader: record.Reader,
    header: Header,
    skip_rows: u16 = 0,"""
if "skip_rows: u16 = 0," not in spg:
    if old_dec_struct not in spg:
        raise SystemExit(f"Expected page.Decoder struct not found in {spg_path}")
    spg = spg.replace(old_dec_struct, new_dec_struct, 1)
    spg_changed = True

old_dec_init = """        self.header = try Header.decode(self.record_reader.payloadReader());
        _ = try self.header.pageCapacity();
    }

    /// Return the exact native capacity advertised by the PAGE header.
    /// This is the smallest capacity `decode` accepts.
    pub fn capacity(self: *const Decoder) TerminalPageCapacity {
        return self.header.pageCapacity() catch unreachable;
    }"""
new_dec_init = """        self.skip_rows = 0;
        self.header = try Header.decode(self.record_reader.payloadReader());
        _ = try self.header.pageCapacity();
    }

    /// Keep only the final `max_rows` rows of this page, discarding any older
    /// incidental history prefix directly on the wire to save SRAM.
    pub fn setMaxRows(self: *Decoder, max_rows: u16) void {
        if (max_rows > 0 and self.header.rows > max_rows) {
            self.skip_rows = self.header.rows - max_rows;
        } else {
            self.skip_rows = 0;
        }
    }

    /// Return the exact native capacity advertised by the PAGE header.
    /// This is the smallest capacity `decode` accepts.
    pub fn capacity(self: *const Decoder) TerminalPageCapacity {
        return self.header.pageCapacityWithRows(self.header.rows - self.skip_rows) catch unreachable;
    }"""
if "pub fn setMaxRows(" not in spg:
    if old_dec_init not in spg:
        raise SystemExit(f"Expected page.Decoder.init/capacity not found in {spg_path}")
    spg = spg.replace(old_dec_init, new_dec_init, 1)
    spg_changed = True

old_dec_size = """        destination.size = .{
            .cols = self.header.columns,
            .rows = self.header.rows,
        };"""
new_dec_size = """        destination.size = .{
            .cols = self.header.columns,
            .rows = self.header.rows - self.skip_rows,
        };"""
if new_dec_size not in spg:
    if old_dec_size not in spg:
        raise SystemExit(f"Expected destination.size assignment not found in {spg_path}")
    spg = spg.replace(old_dec_size, new_dec_size, 1)
    spg_changed = True

old_body_calls = [
    (
        """            try decodePayloadBody(
                self.record_reader.payloadReader(),
                alloc,
                destination,
                self.header,
            );""",
        """            try decodePayloadBody(
                self.record_reader.payloadReader(),
                alloc,
                destination,
                self.header,
                self.skip_rows,
            );""",
    ),
    (
        """            try decodePayloadBody(
                &staged_reader,
                alloc,
                destination,
                self.header,
            );""",
        """            try decodePayloadBody(
                &staged_reader,
                alloc,
                destination,
                self.header,
                self.skip_rows,
            );""",
    ),
    (
        "    try decodePayloadBody(reader, alloc, &page, header);",
        "    try decodePayloadBody(reader, alloc, &page, header, 0);",
    ),
]
for old_c, new_c in old_body_calls:
    if new_c not in spg:
        if old_c not in spg:
            raise SystemExit(f"Expected decodePayloadBody call not found in {spg_path}:\n{old_c}")
        spg = spg.replace(old_c, new_c)
        spg_changed = True

old_body_sig = """fn decodePayloadBody(
    reader: *std.Io.Reader,
    alloc: Allocator,
    page: *TerminalPage,
    header: Header,
) PayloadDecodeError!void {"""
new_body_sig = """fn decodePayloadBody(
    reader: *std.Io.Reader,
    alloc: Allocator,
    page: *TerminalPage,
    header: Header,
    skip_rows: u16,
) PayloadDecodeError!void {"""
if new_body_sig not in spg:
    if old_body_sig not in spg:
        raise SystemExit(f"Expected decodePayloadBody signature not found in {spg_path}")
    spg = spg.replace(old_body_sig, new_body_sig, 1)
    spg_changed = True

old_gdec_call = """    try grid.decode(
        page,
        reader,
        &style_remap,
        &hyperlink_remap,
    );"""
new_gdec_call = """    try grid.decodeWithSkip(
        page,
        reader,
        &style_remap,
        &hyperlink_remap,
        skip_rows,
    );"""
if new_gdec_call not in spg:
    if old_gdec_call not in spg:
        raise SystemExit(f"Expected grid.decode call not found in {spg_path}")
    spg = spg.replace(old_gdec_call, new_gdec_call, 1)
    spg_changed = True

old_cap = """    fn pageCapacity(self: Header) CapacityError!TerminalPageCapacity {
        if (self.columns == 0 or self.rows == 0) {
            return error.InvalidDimensions;
        }

        // See `hyperlinkCapacityBytes` for how one hint sizes both
        // hyperlink tables. A saturated hint means the encoded page's
        // map was larger than the hint can say, so size the map for
        // every cell of the page: a page can't have more linked cells
        // than cells, so the payload always fits.
        const hyperlink_items = @divFloor(
            @as(usize, self.hyperlink_capacity_bytes),
            hyperlink_item_size,
        );
        const hyperlink_cells: usize = if (hyperlink_items >= max_hinted_hyperlink_items)
            @as(usize, self.columns) * @as(usize, self.rows)
        else
            hyperlink_items * terminal_page.hyperlink_cell_multiplier;
        const cap: TerminalPageCapacity = .{
            .cols = self.columns,
            .rows = self.rows,
            .styles = self.style_capacity,
            .hyperlink_bytes = self.hyperlink_capacity_bytes,
            .hyperlink_cells = @intCast(@min(hyperlink_cells, std.math.maxInt(u16))),
            .grapheme_bytes = self.grapheme_capacity_bytes,
            .string_bytes = self.string_capacity_bytes,
        };

        const page_layout = TerminalPage.layout(cap);
        if (page_layout.total_size > max_page_size) {
            return error.PageTooLarge;
        }

        return cap;
    }"""
new_cap = """    fn pageCapacity(self: Header) CapacityError!TerminalPageCapacity {
        return self.pageCapacityWithRows(self.rows);
    }

    fn pageCapacityWithRows(self: Header, kept_rows: u16) CapacityError!TerminalPageCapacity {
        if (self.columns == 0 or kept_rows == 0) {
            return error.InvalidDimensions;
        }

        const is_embedded = @import("builtin").target.os.tag == .freestanding and
            !@import("builtin").target.cpu.arch.isWasm();

        const cap: TerminalPageCapacity = if (is_embedded) .{
            .cols = self.columns,
            .rows = kept_rows,
            .styles = @min(self.style_capacity, @max(self.style_count +| 8, 16)),
            .hyperlink_bytes = 0,
            .hyperlink_cells = 0,
            .grapheme_bytes = @min(self.grapheme_capacity_bytes, 1024),
            .string_bytes = 0,
        } else cap: {
            const hyperlink_items = @divFloor(
                @as(usize, self.hyperlink_capacity_bytes),
                hyperlink_item_size,
            );
            const hyperlink_cells: usize = if (hyperlink_items >= max_hinted_hyperlink_items)
                @as(usize, self.columns) * @as(usize, kept_rows)
            else
                hyperlink_items * terminal_page.hyperlink_cell_multiplier;
            break :cap .{
                .cols = self.columns,
                .rows = kept_rows,
                .styles = self.style_capacity,
                .hyperlink_bytes = self.hyperlink_capacity_bytes,
                .hyperlink_cells = @intCast(@min(hyperlink_cells, std.math.maxInt(u16))),
                .grapheme_bytes = self.grapheme_capacity_bytes,
                .string_bytes = self.string_capacity_bytes,
            };
        };

        const page_layout = TerminalPage.layout(cap);
        if (page_layout.total_size > max_page_size) {
            return error.PageTooLarge;
        }

        return cap;
    }"""
if "fn pageCapacityWithRows(" not in spg:
    if old_cap not in spg:
        raise SystemExit(f"Expected Header.pageCapacity not found in {spg_path}")
    spg = spg.replace(old_cap, new_cap, 1)
    spg_changed = True

if spg_changed:
    with open(spg_path, "w", encoding="utf-8") as f:
        f.write(spg)

with open(scr_path, "r", encoding="utf-8") as f:
    scr = f.read()
old_scr = """        for (0..header.page_count) |i| {
            var decoder: page.Decoder = undefined;
            try decoder.init(source, try record.nextHeader(source));"""
new_scr = """        for (0..header.page_count) |i| {
            var decoder: page.Decoder = undefined;
            try decoder.init(source, try record.nextHeader(source));
            if (comptime @import("builtin").target.os.tag == .freestanding and !@import("builtin").target.cpu.arch.isWasm()) {
                decoder.setMaxRows(options.rows);
            }"""
if "decoder.setMaxRows(options.rows);" not in scr:
    if old_scr not in scr:
        raise SystemExit(f"Expected screen.decode page loop not found in {scr_path}")
    scr = scr.replace(old_scr, new_scr, 1)
    with open(scr_path, "w", encoding="utf-8") as f:
        f.write(scr)

with open(rnd_path, "r", encoding="utf-8") as f:
    rnd = f.read()
old_rnd = "            try cells.resize(b.alloc, b.cols);"
new_rnd = """            if (cells.capacity < b.cols) try cells.setCapacity(b.alloc, b.cols);
            try cells.resize(b.alloc, b.cols);"""
if new_rnd not in rnd:
    if rnd.count(old_rnd) != 1:
        raise SystemExit(f"Expected one row cells.resize call in {rnd_path}")
    rnd = rnd.replace(old_rnd, new_rnd, 1)
    with open(rnd_path, "w", encoding="utf-8") as f:
        f.write(rnd)
PY
}

build_rp2350() {
  patch_freestanding
  echo "Building libghostty-vt $VERSION for RP2350 (thumb-freestanding-eabihf / cortex_m33)..."
  local cache_dir="$POC_DIR/zig-cache-rp2350"
  local out_dir="$POC_DIR/out-rp2350"
  rm -rf "$out_dir"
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
