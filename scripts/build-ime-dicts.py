#!/usr/bin/env python3
"""Makes the dictionaries of the input methods. The full ones go to `poc/dicts/`, compressed, too, and are
for the folder `/PICOTERM/` of the SD card:
  - `PINYIN.DIC`: Chinese by Pinyin, from Rime `rime-ice` (GPL-3.0) and OpenCC (Apache-2.0)
  - `WUBI.DIC`: Simplified Chinese by Wubi 86, from 极点五笔 as in `rime-wubi86-jidian` (MIT)
  - `CANGJIE.DIC`: Chinese characters by Cangjie 5, from `Cangjie5` (MIT)
With `--firmware`, those that the firmware still has and what its tests need go to
`crates/pico-term-core/assets/`:
  - `ime_ja.bin`, `ime_ja_joins.bin`: Japanese, from Mozc (BSD-3-Clause)
  - `selftest/*.DIC`: the most frequent words of these dictionaries

Japanese needs numpy.

A dictionary (little-endian) is for the SD card, of which the input method caches pages of 1 KiB. So it is
some B+ trees of such pages, whose keys are sorted by their bytes:
  first page:
    magic:   [u8; 4] = b"IDIC"
    version: u16     = 1
    kind:    u8, which of the dictionaries it is, see KINDS
    trees:   u8
    pages:   u32, of the whole file
    for each tree, as numbers of pages from the start of the file:
      root:   u32
      levels: u32, of branches above the leaves
      end:    u32, the page after the last leaf
  leaf: keys, one after the other:
    lengths:    u8, the number of bytes that the key shares with the one before (0 for the first of a
                page) in the upper half, and that of its other bytes in the lower half. If that is 15,
                another u8 has what is to be added.
    other bytes of the key
    candidates, the best one first:
      length: u8, the bytes of the word, with 0x80 for the last candidate, and 0x40 if it is written in
              another way in Traditional Chinese
      weight: u16, higher for frequent words
      word in UTF-8
      only with 0x40, its ways in Traditional Chinese:
        ways: u8
        for each: u16, a bit for each character that is another one, the lowest for the first, and these
                  in UTF-8
  branch:
    child: u32, the page of the first child. The others follow it.
    for each child but the first, a key as in a leaf, without candidates: not after any key of the child,
    and after all keys of the one before
  The rest of a page is zero, which no key starts with. The leaves of a tree follow each other.
The trees of `PINYIN.DIC` are by the full Pinyin and by its initials. The others have one, by the code. Below
what has a code are the most frequent of those whose code starts like that, so one lookup finds all.

A table of the firmware has the same keys:
  blocks:  u32
  words:   u32
  offsets: [u32; blocks], from the start of the file, of every 16th key, which shares nothing
  keys, one after the other, with other candidates:
      length:   u8, the bytes of the word, and 0x80 for the last candidate
      cost:     u8, higher for rare words
      classes:  [u8; 2]: as the word on the left of a join, and on the right
      word
  All keys and words are encoded: Hiragana is one byte, the code point - 0x3040, and what else is below
  U+A000 two, 0x8000 | (code point - 0x3000), the higher first. A word of no bytes is its reading in
  Katakana.
"""

from __future__ import annotations

import argparse
import gzip
import math
import os
import re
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
WUBI_BASE = "https://raw.githubusercontent.com/KyleBing/rime-wubi86-jidian/4d08110b8080f6577dad733ada7e5ae5c5e878fd"
WUBI_FILE = "wubi86_jidian.dict.yaml"
CANGJIE_BASE = "https://raw.githubusercontent.com/Jackchows/Cangjie5/7c9662407709050ba4e403a9f689793c5d16b299"
CANGJIE_FILE = "Cangjie5_TC.txt"
MOZC_BASE = (
    "https://raw.githubusercontent.com/google/mozc/83e3c2bc7dd937cdfaeefc12dffce68a1e4a58bb"
    "/src/data/dictionary_oss"
)
MOZC_FILES = [f"dictionary{i:02}.txt" for i in range(10)] + ["id.def", "connection_single_column.txt"]

PAGE = 1024  # Of a dictionary
KINDS = {"PINYIN.DIC": 1, "WUBI.DIC": 2, "CANGJIE.DIC": 3}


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


def candidate(word: str, weight: int, ways: list[str]) -> bytes:
    """`ways` are how it is written in Traditional Chinese."""
    out = bytes([len(word.encode()) | (0x40 if ways not in ([], [word]) else 0)])
    out += struct.pack("<H", weight) + word.encode()
    if out[0] & 0x40:
        out += bytes([len(ways)])
        for way in ways:
            assert len(way) == len(word) <= 16
            other = [at for at, (a, b) in enumerate(zip(word, way)) if a != b]
            out += struct.pack("<H", sum(1 << at for at in other)) + "".join(way[at] for at in other).encode()
    return out


def tree_entries(words_by_key: dict[str, list[tuple[str, int]]], most: int, traditional=None):
    """The keys with up to so many candidates, the heaviest first."""
    out = []
    for key in sorted(words_by_key):
        best: dict[str, int] = {}
        for word, weight in words_by_key[key]:
            best[word] = max(weight, best.get(word, 0))
        ranked = sorted(best.items(), key=lambda kv: (-kv[1], len(kv[0]), kv[0]))[:most]
        candidates = [candidate(word, wt, traditional(word) if traditional else []) for word, wt in ranked]
        # They have to fit into a page with their key.
        while sum(map(len, candidates)) + 2 + len(key) > PAGE:
            candidates.pop()
        candidates[-1] = bytes([candidates[-1][0] | 0x80]) + candidates[-1][1:]
        out.append((key.encode("ascii"), b"".join(candidates)))
    return out


def build_dictionary(name: str, trees: list[list[tuple[bytes, bytes]]], out_dir: str, compress: bool = True):
    pages, places = [], []
    for entries in trees:
        tree, place = build_tree(entries, 1 + len(pages))
        pages += tree
        places += place
    kind = KINDS[name]
    header = struct.pack(f"<4sHBBI{len(places)}I", b"IDIC", 1, kind, len(trees), 1 + len(pages), *places)
    data = b"".join(page.ljust(PAGE, b"\0") for page in [header, *pages])
    os.makedirs(out_dir, exist_ok=True)
    with open(os.path.join(out_dir, name), "wb") as f:
        f.write(data)
    print(f"[ime] wrote {name}: {len(data) / 1024:.0f} KiB, keys {[len(entries) for entries in trees]}")
    if compress:
        # Without a name or a time, as the firmware expects.
        data = gzip.compress(data, 9, mtime=0)
        with open(os.path.join(out_dir, name + ".gz"), "wb") as f:
            f.write(data)
        print(f"[ime] wrote {name}.gz: {len(data) / 1024:.0f} KiB")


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


def traditional_forms(paths: dict[str, str], font_cps: set[int]):
    """Returns what tells how a word is written in Taiwan. One character may be several: 发 is 發 or 髮."""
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
            # The longest words that are known tell which of its forms a character takes.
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
    return lambda word: known[word] if len(word) == 1 and word in known else [convert(word)]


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


def compile_pinyin(paths: dict[str, str], traditional, out_dir: str, most_words: int = 0):
    """All words of `rime-ice`, or all characters and only so many words, the most frequent ones."""
    entries = []
    for name in RIME_FILES[:2] if most_words else RIME_FILES:
        for word, syls, weight in parse_rime_dict_yaml(paths[name]):
            if len("".join(syls)) <= 32 and len(word) <= 16 and len(word.encode()) <= 48:
                entries.append((word, syls, weight))
    if most_words:
        words = sorted((entry for entry in entries if len(entry[0]) > 1), key=lambda entry: -entry[2])
        entries = [entry for entry in entries if len(entry[0]) == 1] + words[:most_words]
    full: dict[str, list[tuple[str, int]]] = defaultdict(list)
    initials: dict[str, list[tuple[str, int]]] = defaultdict(list)
    for word, syls, weight in entries:
        full["".join(syls)].append((word, quantize_weight(weight)))
        if 2 <= len(syls) <= 5 and weight >= 200:
            initials["".join(syl[0] for syl in syls)].append((word, quantize_weight(weight)))
    trees = [tree_entries(full, 64, traditional), tree_entries(initials, 12, traditional)]
    build_dictionary("PINYIN.DIC", trees, out_dir, compress=not most_words)


def word_weights(paths: dict[str, str]) -> dict[str, int]:
    """How frequent the words of `rime-ice` are."""
    weights: dict[str, int] = {}
    for name in RIME_FILES:
        for word, _, weight in parse_rime_dict_yaml(paths[name]):
            weights[word] = max(quantize_weight(weight), weights.get(word, 0))
    return weights


def compile_codes(name: str, rows: list[tuple[str, str]], weights: dict[str, int], out_dir: str, most_words: int = 0):
    """All words with their codes, the best ones for a code first, or only so many, the most frequent ones."""
    if most_words:
        frequent = set(sorted({word for word, _ in rows}, key=lambda word: (-weights.get(word, 0), word))[:most_words])
        rows = [row for row in rows if row[0] in frequent]
    exact: dict[str, list[str]] = defaultdict(list)
    longer: dict[str, set[str]] = defaultdict(set)
    for word, code in rows:
        if word not in exact[code]:
            exact[code].append(word)
        for end in range(1, len(code)):
            longer[code[:end]].add(word)
    words: dict[str, list[tuple[str, int]]] = {}
    for code in exact.keys() | longer.keys():
        found = exact.get(code, [])
        more = sorted(longer.get(code, set()) - set(found), key=lambda word: (-weights.get(word, 0), word))
        # Their order is all that counts.
        words[code] = [(word, 999 - at) for at, word in enumerate(found[:48] + more[:10])]
    build_dictionary(name, [tree_entries(words, 64)], out_dir, compress=not most_words)


def read_wubi(path: str, font_cps: set[int]) -> list[tuple[str, str]]:
    with open(path, encoding="utf-8") as f:
        rows = [line.rstrip("\n").split("\t") for line in f.read().split("\n...\n", 1)[1].splitlines()]
    rows = [row for row in rows if len(row) >= 2 and re.fullmatch("[a-y]{1,4}", row[1])]
    rows = [row for row in rows if len(row[0]) <= 16 and all(ord(ch) in font_cps for ch in row[0])]
    # The heaviest first, and otherwise as they are.
    rows.sort(key=lambda row: -int(row[2]) if len(row) > 2 else 0)
    return [(row[0], row[1]) for row in rows]


def read_cangjie(path: str, font_cps: set[int]) -> list[tuple[str, str]]:
    with open(path, encoding="utf-8") as f:
        rows = [line.rstrip("\n").split("\t") for line in f if "\t" in line]
    return [(row[0], row[1]) for row in rows if re.fullmatch("[a-y]{1,5}", row[1]) and ord(row[0]) in font_cps]


def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    poc = os.path.join(root, "poc")
    assets = os.path.join(root, "crates", "pico-term-core", "assets")
    ap = argparse.ArgumentParser(description="Makes the dictionaries of the input methods")
    ap.add_argument("names", nargs="*", metavar="NAME", help=f"Of {', '.join(KINDS)}. All of them without any")
    ap.add_argument("--out-dir", default=os.path.join(poc, "dicts"))
    ap.add_argument("--firmware", action="store_true", help="Makes those in the firmware and for its tests instead")
    args = ap.parse_args()
    names = args.names or list(KINDS)
    if unknown := set(names) - set(KINDS):
        ap.error(f"there is no {', '.join(unknown)}")

    def files(name: str, base: str, names: list[str]) -> dict[str, str]:
        return ensure_files(os.path.join(poc, name), base, names)

    font_cps = load_font_codepoints(os.path.join(assets, "fusion_8px.bin"))
    # A character that the other font lacks would be a box there.
    both_fonts = font_cps & load_font_codepoints(os.path.join(assets, "fusion_10px.bin"))
    out_dir = os.path.join(assets, "selftest") if args.firmware else args.out_dir
    rime = files("rime-ice", RIME_ICE_BASE, RIME_FILES)
    traditional = traditional_forms(files("opencc", OPENCC_BASE, OPENCC_FILES), font_cps)
    if "PINYIN.DIC" in names:
        compile_pinyin(rime, traditional, out_dir, 12000 if args.firmware else 0)
    if "WUBI.DIC" in names:
        rows = read_wubi(files("wubi", WUBI_BASE, [WUBI_FILE])[WUBI_FILE], both_fonts)
        compile_codes("WUBI.DIC", rows, word_weights(rime), out_dir, 1000 if args.firmware else 0)
    if "CANGJIE.DIC" in names:
        rows = read_cangjie(files("cangjie", CANGJIE_BASE, [CANGJIE_FILE])[CANGJIE_FILE], both_fonts)
        weights: dict[str, int] = {}
        for word, weight in word_weights(rime).items():
            for way in traditional(word) if len(word) == 1 else []:
                weights[way] = max(weight, weights.get(way, 0))
        compile_codes("CANGJIE.DIC", rows, weights, out_dir, 1000 if args.firmware else 0)
    if args.firmware and not args.names:
        compile_ja(files("mozc", MOZC_BASE, MOZC_FILES), font_cps, assets)


if __name__ == "__main__":
    main()
