# Measures how fast the firmware is while it runs in picocalc-sim, which notes when it gets to some functions.
# The firmware is the real one, with nothing in it for that.
#   speed.py stops [--output] ELF: what the script of the emulator has to say at the start. After that,
#     `debug events FILE` writes down the last 2048 times, so it has to come every few seconds, and with
#     --output several times a second.
#   speed.py check [--still MS] [--fps N] [--output KB] FILE...: with all of these files, says how long the app
#     stood still at most, and for the last seconds with --fps how often it drew the terminal, and with --output
#     how much output it took per second. Fails if that is too bad.
import argparse
import re
import statistics
import subprocess
import sys

# The keyboard and the app take turns, so nobody sees a key or draws while this does not come.
KEYBOARD = r"TaskStorage.*kbd_task.*poll"
# What Core 1 does for each frame of the terminal, and not the generic functions that have it as a parameter.
FRAME = r"^_RNC.*terminal.*draw_frame"
# What gets each piece of the output before the terminal does, with its length in r3. What follows the end of a frame
# comes twice.
OUTPUT = r"^_RN.*3hal15keep_next_frame$"
# How many `debug events` has at most.
KEPT = 2048
# How long the output is looked at.
SECONDS = 4


def stops(elf, output):
    symbols = [line.split() for line in subprocess.check_output(["llvm-nm", elf], text=True).splitlines()]
    wanted = [("KEYBOARD", KEYBOARD), ("FRAME", FRAME)] + [("OUTPUT {r3}", OUTPUT)] * output
    for name, pattern in wanted:
        found = {line[0] for line in symbols if len(line) == 3 and line[1] in "tT" and re.search(pattern, line[2])}
        if len(found) != 1:
            sys.exit(f"{len(found)} functions are like {pattern}, so scripts/speed.py has to change")
        print(f"debug break {found.pop()} log {name}")


def read(files):
    """When there was which one, in microseconds. Each file goes on somewhere in the one before."""
    events = []
    for name in files:
        with open(name) as file:
            lines = [re.match(r"(\d+)\.(\d{6}) .*: (.*)$", line) for line in file]
        # Others, such as those of `debug on stack-overflow`, take a place, too.
        new = [(int(line[1]) * 1_000_000 + int(line[2]), line[3]) for line in lines if line]
        if len(new) >= KEPT and new[0][0] > (events[-1][0] if events else 0):
            sys.exit(f"BAD  {name} comes too late: the emulator has forgotten what was before")
        last = events[-1] if events else (0, "")
        events += [event for event in new if event > last]
    return events


def check(files, still, fps, output):
    events, results = read(files), []

    def say(is_good, text):
        results.append(is_good)
        print("ok  " if is_good else "BAD ", text)

    looks = [at for at, name in events if name == "KEYBOARD"]
    if len(looks) < 200:
        sys.exit(f"BAD  the firmware looked at the keyboard only {len(looks)} times")
    pauses = sorted(((after - before, before) for before, after in zip(looks, looks[1:])), reverse=True)[:3]
    longest = ", ".join(f"{pause / 1000:.1f} ms after {at / 1e6:.1f} s" for pause, at in pauses)
    say(pauses[0][0] <= still * 1000, f"the app stands still for at most {longest}")
    if fps:
        frames = [at for at, name in events if name == "FRAME"]
        end = events[-1][0]
        rates = [sum(0 <= end - at - n * 1_000_000 < 1_000_000 for at in frames) for n in range(SECONDS)]
        say(statistics.median(rates) >= fps, f"much output is drawn so many times a second: {rates}")
    if output:
        end = events[-1][0]
        recent = [name for at, name in events if end - at < SECONDS * 1_000_000]
        rate = sum(int(name.split()[1], 0) for name in recent if name.startswith("OUTPUT ")) / SECONDS / 1000
        say(rate >= output, f"it takes {rate:.0f} kB of output per second")
    sys.exit(not all(results))


parser = argparse.ArgumentParser()
commands = parser.add_subparsers(required=True)
one = commands.add_parser("stops")
one.add_argument("elf")
one.add_argument("--output", action="store_true")
one.set_defaults(run=stops)
one = commands.add_parser("check")
one.add_argument("files", nargs="+")
one.add_argument("--still", type=float, required=True)
one.add_argument("--fps", type=float)
one.add_argument("--output", type=float)
one.set_defaults(run=check)
arguments = vars(parser.parse_args())
arguments.pop("run")(**arguments)
