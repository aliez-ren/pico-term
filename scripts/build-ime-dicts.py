#!/usr/bin/env python3
"""
Makes the dictionaries of the input methods (`crates/pico-term-core/src/ime/`):

  1. Those in the firmware (`crates/pico-term-core/assets/`), as tables (see below):
     - `ime_zh.bin`, `ime_zh_abbr.bin`: characters and the most frequent words of Rime `rime-ice`
       (雾凇拼音) by their Pinyin, and by its initials
     - `ime_hant.bin`: the Traditional characters and words that OpenCC has for Simplified ones, as
       written in Taiwan. Words are only there if their characters alone would become something else
     - `ime_ja.bin`: Japanese words of Mozc by their reading, with what they cost and two classes
     - `ime_ja_joins.bin`: what it costs to put a word after another, a u8 for each class on the left
       and in it each one on the right, and then the two classes of a noun
     - `selftest/rime.bin`: a small PRDB dictionary for the tests
  2. The full one for the SD card (`poc/rime-ice/rime.bin` -> copy to `/PICOTERM/RIME.BIN`):
     complete `8105.dict.yaml` + `base.dict.yaml` + `ext.dict.yaml` (+ optional `--extra`)

`ime_ja` needs numpy.

Table (little-endian), whose keys are sorted by their bytes:
  blocks:  u32
  words:   u32
  offsets: [u32; blocks], from the start of the file, of every 16th key
  keys, one after the other:
    lengths:    u8, the number of bytes that the key shares with the one before (0 for the first of a
                block) in the upper half, and that of its other bytes in the lower half. If that is
                15, another u8 has what is to be added.
    other bytes of the key
    candidates, the best one first:
      length:   u8, the bytes of the word, and 0x80 for the last candidate
      cost:     u8, higher for rare words
      classes:  [u8; 2], only in Japanese: as the word on the left of a join, and on the right
      word
  Chinese keys are ASCII. All other keys and all words are encoded: Hiragana is one byte, the code
  point - 0x3040, and what else is below U+A000 two, 0x8000 | (code point - 0x3000), the higher first.
  A Japanese word of no bytes is its reading in Katakana.

PRDB v2 (little-endian) is for the SD card, of which the input method caches pages of 1 KiB. So it is two
trees of such pages, by the full Pinyin and by its initials, whose keys are sorted by their bytes:
  first page:
    magic:   [u8; 4] = b"PRDB"
    version: u16     = 2
    zero:    u16
    for each tree, as numbers of pages from the start of the file:
      root:   u32
      levels: u32, of branches above the leaves
      end:    u32, the page after the last leaf
    words:   u32
  leaf: keys, one after the other, each as in a table, but with other candidates:
      length: u8, the bytes of the word, and 0x80 for the last candidate
      weight: u16, higher for frequent words
      word in UTF-8
  branch:
    child: u32, the page of the first child. The others follow it.
    for each child but the first, a key as in a table, without candidates: not after any key of the child,
    and after all keys of the one before
  The rest of a page is zero, which no key starts with. The leaves of a tree follow each other.
"""

from __future__ import annotations

import argparse
import math
import os
import struct
import sys
import urllib.request
from collections import defaultdict

RIME_ICE_BASE = "https://raw.githubusercontent.com/iDvel/rime-ice/main/cn_dicts"
RIME_FILES = ["8105.dict.yaml", "base.dict.yaml", "ext.dict.yaml"]
OPENCC_BASE = (
    "https://raw.githubusercontent.com/BYVoid/OpenCC/a5180266ceec7881fa10e487d4c49f513ba80d9f/data/dictionary"
)
OPENCC_FILES = ["STCharacters.txt", "STPhrases.txt", "TWVariants.txt"]
MOZC_BASE = (
    "https://raw.githubusercontent.com/google/mozc/83e3c2bc7dd937cdfaeefc12dffce68a1e4a58bb"
    "/src/data/dictionary_oss"
)
MOZC_FILES = [f"dictionary{i:02}.txt" for i in range(10)] + ["id.def", "connection_single_column.txt"]

PAGE = 1024  # Of a PRDB dictionary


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


def ensure_files(cache_dir: str, base: str, names: list[str]) -> dict[str, str]:
    os.makedirs(cache_dir, exist_ok=True)
    paths = {}
    for name in names:
        dst = os.path.join(cache_dir, name)
        if not os.path.exists(dst) or os.path.getsize(dst) == 0:
            url = f"{base}/{name}"
            print(f"[ime] downloading {url} ...")
            req = urllib.request.Request(url, headers={"User-Agent": "pico-term/0.1"})
            with urllib.request.urlopen(req, timeout=60) as resp:
                data = resp.read()
            with open(dst, "wb") as out:
                out.write(data)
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


def key_after(prev: bytes, key: bytes) -> bytes:
    """A key as it is written after another one."""
    shared = min(len(os.path.commonprefix([prev, key])), 15)
    rest = key[shared:]
    more = bytes([len(rest) - 15]) if len(rest) >= 15 else b""
    return bytes([shared << 4 | min(len(rest), 15)]) + more + rest


def build_tree(entries: list[tuple[bytes, bytes]], first_page: int) -> tuple[list[bytes], tuple[int, int, int]]:
    """The pages for the sorted keys with their candidates, and the numbers of the tree for the header."""
    pages, page, prev = [], bytearray(), b""
    starts = []  # For each page of a level but its first one, the key that leads to it
    for key, candidates in entries:
        if len(page) + len(key_after(prev, key)) + len(candidates) > PAGE:
            pages.append(bytes(page))
            # The shortest key that is after the one before.
            starts.append(key[: len(os.path.commonprefix([prev, key])) + 1])
            page, prev = bytearray(), b""
        page += key_after(prev, key) + candidates
        prev = key
    pages.append(bytes(page))

    end, levels, level = first_page + len(pages), 0, first_page
    while starts:
        page, prev, above = bytearray(struct.pack("<I", level)), b"", []
        level = first_page + len(pages)
        for child, start in enumerate(starts, first_page + len(pages) - len(starts)):
            if len(page) + len(key_after(prev, start)) > PAGE:
                pages.append(bytes(page))
                above.append(start)
                page, prev = bytearray(struct.pack("<I", child)), b""
            else:
                page += key_after(prev, start)
                prev = start
        pages.append(bytes(page))
        starts = above
        levels += 1
    return pages, (first_page + len(pages) - 1, levels, end)


def build_prdb(
    full_map: dict[str, list[tuple[str, int]]],
    abbr_map: dict[str, list[tuple[str, int]]],
    out_path: str,
):
    def entries(src_map: dict[str, list[tuple[str, int]]], max_cands: int):
        """The keys with their candidates, and the number of those."""
        out, words = [], 0
        for key in sorted(src_map):
            if not 1 <= len(key) <= 32:
                continue
            best: dict[str, int] = {}
            for word, wt in src_map[key]:
                best[word] = max(wt, best.get(word, 0))
            ranked = sorted(best.items(), key=lambda kv: (-kv[1], len(kv[0]), kv[0]))
            candidates = [
                bytes([len(word.encode())]) + struct.pack("<H", quantize_weight(wt)) + word.encode()
                for word, wt in ranked[:max_cands]
                if 0 < len(word.encode()) <= 63
            ]
            # They have to fit into a page with their key.
            while sum(map(len, candidates)) + 2 + len(key) > PAGE:
                candidates.pop()
            if candidates:
                candidates[-1] = bytes([candidates[-1][0] | 0x80]) + candidates[-1][1:]
                out.append((key.encode("ascii"), b"".join(candidates)))
                words += len(candidates)
        return out, words

    full, words = entries(full_map, max_cands=64)
    abbr, _ = entries(abbr_map, max_cands=12)
    full_pages, full_tree = build_tree(full, 1)
    abbr_pages, abbr_tree = build_tree(abbr, 1 + len(full_pages))
    header = struct.pack("<4sHH7I", b"PRDB", 2, 0, *full_tree, *abbr_tree, words)

    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as f:
        for page in [header, *full_pages, *abbr_pages]:
            assert len(page) <= PAGE
            f.write(page.ljust(PAGE, b"\0"))
    print(
        f"[ime] wrote {out_path}: {os.path.getsize(out_path) / 1024:.1f} KiB "
        f"(full_keys={len(full)}, abbr_keys={len(abbr)}, words={words})"
    )


def encode(text: str) -> bytes | None:
    """The bytes of a word in a table, or `None` if it has characters that do not go there."""
    out = bytearray()
    for ch in text:
        cp = ord(ch)
        if 0x3040 <= cp < 0x30A0:
            out.append(cp - 0x3040)
        elif 0x3000 <= cp < 0xA000:
            out += struct.pack(">H", 0x8000 | (cp - 0x3000))
        else:
            return None
    return bytes(out)


def build_table(entries: dict[bytes, list[tuple[int, bytes, bytes]]], out_path: str):
    """Writes the candidates `(cost, classes, word)` of each key."""
    blocks, data, prev = [], bytearray(), b""
    for i, key in enumerate(sorted(entries)):
        if i % 16 == 0:
            blocks.append(len(data))
            prev = b""
        data += key_after(prev, key)
        candidates = entries[key]
        for at, (cost, classes, word) in enumerate(candidates):
            assert len(word) < 0x80
            data.append(len(word) | (0x80 if at + 1 == len(candidates) else 0))
            data.append(cost)
            data += classes + word
        prev = key
    words = sum(map(len, entries.values()))
    start = 8 + 4 * len(blocks)
    with open(out_path, "wb") as f:
        f.write(struct.pack(f"<II{len(blocks)}I", len(blocks), words, *(start + at for at in blocks)))
        f.write(data)
    print(f"[ime] wrote {out_path}: {(start + len(data)) / 1024:.1f} KiB ({len(entries)} keys, {words} words)")


def builtin_zh(paths: dict[str, str], font_cps: set[int]):
    """All single characters that the 8 px font has, and the 24,000 most frequent words, by their full
    Pinyin and by its initials."""
    full_map: dict[str, list[tuple[str, int]]] = defaultdict(list)
    abbr_map: dict[str, list[tuple[str, int]]] = defaultdict(list)

    def is_usable(word: str) -> bool:
        return all(ord(ch) in font_cps for ch in word) and encode(word) is not None

    for word, syls, wt in parse_rime_dict_yaml(paths["8105.dict.yaml"]):
        key = "".join(syls)
        if len(word) == 1 and is_usable(word) and 1 <= len(key) <= 8:
            full_map[key].append((word, wt))

    raw_words = []
    for word, syls, wt in parse_rime_dict_yaml(paths["base.dict.yaml"]):
        key = "".join(syls)
        if 2 <= len(word) <= 4 and is_usable(word) and len(key) <= 24:
            raw_words.append((wt, word, syls, key))
    raw_words.sort(key=lambda x: -x[0])
    for wt, word, syls, key in raw_words[:24000]:
        full_map[key].append((word, wt))
        if 2 <= len(syls) <= 4:
            abbr_map["".join(s[0] for s in syls)].append((word, wt))
    return full_map, abbr_map


def compile_zh(paths: dict[str, str], font_cps: set[int], out_dir: str):
    maps = builtin_zh(paths, font_cps)
    for words, name, most in zip(maps, ("ime_zh.bin", "ime_zh_abbr.bin"), (64, 12)):
        entries = {}
        for key, candidates in words.items():
            best: dict[str, int] = {}
            for word, wt in candidates:
                best[word] = max(wt, best.get(word, 0))
            ranked = sorted(best.items(), key=lambda kv: (-kv[1], len(kv[0]), kv[0]))[:most]
            entries[key.encode()] = [(255 - quantize_weight(wt) // 257, b"", encode(word)) for word, wt in ranked]
        build_table(entries, os.path.join(out_dir, name))
    # Few words are enough for the tests: they need some hundred KiB, with the keys that they look up.
    full_map, abbr_map = maps
    small = {key: words[:8] for key, words in full_map.items() if key[0] in "nsw" or key.startswith("zh")}
    small_abbr = {key: words[:4] for key, words in abbr_map.items() if key[0] in "nswz"}
    build_prdb(small, small_abbr, os.path.join(out_dir, "selftest", "rime.bin"))


def compile_hant(paths: dict[str, str], font_cps: set[int], out_dir: str):
    def read(name: str) -> dict[str, list[str]]:
        with open(paths[name], encoding="utf-8") as f:
            lines = (line.rstrip("\n").split("\t") for line in f if "\t" in line and not line.startswith("#"))
            return {key: values.split() for key, values in lines}

    taiwan = {key: values[0] for key, values in read("TWVariants.txt").items()}

    def as_in_taiwan(text: str) -> str:
        return "".join(taiwan.get(ch, ch) for ch in text)

    def is_usable(text: str) -> bool:
        return encode(text) is not None and all(ord(ch) in font_cps for ch in text)

    known: dict[str, list[str]] = {}
    for simplified in {**read("STCharacters.txt"), **{key: [key] for key in taiwan}}.items():
        key, values = simplified
        variants = [value for value in dict.fromkeys(map(as_in_taiwan, values)) if is_usable(value)]
        if variants and variants != [key] and is_usable(key):
            known[key] = variants

    def convert(text: str) -> str:
        out, at = "", 0
        while at < len(text):
            # As in `hant.rs`.
            for end in range(min(len(text), at + 6), at, -1):
                if text[at:end] in known:
                    out += known[text[at:end]][0]
                    break
            else:
                end = at + 1
                out += text[at]
            at = end
        return out

    phrases = {key: as_in_taiwan(values[0]) for key, values in read("STPhrases.txt").items()}
    for key in sorted(phrases, key=lambda key: (len(key), key)):
        if 2 <= len(key) <= 6 and convert(key) != phrases[key] and is_usable(key) and is_usable(phrases[key]):
            known[key] = [phrases[key]]
    entries = {encode(key): [(0, b"", encode(value)) for value in values] for key, values in known.items()}
    build_table(entries, os.path.join(out_dir, "ime_hant.bin"))


JA_CLASSES = 160
JA_WORDS = 45000
# Costs are in the units of Mozc, 500 times the logarithm of how rare something is.
JA_COST_STEP = 40
JA_JOIN_STEP = 64
JA_JOIN_ZERO = 96


def join_classes(costs, share, other_share):
    """Puts the rows of `costs` that are alike into classes. The first one is alone."""
    import numpy as np

    rng = np.random.default_rng(1)
    rows = costs * np.sqrt(other_share)[None]
    squares = (rows * rows).sum(1)
    # k-means++, then k-means.
    chosen = [0]
    distance = squares + squares[0] - 2 * rows @ rows[0]
    for _ in range(JA_CLASSES - 1):
        p = np.maximum(distance, 0) * share
        chosen.append(int(rng.choice(len(rows), p=p / p.sum())))
        new = rows[chosen[-1]]
        distance = np.minimum(distance, squares + new @ new - 2 * rows @ new)
    means = rows[chosen].copy()
    for _ in range(15):
        distances = squares[:, None] - 2 * rows @ means.T + (means * means).sum(1)[None]
        distances[1:, 0] = np.inf
        distances[0, 1:] = np.inf
        classes = distances.argmin(1)
        for i in range(JA_CLASSES):
            members = classes == i
            if members.any():
                means[i] = (rows[members] * share[members, None]).sum(0) / share[members].sum()
    return classes


def compile_ja(paths: dict[str, str], font_cps: set[int], out_dir: str):
    import numpy as np

    # macOS reports divisions by zero in products of matrices that have none.
    np.seterr(all="ignore")
    kinds = [line.split(" ", 1)[1].split(",")[0] for line in open(paths["id.def"], encoding="utf-8")]
    n = len(kinds)
    noun = next(i for i, line in enumerate(open(paths["id.def"], encoding="utf-8")) if " 名詞,一般,*,*,*,*,*" in line)
    joins = np.fromfile(paths["connection_single_column.txt"], sep="\n", dtype=np.int32)[1:].reshape(n, n)
    words: dict[tuple[str, str, int, int], int] = {}
    # How often each id is on the left and on the right side of a word.
    left_share, right_share = np.full(n, 1e-6), np.full(n, 1e-6)
    for i in range(10):
        for line in open(paths[f"dictionary{i:02}.txt"], encoding="utf-8"):
            reading, left, right, cost, word = line.rstrip("\n").split("\t")[:5]
            left, right, cost = int(left), int(right), int(cost)
            left_share[left] += math.exp(-cost / 700)
            right_share[right] += math.exp(-cost / 700)
            if len(reading) > 16 or not all(0x3041 <= ord(ch) <= 0x3096 or ch == "ー" for ch in reading):
                continue
            katakana = "".join(chr(ord(ch) + 0x60) if ch != "ー" else ch for ch in reading)
            # Only odd spellings of these are in Katakana.
            if word == katakana and word != "ー" and kinds[left] in ("助詞", "助動詞", "動詞", "形容詞", "接続詞", "連体詞"):
                continue
            text = b"" if word == katakana else encode(word)
            if text is None or len(text) >= 0x80 or not all(ord(ch) in font_cps for ch in word):
                continue
            key = (reading, text, left, right)
            words[key] = min(cost, words.get(key, cost))

    # Part of what a join costs depends on one side only, and goes to the cost of the word there.
    joins = np.minimum(joins, 8000).astype(np.float64)
    by_left, by_right = left_share**0.4, right_share**0.4
    by_left /= by_left.sum()
    by_right /= by_right.sum()
    after = joins @ by_left
    joins -= after[:, None]
    before = by_right @ joins
    joins -= before[None]
    rights = join_classes(joins, np.sqrt(right_share), by_left)
    lefts = join_classes(joins.T, np.sqrt(left_share), by_right)
    sum_right, sum_left = np.zeros((JA_CLASSES, n)), np.zeros((JA_CLASSES, n))
    sum_right[rights, np.arange(n)] = np.sqrt(right_share)
    sum_left[lefts, np.arange(n)] = np.sqrt(left_share)
    sizes = np.maximum(sum_right.sum(1)[:, None] * sum_left.sum(1)[None], 1e-300)
    joins = sum_right @ joins @ sum_left.T / sizes
    quantized = np.clip(np.round(joins / JA_JOIN_STEP) + JA_JOIN_ZERO, 0, 255).astype(np.uint8)
    with open(os.path.join(out_dir, "ime_ja_joins.bin"), "wb") as f:
        f.write(quantized.tobytes())
        f.write(bytes([rights[noun], lefts[noun]]))

    ranked: dict[tuple[str, bytes, int, int], float] = {}
    for (reading, text, left, right), cost in words.items():
        key = (reading, text, int(rights[right]), int(lefts[left]))
        total = cost + after[right] + before[left]
        ranked[key] = min(total, ranked.get(key, total))
    most_frequent = sorted(ranked.items(), key=lambda kv: (kv[1], kv[0]))[:JA_WORDS]
    entries: dict[bytes, list[tuple[int, bytes, bytes]]] = defaultdict(list)
    for (reading, text, right, left), cost in most_frequent:
        quantized_cost = max(0, min(255, round(cost / JA_COST_STEP)))
        entries[encode(reading)].append((quantized_cost, bytes([right, left]), text))
    build_table(entries, os.path.join(out_dir, "ime_ja.bin"))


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

    print(f"[ime] full SD-card entries parsed: {total}")
    build_prdb(full_map, abbr_map, out_path)


def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    assets = os.path.join(root, "crates", "pico-term-core", "assets")
    ap = argparse.ArgumentParser(description="Makes the dictionaries of the input methods")
    ap.add_argument("--cache-dir", default=os.path.join(root, "poc"))
    ap.add_argument("--font-bin", default=os.path.join(assets, "fusion_8px.bin"))
    ap.add_argument("--out-dir", default=assets, help="Of those in the firmware")
    ap.add_argument("--full-out", default=os.path.join(root, "poc", "rime-ice", "rime.bin"))
    ap.add_argument("--extra", action="append", default=[], help="Extra Rime .dict.yaml files to include in full dict")
    ap.add_argument("--only", choices=["all", "zh", "hant", "ja", "full"], default="all")
    args = ap.parse_args()

    def files(name: str, base: str, names: list[str]) -> dict[str, str]:
        return ensure_files(os.path.join(args.cache_dir, name), base, names)

    font_cps = load_font_codepoints(args.font_bin)
    if args.only in ("all", "zh"):
        compile_zh(files("rime-ice", RIME_ICE_BASE, RIME_FILES), font_cps, args.out_dir)
    if args.only in ("all", "hant"):
        compile_hant(files("opencc", OPENCC_BASE, OPENCC_FILES), font_cps, args.out_dir)
    if args.only in ("all", "ja"):
        compile_ja(files("mozc", MOZC_BASE, MOZC_FILES), font_cps, args.out_dir)
    if args.only in ("all", "full"):
        compile_full(files("rime-ice", RIME_ICE_BASE, RIME_FILES), args.extra, args.full_out)


if __name__ == "__main__":
    main()
