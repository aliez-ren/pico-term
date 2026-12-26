# memory.py WHAT PEAK HEAP MEMORY STACK_BEFORE STACK: how the heap is, and the most of it and of the
# stack in use so far, from the emulator's dumps
import re, sys


def read(name):
    text = open(name).read()
    rows = re.findall(r"^([0-9a-f]{8})  ((?:[0-9a-f]{2} ?)+)", text, re.M)
    return int(rows[0][0], 16), bytes.fromhex("".join(row for _, row in rows).replace(" ", ""))


def word(data, at):
    return int.from_bytes(data[at : at + 4], "little")


peak = word(read(sys.argv[2])[1], 0)
base, memory = read(sys.argv[4])
# The allocator links the free pieces by address; each starts with its size and the next one, in
# whichever order the compiler chose.
heads = [word(read(sys.argv[3])[1], at) for at in range(0, 28, 4)]


def pieces(at, order):
    found = []
    while at:
        if not base <= at <= base + len(memory) - 8 or len(found) > 5000:
            return None
        size, next_at = word(memory, at - base + 4 * order), word(memory, at - base + 4 - 4 * order)
        if not 0 < size <= len(memory) or 0 < next_at <= at:
            return None
        found.append(size)
        at = next_at
    return found


lists = [found for at in heads if base <= at < base + len(memory) for order in (0, 1) if (found := pieces(at, order))]
free = max(lists, key=sum, default=[0])
_, before = read(sys.argv[5])
_, stack = read(sys.argv[6])
untouched = next((at for at in range(0, len(stack), 4) if stack[at : at + 4] != before[at : at + 4]), len(stack))
sizes = " ".join(f"{size / 1024:.0f}" for size in sorted(free, reverse=True)[:5])
print(f"     {sys.argv[1]}: heap {(len(memory) - sum(free)) / 1024:.0f} KiB (at most {peak / 1024:.0f} of {len(memory) / 1024:.0f}; largest free {sizes}),"
      f" stack at most {(len(stack) - untouched) / 1024:.0f} of {len(stack) / 1024:.0f} KiB")
