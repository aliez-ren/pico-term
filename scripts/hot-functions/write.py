# write.py ELF LIBRARY < NAMES: puts the sections of these functions into `.hot` of firmware/memory.x, in this order.
# LIBRARY is libghostty-vt.a, whose functions are not always in a section with their own name.
import fnmatch
import os
import re
import subprocess
import sys

MEMORY = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../firmware/memory.x")
HOT = re.compile(r"( *\.hot : .*?\{\n)(.*?)( *\} > FLASH)", re.S)


def sections(elf, library):
    """The section that each function came from, by its name."""
    found = {}
    for line in subprocess.check_output(["llvm-nm", elf], text=True).splitlines():
        address, kind, name = line.split(None, 2)
        if kind in "tTwW":
            found[name] = f".text.{name}"
    for line in subprocess.check_output(["llvm-objdump", "-t", library], text=True).splitlines():
        # 00000000 g     F .text.terminal.c.terminal.vt_write	000036e6 ghostty_terminal_vt_write
        # Without `g`, it may be a function that the firmware has from elsewhere, such as memcpy.
        if match := re.match(r"[0-9a-f]+ g.{6} (\.text\.[^\t]+)\t[0-9a-f]+ (?:\.hidden )?(.+)", line):
            if match[2] in found:
                found[match[2]] = match[1]
    return found


def identifiers(name):
    """The names in a mangled one of Rust, such as `3mem`, without the hashes of the crates."""
    found, at = [], 0
    while match := re.compile(r"(?:(?<=_)|(?<=[A-Za-z]))([1-9]\d*)_?(?=[A-Za-z_])").search(name, at):
        start = match.end()
        end = start + int(match[1])
        # Numbers are also in hashes and in references to what was before.
        if re.fullmatch(r"[A-Za-z_]\w*", name[start:end]) and end <= len(name) and not in_hash(name, match.start()):
            found.append(name[match.start() : end])
            at = end
        else:
            at = match.end()
    return found


def in_hash(name, at):
    """Whether this is between `Cs` or `B` and the `_` behind it."""
    return re.search(r"(?:Cs|B|s|K[a-z])[0-9A-Za-z]*$", name[:at]) is not None and "_" in name[at:]


def patterns(section):
    """What may stand for this section, from the one that says the least on."""
    name = section.removeprefix(".text.")
    if not name.startswith("_R"):
        # Zig numbers its types.
        yield ".text." + re.sub(r"\(.*\)|__struct_\d+", "*", name)
        return
    # A closure has the names of the function that it is in.
    lead = re.match(r"_R(?:NC)*", name)[0]
    names = identifiers(name)
    for count in range(2, len(names) + 1):
        for start in dict.fromkeys(("_R", lead)):
            yield f".text.{start}*" + "*".join(names[:count])
            yield f".text.{start}*" + "*".join(names[:count]) + "*"


def main():
    elf, library = sys.argv[1:]
    section_of = sections(elf, library)
    everything = set(section_of.values())

    def matches(pattern):
        return {section for section in everything if fnmatch.fnmatchcase(section, pattern)}

    with open(MEMORY) as file:
        text = file.read()
    before = re.findall(r"\*\((.+)\)", HOT.search(text)[2])
    lines = []
    for name in sys.stdin.read().splitlines():
        section = section_of[name]
        # Those that are there stay as they are.
        for pattern in [*before, *patterns(section)]:
            if matches(pattern) == {section}:
                lines.append(f"        *({pattern})\n")
                break
        else:
            sys.exit(f"Nothing stands for {section} alone")
    with open(MEMORY, "w") as file:
        file.write(HOT.sub(lambda match: match[1] + "".join(lines) + match[3], text, count=1))


main()
