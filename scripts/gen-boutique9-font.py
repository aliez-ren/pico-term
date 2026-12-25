#!/usr/bin/env python3
"""
Converts scott0107000/BoutiqueBitmap9x9 (`BoutiqueBitmap9x9_1.93.ttf`) into a
compact, zero-copy binary bitmap font atlas
(`crates/pico-rex-core/assets/boutique_9x9.bin`) for `#![no_std]` rendering
with strict 10-pixel line height (9x9 pixel glyphs + 1px gap, exact 64x31 on 320x320).

Binary format (little-endian):
  - magic:      [u8; 8] = b"BOUTQ9\x00\x01"
  - count:      u32     = number of glyphs (N), sorted by BMP codepoint ascending
  - codepoints: [u16; N] (2 * N bytes)
  - advances:   [u8; N]  (1 * N bytes, pixel advance width 1..=10)
  - bitmaps:    [[u16; 10]; N] (20 * N bytes, little-endian u16 rows, MSB bit 15 = col 0,
                cols 0..10, y=0..9 covering TrueType y in [650, -250] at 100 units/px)
"""

import os
import struct
import sys


def load_boutique9(ttf_path: str):
    data = open(ttf_path, "rb").read()
    _, num_tables = struct.unpack(">IH", data[:6])
    tables = {}
    for i in range(num_tables):
        tag, _, off, length = struct.unpack(">4sIII", data[12 + i * 16 : 28 + i * 16])
        tables[tag.decode("latin1")] = (off, length)

    head_off, _ = tables["head"]
    upm = struct.unpack(">H", data[head_off + 18 : head_off + 20])[0]
    assert upm == 1000, f"unexpected unitsPerEm: {upm}"
    index_to_loc_format = struct.unpack(">h", data[head_off + 50 : head_off + 52])[0]

    hhea_off, _ = tables["hhea"]
    num_hmetrics = struct.unpack(">H", data[hhea_off + 34 : hhea_off + 36])[0]
    hmtx_off, _ = tables["hmtx"]
    loca_off, _ = tables["loca"]
    glyf_off, _ = tables["glyf"]

    # Parse cmap (format 4 + format 12)
    cmap_off, _ = tables["cmap"]
    num_sub = struct.unpack(">H", data[cmap_off + 2 : cmap_off + 4])[0]
    cp_to_gid = {}
    for i in range(num_sub):
        _, _, sub_off = struct.unpack(">HHI", data[cmap_off + 4 + i * 8 : cmap_off + 12 + i * 8])
        so = cmap_off + sub_off
        fmt = struct.unpack(">H", data[so : so + 2])[0]
        if fmt == 4:
            seg_count = struct.unpack(">H", data[so + 6 : so + 8])[0] // 2
            end_codes = struct.unpack(f">{seg_count}H", data[so + 14 : so + 14 + 2 * seg_count])
            start_codes = struct.unpack(
                f">{seg_count}H", data[so + 16 + 2 * seg_count : so + 16 + 4 * seg_count]
            )
            id_deltas = struct.unpack(
                f">{seg_count}h", data[so + 16 + 4 * seg_count : so + 16 + 6 * seg_count]
            )
            id_range_pos = so + 16 + 6 * seg_count
            id_range_offs = struct.unpack(
                f">{seg_count}H", data[id_range_pos : id_range_pos + 2 * seg_count]
            )
            for s in range(seg_count):
                if start_codes[s] == 0xFFFF:
                    continue
                for cp in range(start_codes[s], end_codes[s] + 1):
                    if id_range_offs[s] == 0:
                        gid = (cp + id_deltas[s]) & 0xFFFF
                    else:
                        addr = id_range_pos + 2 * s + id_range_offs[s] + 2 * (cp - start_codes[s])
                        gid = struct.unpack(">H", data[addr : addr + 2])[0]
                        if gid != 0:
                            gid = (gid + id_deltas[s]) & 0xFFFF
                    if gid != 0:
                        cp_to_gid[cp] = gid
        elif fmt == 12:
            n_groups = struct.unpack(">I", data[so + 12 : so + 16])[0]
            for g in range(n_groups):
                sc, ec, sg = struct.unpack(">III", data[so + 16 + g * 12 : so + 28 + g * 12])
                for cp in range(sc, ec + 1):
                    if cp <= 0xFFFF:
                        cp_to_gid[cp] = sg + (cp - sc)

    def read_contours(gid):
        if index_to_loc_format == 0:
            g0, g1 = struct.unpack(">HH", data[loca_off + gid * 2 : loca_off + gid * 2 + 4])
            g0 *= 2
            g1 *= 2
        else:
            g0, g1 = struct.unpack(">II", data[loca_off + gid * 4 : loca_off + gid * 4 + 8])
        if g0 == g1:
            return []
        pos = glyf_off + g0
        nc = struct.unpack(">h", data[pos : pos + 2])[0]
        pos += 10
        if nc < 0:
            contours = []
            while True:
                flags, sub_gid = struct.unpack(">HH", data[pos : pos + 4])
                pos += 4
                if flags & 1:
                    arg1, arg2 = struct.unpack(">hh" if (flags & 2) else ">HH", data[pos : pos + 4])
                    pos += 4
                else:
                    arg1, arg2 = struct.unpack(">bb" if (flags & 2) else ">BB", data[pos : pos + 2])
                    pos += 2
                dx, dy = (arg1, arg2) if (flags & 2) else (0, 0)
                if flags & 8:
                    pos += 2
                elif flags & 64:
                    pos += 4
                elif flags & 128:
                    pos += 8
                for c in read_contours(sub_gid):
                    contours.append([(x + dx, y + dy) for x, y in c])
                if not (flags & 32):
                    break
            return contours
        end_pts = struct.unpack(f">{nc}H", data[pos : pos + 2 * nc])
        pos += 2 * nc
        inst_len = struct.unpack(">H", data[pos : pos + 2])[0]
        pos += 2 + inst_len
        npts = end_pts[-1] + 1
        flags = []
        while len(flags) < npts:
            f = data[pos]
            pos += 1
            flags.append(f)
            if f & 8:
                rep = data[pos]
                pos += 1
                flags.extend([f] * rep)
        xs = []
        x = 0
        for f in flags:
            if f & 2:
                dx = data[pos]
                pos += 1
                x += dx if (f & 16) else -dx
            elif not (f & 16):
                dx = struct.unpack(">h", data[pos : pos + 2])[0]
                pos += 2
                x += dx
            xs.append(x)
        ys = []
        y = 0
        for f in flags:
            if f & 4:
                dy = data[pos]
                pos += 1
                y += dy if (f & 32) else -dy
            elif not (f & 32):
                dy = struct.unpack(">h", data[pos : pos + 2])[0]
                pos += 2
                y += dy
            ys.append(y)
        contours = []
        start = 0
        for ep in end_pts:
            contours.append([(xs[i], ys[i]) for i in range(start, ep + 1)])
            start = ep + 1
        return contours

    def rasterize(gid):
        contours = read_contours(gid)
        rows = [0] * 10
        if not contours:
            return rows
        # BoutiqueBitmap9x9: 100 units/px; CJK spans y in [-200, 700), Latin descenders reach -300.
        # Sample centers py = 650, 550, ..., -250 (exact 10 rows), px = 50, 150, ..., 950 (10 cols).
        for r in range(10):
            py = 650 - r * 100
            bits = 0
            for c in range(10):
                px = c * 100 + 50
                winding = 0
                for cont in contours:
                    n = len(cont)
                    for i in range(n):
                        x1, y1 = cont[i]
                        x2, y2 = cont[(i + 1) % n]
                        if y1 <= py < y2:
                            if (x2 - x1) * (py - y1) - (px - x1) * (y2 - y1) > 0:
                                winding += 1
                        elif y2 <= py < y1:
                            if (x2 - x1) * (py - y1) - (px - x1) * (y2 - y1) < 0:
                                winding -= 1
                if winding != 0:
                    bits |= 0x8000 >> c
            rows[r] = bits
        return rows

    entries = []
    for cp in sorted(cp_to_gid.keys()):
        if cp < 0x20 or cp > 0xFFFF:
            continue
        gid = cp_to_gid[cp]
        idx = min(gid, num_hmetrics - 1)
        adv_units = struct.unpack(">H", data[hmtx_off + idx * 4 : hmtx_off + idx * 4 + 2])[0]
        adv_px = max(1, min(10, (adv_units + 50) // 100))
        rows = rasterize(gid)
        entries.append((cp, adv_px, rows))

    return entries


def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    ttf_path = (
        sys.argv[1]
        if len(sys.argv) > 1
        else os.path.join(root, "poc/boutique9/extracted/BoutiqueBitmap9x9_1.93.ttf")
    )
    out_path = (
        sys.argv[2]
        if len(sys.argv) > 2
        else os.path.join(root, "crates/pico-rex-core/assets/boutique_9x9.bin")
    )

    os.makedirs(os.path.dirname(out_path), exist_ok=True)
    entries = load_boutique9(ttf_path)

    with open(out_path, "wb") as f:
        f.write(b"BOUTQ9\x00\x01")
        f.write(struct.pack("<I", len(entries)))
        for cp, _, _ in entries:
            f.write(struct.pack("<H", cp))
        for _, adv, _ in entries:
            f.write(struct.pack("<B", adv))
        for _, _, rows in entries:
            f.write(struct.pack("<10H", *rows))

    size = os.path.getsize(out_path)
    print(f"Generated {out_path}: {len(entries)} glyphs, {size} bytes ({size / 1024:.1f} KiB)")

    # Print quick sanity preview for a few glyphs
    by_cp = {cp: (adv, rows) for cp, adv, rows in entries}
    for ch in ["A", "g", "i", "中", "汉"]:
        adv, rows = by_cp[ord(ch)]
        print(f"--- {ch!r} (adv={adv}) ---")
        for row in rows:
            print("".join("#" if (row & (0x8000 >> c)) else "." for c in range(10)))


if __name__ == "__main__":
    main()
