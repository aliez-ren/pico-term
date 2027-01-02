# test.py rex|herdr-core DIR: uses a pane of a new server with the firmware, and with another client.
# test.py speed|speed-log|speed-cjk|speed-few|speed-part|speed-program DIR: measures how fast the firmware is with the first
# one. It has to be an ELF file.
# SIM, MKCARD and FIRMWARE are what to run. With RECORD, SIM is that of scripts/hot-functions, and DIR/flash.record gets what
# it reads from the flash.
import base64
import json
import os
import queue
import re
import shlex
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

KIND, OUT = sys.argv[1:]
SIM, MKCARD, FIRMWARE = (os.environ[name] for name in ("SIM", "MKCARD", "FIRMWARE"))
SPEED = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "speed.py")
RECORD = "RECORD" in os.environ
if RECORD:
    os.environ["XIP_RECORD"] = f"{OUT}/flash.record"
# Of the firmware with its default font, and of the other client.
OURS, FOREIGN = (64, 31), (132, 50)
SHELL = ["/usr/bin/env", "ENV=", "HISTFILE=/dev/null", "INPUTRC=/dev/null", "PS1=$ ", "/bin/sh", "-i"]
# Writes a history, and takes the whole screen once `go` is there. Then the next key goes to `got`.
WHOLE_SCREEN = """\
i=0
while [ $i -lt 200 ]; do i=$((i + 1)); echo "line $i"; done
touch written
until [ -e go ]; do sleep 0.1; done
stty raw -echo
printf '\\033[?1049h\\033[2J\\033[HThe whole screen'
touch taken
dd bs=1 count=4 of=got 2>/dev/null
stty sane
printf '\\033[?1049l'
"""

# Asks to be told of new colors, and then for the background.
COLORS = """\
stty raw -echo
printf '\\033[?2031h'
dd bs=1 count=9 of=told 2>/dev/null
printf '\\033[?2031l\\033]11;?\\033\\\\'
stty min 0 time 20
dd bs=100 count=1 of=background 2>/dev/null
stty sane
touch asked
"""


def until(what, seconds, done, is_said=True):
    end = time.monotonic() + seconds
    while not done():
        if time.monotonic() > end:
            sys.exit(f"BAD  {what}: not within {seconds} s")
        time.sleep(0.1)
    if is_said:
        print("ok  ", what, flush=True)


def program(name):
    return shutil.which(name) or sys.exit(f"This needs the {name} command")


def output(*args, **options):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE, text=True, timeout=20, **options).stdout


class HerdrCoreClient:
    """Speaks the framed protocol: channel, kind and length before each frame. Channel 0 is JSON-RPC."""

    def __init__(self, server):
        self.terminal, self.last_id, self.messages = server.terminal, 0, queue.Queue()
        self.process = subprocess.Popen(
            [server.hc, "connect"], env=server.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE
        )
        hello = {"jsonrpc": "2.0", "id": 0, "method": "hello", "params": {"framed": True, "generation": 1}}
        self.process.stdin.write(json.dumps(hello).encode() + b"\n")
        self.process.stdin.flush()
        self.process.stdout.readline()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        while len(head := self.process.stdout.read(9)) == 9:
            channel, _, length = struct.unpack("<IBI", head)
            body = self.process.stdout.read(length)
            if channel == 0:
                self.messages.put(json.loads(body))

    def call(self, method, **params):
        self.last_id += 1
        body = json.dumps({"jsonrpc": "2.0", "id": self.last_id, "method": method, "params": params}).encode()
        self.process.stdin.write(struct.pack("<IBI", 0, 0, len(body)) + body)
        self.process.stdin.flush()
        while (message := self.messages.get(timeout=10)).get("id") != self.last_id:
            pass
        return message["result"]

    def take_size(self):
        cols, rows = FOREIGN
        self.call("terminal.attach", terminal=self.terminal, cols=cols, rows=rows, size_control=True, history=0)

    def size(self):
        terminal = self.call("terminal.get", terminal=self.terminal)
        size = terminal if "cols" in terminal else terminal["size"]
        return size["cols"], size["rows"]

    def leave(self):
        self.process.terminate()
        self.process.wait(5)


class RexClient:
    """Speaks `rex.control.v1` over a WebSocket."""

    def __init__(self, server):
        self.last_id = 0
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.settimeout(10)
        self.socket.connect(server.socket)
        head = [
            "GET /api/control HTTP/1.1",
            "Host: localhost",
            "Upgrade: websocket",
            "Connection: Upgrade",
            f"Sec-WebSocket-Key: {base64.b64encode(os.urandom(16)).decode()}",
            "Sec-WebSocket-Version: 13",
            "Sec-WebSocket-Protocol: rex.control.v1",
        ]
        self.socket.sendall("\r\n".join([*head, "", ""]).encode())
        self.input = self.socket.makefile("rb")
        status = self.input.readline()
        assert b" 101 " in status, status
        while self.input.readline().strip():
            pass
        client = {"kind": "app", "platform": "other", "name": "test", "version": "0", "label": "test"}
        self.send({"type": "hello", "api_revision": 37, "api_min_revision": 0, "client": client})
        self.receive()
        self.call("session.bootstrap", event_scope="server")
        session = self.call("session.list")["sessions"][0]["session_id"]
        view = json.dumps(self.call("session.attach", session_id=session))
        self.pane = {"session_id": session, "block_id": re.search(r"block:[0-9a-f-]+", view)[0]}

    def send(self, message, opcode=1):
        body = json.dumps(message).encode() if opcode == 1 else message
        mask = os.urandom(4)
        length = bytes([128 | len(body)]) if len(body) < 126 else b"\xfe" + struct.pack(">H", len(body))
        masked = bytes(byte ^ mask[i % 4] for i, byte in enumerate(body))
        self.socket.sendall(bytes([128 | opcode]) + length + mask + masked)

    def receive(self):
        while True:
            first, length = self.input.read(2)
            if length == 126:
                (length,) = struct.unpack(">H", self.input.read(2))
            elif length == 127:
                (length,) = struct.unpack(">Q", self.input.read(8))
            body = self.input.read(length)
            if first & 15 == 9:
                self.send(body, 10)
            elif first & 15 == 1:
                return json.loads(body)

    def call(self, method, **payload):
        self.last_id += 1
        self.send({"type": "request", "id": str(self.last_id), "method": method, "payload": payload})
        while (message := self.receive()).get("id") != str(self.last_id):
            pass
        return message.get("payload", message)

    def take_size(self):
        pane, (columns, rows) = self.pane, FOREIGN
        self.call("session.own_block", session_id=pane["session_id"], block_ids=[pane["block_id"]], mode="take")
        self.call("com.superlogical.terminal.resize", **pane, args={"columns": columns, "rows": rows})

    def size(self):
        size = self.call("com.superlogical.terminal.size", **self.pane, args={})
        return size["columns"], size["rows"]

    def leave(self):
        self.socket.shutdown(socket.SHUT_RDWR)
        self.socket.close()


class Rex:
    Client = RexClient

    def __init__(self, run, tmp):
        rex, self.socket = program("rex"), f"{tmp}/rex.sock"
        env = {name: value for name, value in os.environ.items() if not name.startswith("REX")}
        open(f"{tmp}/empty.lua", "w").close()
        listen, state = ["--listen", f"unix://{self.socket}"], ["--state-dir", f"{tmp}/state", "--restore=false"]
        run("server", [rex, "server", "run", *listen, *state, "--config", f"{tmp}/empty.lua"], env=env)
        until("the server runs", 15, lambda: os.path.exists(self.socket))
        new = [rex, "-S", f"unix://{self.socket}", "--autostart=false", "new", "test", "--json"]
        output(*new, "--cwd", f"{tmp}/home", "--", *SHELL, env=env)
        self.connect = f"REX_SERVER=unix://{self.socket} exec {shlex.quote(rex)} __internal dial-stdio 2>/dev/null"

    def stop(self):
        pass


class HerdrCore:
    Client = HerdrCoreClient

    def __init__(self, _run, tmp):
        self.hc = program("hc")
        self.env = {
            "PATH": os.environ["PATH"],
            "HOME": f"{tmp}/home",
            "XDG_RUNTIME_DIR": f"{tmp}/run",
            "HC_SESSION": "test",
            "SHELL": "/bin/sh",
        }
        started = output(self.hc, "run", "--bg", "--json", *SHELL, env=self.env, cwd=f"{tmp}/home")
        self.terminal = json.loads(started)["address"]
        env = " ".join(f"{name}='{value}'" for name, value in self.env.items())
        self.connect = f"exec env -i {env} {shlex.quote(self.hc)} connect 2>/dev/null"

    def stop(self):
        subprocess.run([self.hc, "server", "stop"], env=self.env, capture_output=True, timeout=15)


def start_sshd(run, tmp, connect):
    """Returns the port. Whoever logs in gets the server."""
    for name in ("host", "user"):
        output("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "test", "-f", f"{tmp}/{name}")
    with open(f"{tmp}/dial", "w") as file:
        file.write(f"#!/bin/sh\necho $$ >>{tmp}/login\n{connect}\n")
    os.chmod(f"{tmp}/dial", 0o700)
    with open(f"{tmp}/authorized", "w") as file, open(f"{tmp}/user.pub") as key:
        file.write(f'restrict,command="{tmp}/dial" {key.read()}')
    with socket.socket() as free:
        free.bind(("127.0.0.1", 0))
        port = free.getsockname()[1]
    with open(f"{tmp}/sshd.conf", "w") as file:
        file.write(
            f"Port {port}\nListenAddress 127.0.0.1\nHostKey {tmp}/host\nAuthorizedKeysFile {tmp}/authorized\n"
            "StrictModes no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPidFile none\n"
        )
    run("sshd", [program("sshd"), "-D", "-e", "-f", f"{tmp}/sshd.conf"])
    return port


class Device:
    """The firmware in the emulator."""

    def __init__(self, run, tmp, port):
        self.tmp = tmp
        # With the key that it would ask about.
        host_key = output("ssh-keygen", "-lf", f"{tmp}/host.pub").split()[1]
        user = output("id", "-un").strip()
        server = {"alias": "T", "host": f"10.0.2.2:{port}", "user": user, "host_key": host_key}
        if KIND == "herdr-core":
            server["kind"] = KIND
        config = {"wifi_ssid": "PicoCalc-Sim", "wifi_pass": "picocalc", "servers": [server], "active_server": 0}
        os.makedirs(f"{tmp}/files/PICOTERM")
        with open(f"{tmp}/files/PICOTERM/CONFIG.JSN", "w") as file:
            json.dump({**config, "language": "en", "tailscale": False}, file)
        shutil.copy(f"{tmp}/user", f"{tmp}/files/PICOTERM/SSH.KEY")
        output(MKCARD, f"{tmp}/sd.img", "-s", "64", f"{tmp}/files")
        os.mkfifo(f"{tmp}/script")
        board = ["--board", "pico2_w", "--flash", "none", "--card", f"{tmp}/sd.img", "--protection"]
        run("sim", [SIM, "--headless", *board, "--console", "--script", f"{tmp}/script", "-t", "200", FIRMWARE])
        self.script = open(f"{tmp}/script", "w", buffering=1)

    def say(self, line):
        self.script.write(line + "\n")

    def shot(self, name):
        done = f"{self.tmp}/done.png"
        # The second one is there when the first is complete.
        self.say(f"screenshot {OUT}/{name}.png")
        self.say(f"screenshot {done}")
        until(f"screenshot {name}", 20, lambda: os.path.exists(done) and os.path.getsize(done))
        os.remove(done)
        with open(f"{OUT}/{name}.png", "rb") as file:
            return file.read()


def let_answer(tmp, answers):
    """Whether the servers answer from now on, or are only there. More than one may be connected."""
    with open(f"{tmp}/login") as file:
        for pid in file.read().split():
            try:
                os.kill(int(pid), signal.SIGCONT if answers else signal.SIGSTOP)
            except ProcessLookupError:
                pass


def use_pane(server, device, tmp):
    home, typed = f"{tmp}/home", ""

    def exists(name):
        return os.path.exists(f"{home}/{name}")

    def content(name):
        with open(f"{home}/{name}", "rb") as file:
            return file.read().decode()

    def command(what, word):
        nonlocal typed
        typed += word + "\n"
        device.say(f"type echo {word} >>typed\\n")
        until(what, 15, lambda: exists("typed") and content("typed") == typed)

    until("the firmware logs in", 60, lambda: os.path.exists(f"{tmp}/login"))
    time.sleep(5)
    device.say("key enter")
    time.sleep(3)
    command("typing gets to the shell", "one")
    other = server.Client(server)
    until("the pane has our size", 5, lambda: other.size() == OURS)
    device.shot("1-open")

    other.take_size()
    until("another client takes the size", 5, lambda: other.size() == FOREIGN)
    time.sleep(1.5)
    device.shot("2-foreign")
    if other.size() != FOREIGN:
        sys.exit("BAD  the size was taken back without a key")
    # This does not get to the shell, or there would be no such command as the next one.
    device.say("type x")
    until("a key takes it back", 10, lambda: other.size() == OURS)
    time.sleep(3)
    command("the shell gets only the next keys", "two")
    device.shot("3-taken-back")

    other.take_size()
    until("another client takes the size again", 5, lambda: other.size() == FOREIGN)
    other.leave()
    time.sleep(3)
    other = server.Client(server)
    until("the size is back when it leaves", 5, lambda: other.size() == OURS)
    other.leave()
    command("typing goes on", "three")
    device.shot("4-other-left")

    with open(f"{home}/whole-screen", "w") as file:
        file.write(WHOLE_SCREEN)
    device.say("type sh whole-screen\\n")
    until("a program writes a history", 15, lambda: exists("written"))
    time.sleep(2)
    device.say("key pageup")
    time.sleep(2)
    device.shot("5-history")
    open(f"{home}/go", "w").close()
    until("it takes the whole screen", 10, lambda: exists("taken"))
    time.sleep(2)
    device.shot("6-whole-screen")
    if content("got"):
        sys.exit("BAD  the key that opens the history got to the program")
    device.say("key pageup")
    until("the program gets the next key", 10, lambda: content("got") == "\x1b[5~")
    time.sleep(1)
    command("typing goes on after that", "four")

    time.sleep(1)
    before = device.shot("6a-lights-on")
    device.say("key power")
    time.sleep(1)
    if device.shot("6b-lights-off") == before:
        sys.exit("BAD  the on/off key does nothing")
    device.say("key power")
    time.sleep(1)
    if device.shot("6c-lights-on-again") != before:
        sys.exit("BAD  the screen is not as it was before the on/off key")
    command("typing goes on after the on/off key", "awake")

    device.say("key f1")
    time.sleep(3)
    let_answer(tmp, False)
    device.say("key enter")
    # 39 keys, for which there is room.
    word = "typed-while-it-is-opening"
    typed += word + "\n"
    device.say(f"type echo {word} >>typed\\n")
    time.sleep(6)
    let_answer(tmp, True)
    until("keys wait for a slow server", 15, lambda: content("typed") == typed)

    # Every key does something at once, although the server does not answer.
    time.sleep(2)
    let_answer(tmp, False)
    keys = [("f1", "list"), ("s", "settings"), ("esc", "list-again"), ("enter", "opening"), ("esc", "not-opened")]
    keys += [("s", "settings-again")]
    shots = [device.shot("7-hangs-pane")]
    for number, (key, name) in enumerate(keys):
        device.say(f"key {key}")
        time.sleep(1.5)
        shots.append(device.shot(f"7-hangs-{number}-{name}"))
        if shots[-1] == shots[-2]:
            sys.exit(f"BAD  the {key} key does nothing while the server does not answer")
    print("ok   nobody has to wait for a server that does not answer", flush=True)
    let_answer(tmp, True)
    device.say("key esc")
    time.sleep(5)
    device.say("key enter")
    time.sleep(3)
    command("it goes on when the server does", "five")

    with open(f"{home}/colors", "w") as file:
        file.write(COLORS)
    device.say("type sh colors\\n")
    until("a program wants to know of new colors", 10, lambda: exists("told"))
    time.sleep(1)
    device.say("key f1")
    time.sleep(2)
    # The second theme is Pico Light.
    device.say("type s")
    device.say("key enter")
    device.say("key down")
    device.say("key enter")
    device.say("key esc")
    time.sleep(3)
    if content("told"):
        sys.exit("BAD  the program was told of the theme before its pane opened")
    device.say("key enter")
    until("it is told when its pane opens", 10, lambda: content("told") == "\x1b[?997;2n")
    until("it asks for the color", 10, lambda: exists("asked"))
    if "rgb:f8f8/fafa/fcfc" not in content("background"):
        sys.exit(f"BAD  the background is {content('background')!r}")
    command("typing goes on with the other theme", "light")
    time.sleep(1)
    device.shot("8-light")


def measure_speed(device, tmp):
    files, done = [], f"{tmp}/done.txt"

    def now():
        """In seconds of the emulator, which is slower than this computer when there is much to do."""
        files.append(f"{OUT}/events-{len(files):03}.txt")
        # The second one is there when the first is complete.
        device.say(f"debug events {files[-1]}\ndebug events {done}")
        until("the emulator answers", 20, lambda: os.path.exists(done), is_said=False)
        os.remove(done)
        with open(files[-1]) as file:
            return max((float(line.split()[0]) for line in file if line[0].isdigit()), default=0)

    def measure(seconds):
        end = now() + seconds
        while now() < end:
            # The emulator forgets what was before long.
            time.sleep(0.2)

    while not os.path.exists(f"{tmp}/login"):
        if now() > 30:
            sys.exit("BAD  the firmware does not log in")
        time.sleep(0.5)
    measure(3)
    for key in ("enter", "f1", "s", "esc", "down", "up", "enter"):
        device.say(f"key {key}")
        measure(1)
    if KIND == "speed-few":
        # Paints the screen once, and then a few cells in the middle of each row in each frame.
        cells = "abcdefg " * (OURS[0] // 8 - 1)
        look = [f"\033[48;5;{17 + row % 6}m" for row in range(OURS[1])]
        text = "".join(f"\033[{row + 1}H{look[row]}|{cells}{' ' * 6}|" for row in range(OURS[1]))
        for frame in range(400):
            numbers = (f"\033[{row + 1};20H{look[row]}{(frame * 7 + row) % 10000:04}" for row in range(OURS[1]))
            text += "\033[?2026h" + "".join(numbers) + "\033[?2026l"
    elif KIND == "speed-log":
        lines = (f"Jan 01 12:{i // 60 % 60:02}:{i % 60:02} host daemon[{i}]: a line of a log\r\n" for i in range(3000))
        text = "".join(lines)
    elif KIND == "speed-cjk":
        text = "".join(f"{i} 这是一行没有颜色的中文输出，用来测量解码\r\n" for i in range(3000))
    elif KIND != "speed":
        # Paints the screen, or a third of it, in each frame, every four cells in other colors.
        text = ""
        for frame in range(40):
            text += "\033[?2026h"
            for row in range(OURS[1] // 3 if KIND == "speed-part" else OURS[1]):
                looks = [(frame * 5 + row * 7 + n * 11) % 30 for n in range(OURS[0] // 4)]
                text += f"\033[{row + 1}H" + "".join(f"\033[38;5;{20 + n};48;5;{200 - n * 3}m{n:04}" for n in looks)
            text += "\033[?2026l"
    else:
        text = "".join(f"\033[3{i % 8}m{i} some colored text \033[0m word\r\n" for i in range(3000))
    with open(f"{tmp}/home/text", "w") as file:
        file.write(text)
    device.say("type >begun; while :; do cat text; done\\n")
    until("much output arrives", 30, lambda: os.path.exists(f"{tmp}/home/begun"))
    if RECORD:
        device.say("debug profile start")
    measure(5)
    if RECORD:
        device.say(f"debug profile stop\ndebug profile write {OUT}/profile.txt")
    device.shot("much-output")
    # The app wants 60. The display takes 46 whole screens per second at most, but only gets the cells that changed. With
    # the last one, those are all of them.
    fps = 40 if KIND == "speed-program" else 57
    # That does not show how much output there is in a frame. This is a tenth less than it was when it was written.
    output_rate = {"speed": 395, "speed-log": 680, "speed-cjk": 330, "speed-part": 645, "speed-program": 465}.get(KIND, 0)
    limits = ["--still", "30", "--fps", str(fps), "--output", str(output_rate)]
    if subprocess.run([sys.executable, "-I", SPEED, "check", *limits, *files]).returncode:
        sys.exit(1)
    for name in files:
        os.remove(name)


def main():
    # Sockets need a short path, and sshd wants keys that nobody else can change.
    tmp = tempfile.mkdtemp(prefix="pico-sv.", dir="/tmp")
    os.mkdir(f"{tmp}/home")
    os.mkdir(f"{tmp}/run", 0o700)
    processes, server = [], None

    def run(name, args, **options):
        with open(f"{OUT}/{name}.log", "w") as log:
            processes.append(
                subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, **options)
            )

    # `timeout` in run.sh sends this. Then stop the others, too.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit("BAD  it takes too long"))
    try:
        server = (HerdrCore if KIND == "herdr-core" else Rex)(run, tmp)
        device = Device(run, tmp, start_sshd(run, tmp, server.connect))
        if KIND.startswith("speed"):
            device.say(output(sys.executable, "-I", SPEED, "stops", "--output", FIRMWARE))
            measure_speed(device, tmp)
        else:
            use_pane(server, device, tmp)
        device.say("quit")
    finally:
        if server:
            server.stop()
        if os.path.exists(f"{tmp}/login"):
            let_answer(tmp, True)
        for process in reversed(processes):
            process.terminate()
        for process in processes:
            try:
                process.wait(5)
            except subprocess.TimeoutExpired:
                process.kill()
        shutil.rmtree(tmp, ignore_errors=True)


main()
