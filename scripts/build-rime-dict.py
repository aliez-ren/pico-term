#!/usr/bin/env python3
"""
Downloads Rime `rime-ice` (雾凇拼音) dictionaries and compiles them into compact,
`#![no_std]`-friendly `PRDB` v1 binary dictionaries for `pico-term`:

  1. Built-in RP2350 Flash dictionary (`crates/pico-term-core/assets/ime_builtin.bin`):
     - All common single chars from `8105.dict.yaml` that the 8 px font has
     - Top ~30,000 high-frequency words from `base.dict.yaml` (~750 KB total)
  2. Full SD-card dictionary (`poc/rime-ice/rime.bin` -> copy to `/PICOTERM/RIME.BIN`):
     - Complete `8105.dict.yaml` + `base.dict.yaml` + `ext.dict.yaml` (+ optional `--extra`)

PRDB v1 binary layout (little-endian):
  Header (48 bytes):
    magic:           [u8; 4] = b"PRDB"
    version:         u16     = 1
    flags:           u16     = 0
    full_count:      u32
    full_index_off:  u32
    full_dir_off:    u32     (703 * u32: 26 * 27 + 1 two-letter prefix buckets)
    abbr_count:      u32
    abbr_index_off:  u32
    abbr_dir_off:    u32     (703 * u32)
    key_strings_off: u32
    blob_off:        u32
    total_words:     u32
    reserved:        u32
  KeyRecord (12 bytes):
    key_str_off: u32 (relative to key_strings_off)
    blob_off:    u32 (relative to blob_off)
    key_len:     u8  (1..=32)
    cand_count:  u8  (1..=255)
    blob_len:    u16
  Candidate entry (repeated cand_count times, sorted by weight desc):
    word_len: u8
    weight:   u16 (log-quantized 1..=65535)
    word:     [u8; word_len]
"""

import argparse
import math
import os
import struct
import sys
import urllib.request
from collections import defaultdict

RIME_ICE_BASE = "https://raw.githubusercontent.com/iDvel/rime-ice/main/cn_dicts"
RIME_FILES = ["8105.dict.yaml", "base.dict.yaml", "ext.dict.yaml"]

DIR_BUCKETS = 26 * 27  # c0 in 0..26, c1 in 0..27 (0 = 1-char key, 1..26 = 'a'..'z')


def load_font_codepoints(font_bin_path: str) -> set[int]:
    data = open(font_bin_path, "rb").read()
    # See build-fonts.py for the format.
    cps = set()
    for high, number in enumerate(data[:768]):
        if number:
            at = 768 + (number - 1) * 66
            present = int.from_bytes(data[at + 2 : at + 34], "little")
            cps.update(high << 8 | low for low in range(256) if present >> low & 1)
    return cps


def ensure_rime_files(cache_dir: str) -> dict[str, str]:
    os.makedirs(cache_dir, exist_ok=True)
    paths = {}
    for name in RIME_FILES:
        dst = os.path.join(cache_dir, name)
        if not os.path.exists(dst) or os.path.getsize(dst) == 0:
            url = f"{RIME_ICE_BASE}/{name}"
            print(f"[rime] downloading {url} ...")
            req = urllib.request.Request(url, headers={"User-Agent": "pico-term/0.1"})
            with urllib.request.urlopen(req, timeout=60) as resp, open(dst, "wb") as out:
                out.write(resp.read())
        paths[name] = dst
    return paths


def parse_rime_dict_yaml(path: str):
    """Yields (word: str, syllables: list[str], weight: int) from a Rime .dict.yaml."""
    in_body = False
    with open(path, "r", encoding="utf-8", errors="ignore") as f:
        for raw in f:
            line = raw.strip()
            if not in_body:
                if line == "...":
                    in_body = True
                continue
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) < 2:
                continue
            word = parts[0].strip()
            py_raw = parts[1].strip().lower()
            weight = 1
            if len(parts) >= 3:
                w_str = parts[2].strip().rstrip("%")
                try:
                    weight = max(1, int(float(w_str)))
                except ValueError:
                    weight = 1
            if not word or not py_raw:
                continue
            syllables = [s for s in py_raw.replace("'", " ").split() if s]
            if not syllables:
                continue
            if any(not s.isascii() or not s.isalpha() for s in syllables):
                continue
            yield word, syllables, weight


def quantize_weight(w: int) -> int:
    """Maps raw Rime integer weight (1 .. ~10^9) monotonically into 1..=65535."""
    if w <= 1:
        return 1
    # log1p(1e9) ~= 20.72 -> scale by 3000 fits nicely in u16 with fine resolution
    q = int(round(math.log1p(w) * 3000.0))
    return max(1, min(65535, q))


def key_bucket(key: bytes) -> int:
    c0 = key[0] - ord("a")
    c1 = (key[1] - ord("a") + 1) if len(key) >= 2 else 0
    return c0 * 27 + c1


def build_prdb(
    full_map: dict[str, list[tuple[str, int]]],
    abbr_map: dict[str, list[tuple[str, int]]],
    out_path: str,
):
    def prepare_table(src_map: dict[str, list[tuple[str, int]]], max_cands: int):
        keys = sorted(src_map.keys())
        entries = []
        for k in keys:
            kb = k.encode("ascii")
            if not (1 <= len(kb) <= 32):
                continue
            # Deduplicate words keeping max weight
            best = {}
            for w, wt in src_map[k]:
                if w not in best or wt > best[w]:
                    best[w] = wt
            cands = sorted(best.items(), key=lambda kv: (-kv[1], len(kv[0]), kv[0]))[:max_cands]
            # Encode candidate block
            blob = bytearray()
            kept = 0
            for word, wt in cands:
                wb = word.encode("utf-8")
                if len(wb) == 0 or len(wb) > 63:
                    continue
                if len(blob) + 3 + len(wb) > 65535:
                    break
                blob.append(len(wb))
                blob.extend(struct.pack("<H", quantize_weight(wt)))
                blob.extend(wb)
                kept += 1
            if kept > 0:
                entries.append((kb, kept, bytes(blob)))
        return entries

    full_entries = prepare_table(full_map, max_cands=64)
    abbr_entries = prepare_table(abbr_map, max_cands=12)

    key_strings = bytearray()
    blob_data = bytearray()

    def build_index_and_dir(entries):
        idx = bytearray()
        directory = [0] * (DIR_BUCKETS + 1)
        cur_b = 0
        for i, (kb, kept, blob) in enumerate(entries):
            b = key_bucket(kb)
            while cur_b <= b:
                directory[cur_b] = i
                cur_b += 1
            k_off = len(key_strings)
            key_strings.extend(kb)
            b_off = len(blob_data)
            blob_data.extend(blob)
            idx.extend(struct.pack("<IIBBH", k_off, b_off, len(kb), kept, len(blob)))
        while cur_b <= DIR_BUCKETS:
            directory[cur_b] = len(entries)
            cur_b += 1
        dir_bytes = struct.pack(f"<{len(directory)}I", *directory)
        return bytes(idx), dir_bytes

    full_idx, full_dir = build_index_and_dir(full_entries)
    abbr_idx, abbr_dir = build_index_and_dir(abbr_entries)

    header_size = 48
    full_index_off = header_size
    full_dir_off = full_index_off + len(full_idx)
    abbr_index_off = full_dir_off + len(full_dir)
    abbr_dir_off = abbr_index_off + len(abbr_idx)
    key_strings_off = abbr_dir_off + len(abbr_dir)
    blob_off = key_strings_off + len(key_strings)

    total_words = sum(kept for _, kept, _ in full_entries)
    header = struct.pack(
        "<4sHHIIIIIIIIII",
        b"PRDB",
        1,
        0,
        len(full_entries),
        full_index_off,
        full_dir_off,
        len(abbr_entries),
        abbr_index_off,
        abbr_dir_off,
        key_strings_off,
        blob_off,
        total_words,
        0,
    )
    assert len(header) == header_size

    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(header)
        f.write(full_idx)
        f.write(full_dir)
        f.write(abbr_idx)
        f.write(abbr_dir)
        f.write(key_strings)
        f.write(blob_data)

    size = os.path.getsize(out_path)
    print(
        f"[rime] wrote {out_path}: {size / 1024:.1f} KiB "
        f"(full_keys={len(full_entries)}, abbr_keys={len(abbr_entries)}, words={total_words})"
    )


def compile_builtin(paths: dict[str, str], font_cps: set[int], out_path: str):
    """Compact ~750 KiB Flash dictionary: all renderable single chars + top ~26k words."""
    full_map: dict[str, list[tuple[str, int]]] = defaultdict(list)
    abbr_map: dict[str, list[tuple[str, int]]] = defaultdict(list)

    def renderable(word: str) -> bool:
        return all(ord(ch) in font_cps for ch in word)

    # 1. All single chars from 8105.dict.yaml that the 8 px font has
    char_count = 0
    for word, syls, wt in parse_rime_dict_yaml(paths["8105.dict.yaml"]):
        if len(word) != 1 or not renderable(word):
            continue
        key = "".join(syls)
        if 1 <= len(key) <= 8:
            full_map[key].append((word, wt))
            char_count += 1

    # 2. High-frequency 2..=4-char words from base.dict.yaml
    raw_words = []
    for word, syls, wt in parse_rime_dict_yaml(paths["base.dict.yaml"]):
        if not (2 <= len(word) <= 4) or not renderable(word):
            continue
        key = "".join(syls)
        if len(key) > 24:
            continue
        raw_words.append((wt, word, syls, key))

    raw_words.sort(key=lambda x: -x[0])
    # Keep top 24,000 most frequent words so Flash footprint stays ~700-850 KiB
    top_words = raw_words[:24000]
    for wt, word, syls, key in top_words:
        full_map[key].append((word, wt))
        if 2 <= len(syls) <= 4:
            abbr = "".join(s[0] for s in syls)
            abbr_map[abbr].append((word, wt))

    print(f"[rime] builtin selection: {char_count} char entries + {len(top_words)} phrase entries")
    build_prdb(full_map, abbr_map, out_path)


def compile_full(paths: dict[str, str], extra_yamls: list[str], out_path: str):
    """Full SD-card dictionary: all of 8105 + base + ext (+ any user custom .dict.yaml)."""
    full_map: dict[str, list[tuple[str, int]]] = defaultdict(list)
    abbr_map: dict[str, list[tuple[str, int]]] = defaultdict(list)

    all_files = [paths["8105.dict.yaml"], paths["base.dict.yaml"], paths["ext.dict.yaml"]] + extra_yamls
    total = 0
    for p in all_files:
        for word, syls, wt in parse_rime_dict_yaml(p):
            key = "".join(syls)
            if not (1 <= len(key) <= 32):
                continue
            if len(word.encode("utf-8")) > 48:
                continue
            full_map[key].append((word, wt))
            if 2 <= len(syls) <= 5 and wt >= 200:
                abbr = "".join(s[0] for s in syls)
                abbr_map[abbr].append((word, wt))
            total += 1

    print(f"[rime] full SD-card entries parsed: {total}")
    build_prdb(full_map, abbr_map, out_path)


def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    ap = argparse.ArgumentParser(description="Compile Rime rime-ice dictionaries into PRDB v1 binaries")
    ap.add_argument("--cache-dir", default=os.path.join(root, "poc", "rime-ice"))
    ap.add_argument("--font-bin", default=os.path.join(root, "crates", "pico-term-core", "assets", "fusion_8px.bin"))
    ap.add_argument("--builtin-out", default=os.path.join(root, "crates", "pico-term-core", "assets", "ime_builtin.bin"))
    ap.add_argument("--full-out", default=os.path.join(root, "poc", "rime-ice", "rime.bin"))
    ap.add_argument("--extra", action="append", default=[], help="Extra Rime .dict.yaml files to include in full dict")
    ap.add_argument("--only", choices=["all", "builtin", "full"], default="all")
    args = ap.parse_args()

    paths = ensure_rime_files(args.cache_dir)
    if args.only in ("all", "builtin"):
        font_cps = load_font_codepoints(args.font_bin)
        compile_builtin(paths, font_cps, args.builtin_out)
    if args.only in ("all", "full"):
        compile_full(paths, args.extra, args.full_out)


if __name__ == "__main__":
    main()
