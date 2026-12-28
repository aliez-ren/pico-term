# memory.py WHAT BEFORE STACK: the most of the stack in use so far, from the emulator's dumps
import re, sys


def read(name):
    rows = re.findall(r"^([0-9a-f]{8})  ((?:[0-9a-f]{2} ?)+)", open(name).read(), re.M)
    return bytes.fromhex("".join(row for _, row in rows).replace(" ", ""))


before, stack = read(sys.argv[2]), read(sys.argv[3])
untouched = next((at for at in range(0, len(stack), 4) if stack[at : at + 4] != before[at : at + 4]), len(stack))
print(f"     {sys.argv[1]}: stack at most {(len(stack) - untouched) / 1024:.1f} of {len(stack) / 1024:.1f} KiB")
