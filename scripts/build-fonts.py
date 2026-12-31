#!/usr/bin/env python3
"""
Converts the monospaced 8px and 10px Fusion Pixel Font (https://github.com/TakWolf/fusion-pixel-font)
into crates/pico-term-core/assets/fusion_8px.bin and fusion_10px.bin, which are built into the firmware.

Format:
  - page_table: [u8; 768], for each `code point / 256` its page, counted from 1, or 0 for none
  - pages:      66 bytes each: the number of characters before the page (u16, little endian), a bit
                for each of its 256 code points that has one, from the lowest bit of the first byte,
                and in the same way a bit for each that is full-width
  - characters: `size * size` bits from the top left, row by row, padded to whole bytes. A half-width
                one takes the left half.

And marks.bin of crates/pico-term-vt, for characters that come in two parts. For each that one of the
fonts has, or that is Latin or Greek, it has three numbers (u16, little endian): the mark, such as an
accent, the character that it is on, and both together. They are sorted. Hangul is not in there, as it
can be calculated.
"""

import argparse
import hashlib
import io
import os
import struct
import unicodedata
import urllib.request
import zipfile

VERSION = "2026.11.10"
SHA256 = {
    8: "f4eb1511153c43019883bd4402457e52ba8ef2062a1445ad9d7cf8ab0e6c5dd3",
    10: "a6c58b0d23eb0e0dc011ab11c49974b9fccd069f22a89a49e889d205dbd4a2f3",
}
URL = "https://github.com/TakWolf/fusion-pixel-font/releases/download/{v}/fusion-pixel-font-{n}px-monospaced-bdf-v{v}.zip"
PAGE_TABLE_LEN = 768


def download(size: int) -> zipfile.ZipFile:
    url = URL.format(v=VERSION, n=size)
    print(f"Downloading {url} ...")
    with urllib.request.urlopen(url) as response:
        data = response.read()
    digest = hashlib.sha256(data).hexdigest()
    if digest != SHA256[size]:
        raise SystemExit(f"{url} has changed: SHA-256 {digest}")
    return zipfile.ZipFile(io.BytesIO(data))


def load_bdf(text: str, size: int) -> dict[int, tuple[int, list[int]]]:
    """Returns the width and the rows of each character, with the leftmost pixel in bit `size - 1`."""
    glyphs = {}
    ascent = 0
    lines = iter(text.splitlines())
    for line in lines:
        key, _, value = line.partition(" ")
        if key == "FONT_ASCENT":
            ascent = int(value)
        elif key == "ENCODING":
            code_point = int(value)
        elif key == "DWIDTH":
            width = int(value.split()[0])
        elif key == "BBX":
            w, h, x, y = map(int, value.split())
        elif key == "BITMAP":
            rows = [0] * size
            fits = x >= 0 and x + w <= size
            for row in range(ascent - y - h, ascent - y):
                bits = next(lines)
                if fits and 0 <= row < size:
                    rows[row] = int(bits, 16) >> (len(bits) * 4 - w) << (size - x - w)
            if fits:
                glyphs[code_point] = (width, rows)
    return glyphs


def load_font(size: int) -> dict[int, tuple[int, list[int]]]:
    with download(size) as archive:
        def variant(language: str):
            name = f"fusion-pixel-{size}px-monospaced-{language}.bdf"
            return load_bdf(archive.read(name).decode("utf-8"), size)

        glyphs = variant("zh_hans")
        # Quotes, dots and dashes that take one column in a terminal, but a full-width character in Chinese.
        for code_point, glyph in variant("latin").items():
            if glyph[0] < glyphs[code_point][0]:
                glyphs[code_point] = glyph
    # Its private characters are buttons of game controllers. Terminal programs expect Nerd Fonts there.
    return {c: glyph for c, glyph in glyphs.items() if c != 0xFFFE and not 0xE000 <= c <= 0xF8FF}


def pack(rows: list[int], size: int) -> bytes:
    bits = 0
    for row in rows:
        bits = bits << size | row
    length = (size * size + 7) // 8
    return (bits << (length * 8 - size * size)).to_bytes(length, "big")


def build(glyphs: dict[int, tuple[int, list[int]]], size: int) -> bytes:
    pages = sorted({code_point >> 8 for code_point in glyphs})
    assert len(pages) < 256 and pages[-1] < PAGE_TABLE_LEN and len(glyphs) < 65536
    table = bytearray(PAGE_TABLE_LEN)
    index = bytearray()
    characters = bytearray()
    count = 0
    for number, page in enumerate(pages, 1):
        table[page] = number
        present = [low for low in range(256) if page << 8 | low in glyphs]
        full = [low for low in present if glyphs[page << 8 | low][0] == size]
        index += count.to_bytes(2, "little")
        for bits in present, full:
            index += sum(1 << low for low in bits).to_bytes(32, "little")
        for low in present:
            characters += pack(glyphs[page << 8 | low][1], size)
        count += len(present)
    return bytes(table + index + characters)


def build_marks(code_points: set[int]) -> bytes:
    pairs = []
    # Of the Latin and Greek ones without a glyph, the firmware draws the parts.
    for both in code_points | set(range(0xC0, 0x400)) | set(range(0x1E00, 0x1F00)):
        parts = unicodedata.decomposition(chr(both)).split()
        # Others say how they differ first, or are only another number for the same character.
        if both < 0x10000 and len(parts) == 2 and not parts[0].startswith("<"):
            base, mark = (int(part, 16) for part in parts)
            pairs.append((mark, base, both))
    return b"".join(struct.pack("<3H", *pair) for pair in sorted(pairs))


def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    ap = argparse.ArgumentParser(description="Makes the fonts that are built into the firmware")
    ap.add_argument("--out", default=os.path.join(root, "crates/pico-term-core/assets"))
    args = ap.parse_args()
    code_points = set()
    for size in SHA256:
        glyphs = load_font(size)
        code_points |= glyphs.keys()
        data = build(glyphs, size)
        path = os.path.join(args.out, f"fusion_{size}px.bin")
        with open(path, "wb") as f:
            f.write(data)
        print(f"{path}: {len(glyphs)} characters, {len(data)} bytes")
    data = build_marks(code_points)
    with open(os.path.join(args.out, "../../pico-term-vt/assets/marks.bin"), "wb") as f:
        f.write(data)
    print(f"marks.bin: {len(data) // 6} characters, {len(data)} bytes")


if __name__ == "__main__":
    main()
