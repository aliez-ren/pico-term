#!/usr/bin/env bash
# Runs the firmware in picocalc-sim against Headscale, a second relay region and an official
# Tailscale client with a Rex server behind it, all on this computer: run.sh SCENARIO...
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$HERE/../.." && pwd)"

usage() {
  cat <<USAGE
Usage: $0 SCENARIO...
Several run at the same time, one for every four processors or as many as JOBS says.
FIRMWARE=ELF: a firmware to use instead of a new one, for \`wifi\` only.

Without a login on the SD card:
  login           turn Tailscale on, approve the QR code, pick the device, use its shell; then
                  start again, refresh, and turn Tailscale off and on
  late            approve after 190 seconds, with the server gone for a while
  damaged         either or both files with the identity are broken
  forgotten       the server deletes this device

Without Tailscale:
  wifi            eight servers, with a long history and much output
  changed-key     a server that has another key than before

With a login and saved servers, over a direct path or, with -relay, never over one:
  eight[-relay]      eight servers, with a long history and much output
  ws[-relay]         a ws:// server
  restart[-relay]    the device restarts
  elsewhere[-relay]  the device's home relay is not ours
  idle[-relay]       nothing happens for 290 seconds

As from home, in a network of its own (needs user namespaces): the control server is far away, packets
get lost, there are 27 regions of relays, and names take a while to look up:
  far             the device has many addresses, and one of them works
  far-blocked     none of them works, so everything goes over a relay
  far-offline     the control server cannot be reached
  far-moved       the device has a new key meanwhile
  far-late        the device is off at first
  far-asleep      one of its addresses is in our network, and nobody answers there
  far-blocked-asleep  the same, with everything over a relay
RUNS=N: how many times to start for the first two, 5 without it.

SCENARIO.1 SCENARIO.2 ... is the same one several times, for how long something takes.

Everything ends up in poc/tailscale/SCENARIO. "ok" lines are checked by the script; the
screenshots are to be looked at.
USAGE
}
[[ $# -gt 0 && "$1" != -* ]] || { usage; exit; }

if [[ -z "${TAILSCALE_TEST_TOOLS:-}" ]]; then
  export TAILSCALE_TEST_TOOLS=1
  exec nix shell --inputs-from "$ROOT_DIR" nixpkgs#headscale nixpkgs#tailscale nixpkgs#openssl nixpkgs#openssh \
    nixpkgs#mtools nixpkgs#python3 nixpkgs#zbar --command "$0" "$@"
fi
if [[ $# == 1 && "$1" == far* && -z "${FAR_NETWORK:-}" ]]; then
  # With the rights to set it up, and then without them, as sshd would do more as root.
  export FAR_NETWORK=1
  exec unshare --user --map-root-user --net bash -c \
    '"$0" "$2" && exec unshare --user --map-user="$3" --map-group="$4" "$1" "$2"' \
    "$HERE/far-network.sh" "$0" "$1" "$(id -u)" "$(id -g)"
fi
if [[ $# -gt 1 ]]; then
  cpus="$(getconf _NPROCESSORS_ONLN)"
  mkdir -p "$ROOT_DIR/poc/tailscale"
  # What each one says comes in one piece, when it is done.
  printf '%s\n' "$@" | awk '!seen[$0]++' | xargs -P "${JOBS:-$((cpus < 8 ? 1 : cpus / 4))}" -I{} \
    bash -c '"$0" "$2" >"$1/$2.log" 2>&1; result=$?; cat "$1/$2.log"; exit $result' "$0" "$ROOT_DIR/poc/tailscale" {} || exit 1
  exit
fi

SCENARIO="$1"
KIND="${SCENARIO%%.*}"
DIR="$ROOT_DIR/poc/tailscale/$SCENARIO"
force=999 fakes=0
# For how many milliseconds the app may stand still, see scripts/speed.py. More than 35 is too long, but how
# it is so far:
still=35
case "${KIND%-relay}" in
  # The snapshot of a screen where each word has other colors is made to fit in one piece.
  wifi | eight | elsewhere) still=80 ;;
  # To decode the snapshot of the first terminal, the app waits until a handshake gives the stack back.
  login) still=70 ;;
  # The files with the identity are emptied in one piece.
  damaged) still=50 ;;
esac
unset RELAY
[[ "$KIND" != *-relay ]] || { KIND="${KIND%-relay}"; export RELAY=1; }
case "$KIND" in
  login | forgotten) fakes=12 ;;
  late | damaged | wifi | changed-key | eight | ws | restart | idle) ;;
  # Without direct paths the firmware does not measure, and takes the first region.
  elsewhere) [[ -n "${RELAY:-}" ]] || force=998 ;;
  far | far-blocked | far-offline | far-moved | far-late | far-asleep | far-blocked-asleep) force=7 ;;
  *) echo "Unknown scenario '$SCENARIO'" >&2; usage >&2; exit 1 ;;
esac

source "$ROOT_DIR/scripts/find-sim.sh"
REX="$(command -v rex)" || { echo "This needs the rex command" >&2; exit 1; }
unset REX_BLOCK REX_SERVER REX_SESSION

rm -rf "$DIR"
mkdir -p "$DIR/elsewhere" "$DIR/files/PICOTERM"
cd "$DIR"
# Sockets need a short path, and sshd wants keys that nobody else can change.
# Its name claims the ports, so that runs at the same time have different ones. They are below 32768,
# where Linux starts to take ports for outgoing connections.
if [[ -n "${FAR_NETWORK:-}" ]]; then base=20000 TMP="$(mktemp -d /tmp/pico-ts.XXXXXX)"
else until base=$((20000 + RANDOM % 798 * 16)) TMP="/tmp/pico-ts.$base"; mkdir -m 700 "$TMP" 2>/dev/null; do sleep 0.1; done; fi
pids=() lock=""
cleanup() {
  [[ -z "$lock" ]] || rmdir "$lock"
  kill "${pids[@]}" 2>/dev/null || true
  wait 2>/dev/null || true
  rm -rf "$TMP"
}
trap cleanup EXIT
background() { "$@" & pids+=($!); }
wait_for() { for _ in $(seq 100); do [[ -S "$1" ]] && return; sleep 0.1; done; echo "No $1" >&2; exit 1; }

control=$base http=$((base + 1)) stun=$((base + 2)) http2=$((base + 4)) control2=$((base + 5)) stun2=$((base + 6)) slow_stun=$((base + 7))
rex_http=$((base + 3)) ssh=$((base + 8))

# All runs share a certificate authority and the firmware with it, one with direct paths and one
# without, as linking takes 20 seconds. Only the port of the server differs, which is put into a copy.
CA="$ROOT_DIR/poc/tailscale/ca"
target="$ROOT_DIR/firmware/target/tailscale${RELAY:+-relay}"
build() {
  if [[ -n "${FIRMWARE:-}" ]]; then cp "$FIRMWARE" fw.elf; return; fi
  (cd "$ROOT_DIR/firmware" && CONTROL="https://localhost:00000" CA_DER="$CA/ca.der" cargo build --release --target-dir "$target") &&
    python3 -I - "$target/thumbv8m.main-none-eabihf/release/pico-term-fw" "$control" <<'PY'
import sys
data = open(sys.argv[1], "rb").read()
old, new = b"https://localhost:00000", b"https://localhost:%05d" % int(sys.argv[2])
if data.count(old) != 1:
    sys.exit("The firmware does not have the address of the server exactly once")
open("fw.elf", "wb").write(data.replace(old, new))
PY
}
lock() { until mkdir "$1" 2>/dev/null; do sleep 0.1; done; lock="$1"; }
unlock() { rmdir "$lock"; lock=""; }
mkdir -p "$target" "$CA"
lock "$CA/lock"
if ! openssl x509 -checkend 86400 -noout -in "$CA/ca.pem" >/dev/null 2>&1; then
  openssl ecparam -name secp384r1 -genkey -noout -out "$CA/ca.key"
  openssl req -x509 -new -key "$CA/ca.key" -sha384 -days 30 -subj "/CN=pico-term test CA" -out "$CA/new.pem" 2>/dev/null
  openssl x509 -in "$CA/new.pem" -outform der -out "$CA/ca.der"
  mv "$CA/new.pem" "$CA/ca.pem"
fi
"$ROOT_DIR/scripts/link-tailfeather.sh"
unlock
lock "$target/test.lock"
build >build.log 2>&1 || { tail -40 build.log; exit 1; }
unlock

openssl ecparam -name prime256v1 -genkey -noout -out key.pem
openssl req -new -key key.pem -subj "/CN=localhost" -out leaf.csr
openssl x509 -req -in leaf.csr -CA "$CA/ca.pem" -CAkey "$CA/ca.key" -CAserial ca.srl -CAcreateserial -sha384 -days 30 -out cert.pem 2>/dev/null \
  -extfile <(printf 'basicConstraints=critical,CA:FALSE\nsubjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n')

node() { # ID CODE STUN PORT
  echo "  $1: {regionid: $1, regioncode: $2, regionname: $2, nodes: [{name: ${1}a, regionid: $1, hostname: localhost, ipv4: 127.0.0.1, stunport: $3, stunonly: false, derpport: $4, insecurefortests: true}]}"
}
# 998 is the slower one, so everyone's home is 999 unless told otherwise.
if [[ -n "${FAR_NETWORK:-}" ]]; then
  python3 -I "$HERE/regions.py" yaml "$control" "$control2" >derp.yaml
  cc -shared -fPIC -o "$TMP/names.so" "$HERE/names.c" -ldl
else
  { echo "regions:"; node 999 near "$stun" "$control"; node 998 far "$slow_stun" "$control2"; } >derp.yaml
fi
config() { # FOLDER ID CODE PORT HTTP STUN SOCKET
  cat <<Y
server_url: https://localhost:$4
listen_addr: 127.0.0.1:$5
metrics_listen_addr: 127.0.0.1:0
grpc_listen_addr: 127.0.0.1:0
noise: {private_key_path: $1/noise.key}
prefixes: {v4: 100.64.0.0/10, v6: "fd7a:115c:a1e0::/48"}
derp: {server: {enabled: true, region_id: $2, region_code: $3, region_name: $3, verify_clients: false, stun_listen_addr: "127.0.0.1:$6", private_key_path: $1/derp.key, automatically_add_embedded_derp_region: false}, urls: [], paths: [$DIR/derp.yaml], auto_update_enabled: false}
database: {type: sqlite, sqlite: {path: $1/db.sqlite}}
policy: {mode: database}
disable_check_updates: true
dns: {magic_dns: false, base_domain: tailnet.invalid, override_local_dns: false}
unix_socket: $7
log: {level: info}
Y
}
config "$DIR" 999 near "$control" "$http" "$stun" "$TMP/hs.sock" >config.yaml
config "$DIR/elsewhere" 998 far "$control2" "$http2" "$stun2" "$TMP/hs2.sock" >elsewhere/config.yaml

hs() { headscale -c config.yaml "$@"; }
ts() { tailscale --socket="$TMP/ts.sock" "$@"; }
proxy() { background python3 -I "$HERE/proxy.py" cert.pem key.pem "$1" "$2" ${FAR_NETWORK:+10.0.2.2} >>proxy.log 2>&1; }
peer() { background env SSL_CERT_FILE="$CA/ca.pem" tailscaled --tun=userspace-networking --state="$TMP/state" --statedir="$TMP" --socket="$TMP/ts.sock" --port=0 --no-logs-no-support >>peer.log 2>&1; peer_pid=$!; }
hskey() { hs preauthkeys create --user 1 --expiration 20m 2>/dev/null | tail -1; }

background headscale serve -c config.yaml >headscale.log 2>&1
background headscale serve -c elsewhere/config.yaml >elsewhere/headscale.log 2>&1
proxy "$control" "$http"; proxy_pid=$!
proxy "$control2" "$http2"
background python3 -I "$HERE/stun.py" "$slow_stun" 60 >stun.log 2>&1
[[ -z "${FAR_NETWORK:-}" ]] || background python3 -I "$HERE/regions.py" serve >regions.log 2>&1

# The device's Rex server, over SSH and ws://. Its shell adds a line to `typed` for each T<Enter>.
cat >"$TMP/shell" <<S
#!/bin/sh
PS1='\$ '
T() { echo T >>'$DIR/typed'; echo "typed \$(wc -l <'$DIR/typed')"; }
# Lines of ten words in as many colors as possible, or in \$2.
flood() { awk 'BEGIN { for (y = 0; y < '"\$1"'; y++) { for (x = 0; x < 10; x++) { c = (x * 11 + y * 7) % '"\${2:-9999}"'; printf "\033[38;5;%d;48;5;%dmword123", c % 256, c % 251 } print "\033[0m" } }'; }
both() { flood 500 "\$1"; printf '\033[?1049h'; flood 39 "\$1"; read -r _; printf '\033[?1049l'; }
S
printf 'touch %q\n' "$DIR/typed" >>"$TMP/shell"
touch "$TMP/empty.lua" typed
background "$REX" server run --listen "unix://$TMP/rex.sock" --extra-listen "http://127.0.0.1:$rex_http" --allow-anonymous \
  --state-dir "$TMP/rex" --restore=false --config "$TMP/empty.lua" >rex.log 2>&1
for name in host user; do ssh-keygen -q -t ed25519 -N '' -C test -f "$TMP/$name"; done
printf '#!/bin/sh\nexport REX_SERVER=unix://%s/rex.sock\nexec "%s" __internal dial-stdio 2>/dev/null\n' "$TMP" "$REX" >"$TMP/dial"
chmod 700 "$TMP/dial"
echo "restrict,command=\"$TMP/dial\" $(cat "$TMP/user.pub")" >"$TMP/authorized"
{
  for n in {0..7}; do echo "Port $((ssh + n))"; done
  printf '%s\n' "ListenAddress 127.0.0.1" "HostKey $TMP/host" "AuthorizedKeysFile $TMP/authorized" "StrictModes no" \
    "PasswordAuthentication no" "KbdInteractiveAuthentication no" "PidFile none"
} >"$TMP/sshd.conf"
background "$(command -v sshd)" -D -e -f "$TMP/sshd.conf" >sshd.log 2>&1

wait_for "$TMP/hs.sock"
hs users create test >/dev/null 2>&1
peer
wait_for "$TMP/ts.sock"
timeout 20 tailscale --socket="$TMP/ts.sock" up --login-server="http://127.0.0.1:$http" --authkey="$(hskey)" --hostname=official >up.log 2>&1
ts debug force-prefer-derp $force
ts debug restun
if [[ -n "${FAR_NETWORK:-}" ]]; then
  for _ in $(seq 100); do ts status --json | grep -q '"Relay": "r7"' && break; sleep 0.1; done
  # Otherwise the test would find mistakes in itself.
  ts debug derp 7 >derp.log 2>&1 || true
  grep -q 'Successfully established a DERP connection' derp.log || { echo "The official client does not reach its relay" >&2; exit 1; }
fi
# So that the page's own server, without a port, works.
ts serve --bg --tcp 22 "tcp://127.0.0.1:$ssh" >serve.log 2>&1
for n in $(seq $fakes); do
  id="$(printf 'hskey-authreq-%024d' "$n")"
  { hs debug create-node --name "fake$n" --user test --key "$id" && hs auth register --auth-id "$id" --user test; } >>fake.log 2>&1
done
peer_ip="$(ts ip -4)"
# Without the history and the keys of whoever runs this: PageUp and Enter would run a command of theirs.
"$REX" -S "unix://$TMP/rex.sock" --autostart=false new test --json -- /usr/bin/env ENV="$TMP/shell" HISTFILE=/dev/null INPUTRC=/dev/null /bin/sh -i >new.json

now() { python3 -I -c 'import time; print(int(time.time() * 1000))'; }
result=0
ok() { printf 'ok   %s: %s\n' "$SCENARIO" "$*"; }
bad() { printf 'BAD  %s: %s\n' "$SCENARIO" "$*"; result=1; }

# The emulator reads its script from a pipe, so what it does can depend on what happens.
start() { # CARD
  rm -f "$TMP/keys"; mkfifo "$TMP/keys"
  started=$(now)
  background env ${FAR_NETWORK:+LD_PRELOAD="$TMP/names.so"} "$SIM" --headless --protection --board pico2_w --flash none --card "$1" --console --script "$TMP/keys" -t 900 fw.elf >>sim.log 2>&1
  sim_pid=$!
  exec 3>"$TMP/keys"
  # What is in SRAM when nothing has run yet.
  say "debug dump stack0.txt 0x20000000 $((16#$(llvm-nm fw.elf | awk '$3 == "_stack_start" { print $1 }') - 0x20000000))" \
    "debug on stack-overflow 0x20082000 core 1 log"
  [[ -z "${FIRMWARE:-}" ]] || return 0
  rm -f events-*.txt
  python3 -I "$ROOT_DIR/scripts/speed.py" stops fw.elf >&3
  # The emulator only remembers the last 10 seconds.
  background bash -c 'for ((n = 1000; ; n++)); do echo "debug events events-$n.txt"; sleep 2; done' >&3
  events_pid=$!
}
say() { printf '%s\n' "$@" >&3; }
stop() {
  if [[ -z "${FIRMWARE:-}" ]]; then
    kill "$events_pid" 2>/dev/null || true; wait "$events_pid" 2>/dev/null || true
    say "debug events events-last.txt"
  fi
  say quit; exec 3>&-; wait "$sim_pid" 2>/dev/null || true
  [[ -z "${FIRMWARE:-}" ]] || return 0
  if python3 -I "$ROOT_DIR/scripts/speed.py" check --still "$still" events-*.txt; then rm events-*.txt; else result=1; fi
}
key() { for k; do say "key $k" "wait 60"; done; }
shot() { # NAME
  rm -f "$1.png"; say "screenshot $1.png" "screenshot $1.done.png"
  # What was said before may take a while, such as `flood`.
  for _ in $(seq 400); do [[ -s "$1.done.png" ]] && break; sleep 0.05; done
  rm -f "$1.done.png"
}
settled() { # NAME SECONDS: a screenshot, once nothing has changed for three seconds, as the emulator may be slow
  local at same=0
  at=$(now)
  shot "$1"
  while (($(now) - at < $2 * 1000)); do
    cp "$1.png" "$TMP/before.png"; sleep 1; shot "$1"
    if ! cmp -s "$1.png" "$TMP/before.png"; then same=0; elif ((++same == 3)); then return; fi
  done
  bad "$1: the screen still changes after $2 s"
}
same() { # NAME OTHER SECONDS: a screenshot, once it is the same as the other one
  local at
  at=$(now)
  while shot "$1"; ! cmp -s "$1.png" "$2.png"; do
    if (($(now) - at > $3 * 1000)); then bad "$1: not the same as $2 after $3 s"; return; fi
    sleep 0.3
  done
  ok "$1: the same as $2 after $(($(now) - at)) ms"
}
# Whether what is typed on the PicoCalc gets to the shell, and how long that takes.
typing() { # WHAT SECONDS
  local before at
  before=$(wc -l <typed) at=$(now)
  say 'type T\n'
  while [[ $(wc -l <typed) == "$before" ]]; do
    if (($(now) - at > $2 * 1000)); then bad "$1: nothing after $2 s"; shot "${1// /-}"; return; fi
    sleep 0.02
  done
  ok "$1: $(($(now) - at)) ms"
}
logins() { grep -c 'Accepted publickey' sshd.log || true; }
streams() { grep -c 'netapi_method=data.connect' rex.log || true; } # how many terminals were opened
connected() { # WHAT LOGINS SECONDS
  while (($(logins) < $2)); do
    if (($(now) - started > $3 * 1000)); then bad "$1: no login after $3 s"; shot "${1// /-}"; return; fi
    sleep 0.05
  done
  ok "$1: login after $(($(now) - started)) ms"
}
link=""
login_link() { # reads the QR code from the screen
  for _ in $(seq 150); do
    shot qr
    link="$(zbarimg -q --raw qr.png 2>/dev/null || true)"
    [[ -n "$link" ]] && { ok "QR code: $link"; return; }
    sleep 0.2
  done
  bad "no QR code"; link=none
}
approve() { hs auth register --auth-id "${link##*/}" --user test >>approve.log 2>&1 || bad "cannot approve"; }
memory() { # WHAT: prints how much of the stacks was in use at most so far
  local size core1
  [[ -z "${FIRMWARE:-}" ]] || return 0
  size=$((16#$(llvm-nm fw.elf | awk '$3 == "_stack_start" { print $1 }') - 0x20000000))
  say "debug halt" "debug dump stack.txt 0x20000000 $size" "debug stops" "debug run" "debug dump done.txt 0x20000000 16"
  for _ in $(seq 60); do [[ -s done.txt ]] && break; sleep 0.1; done
  python3 -I "$HERE/memory.py" "$1" stack0.txt stack.txt
  # From 0x20082000 down.
  core1="$(grep -oE 'core 1 has been [0-9]+' sim.log | tail -1)" core1="${core1##* }"
  if ((${core1:-0} > 10240)); then bad "$1: Core 1 used $core1 bytes of stack, but has 10240"
  else echo "     $1: stack of Core 1 at most ${core1:-0} of 10240 bytes"; fi
  rm -f done.txt
}
card() { # SERVERS TAILSCALE
  cp "$TMP/user" files/PICOTERM/SSH.KEY
  echo '{"wifi_ssid":"PicoCalc-Sim","wifi_pass":"picocalc","servers":['"$1"'],"active_server":0,"tailscale":'"$2"'}' >files/PICOTERM/CONFIG.JSN
  "$MKCARD" sd.img -s 64 files >/dev/null
  rm files/PICOTERM/SSH.KEY
}
# With the key that the device would ask about.
host_key="$(ssh-keygen -lf "$TMP/host.pub" | cut -d' ' -f2)"
server() { echo '{"alias":"T'"$1"'","host":"'"$2"'","user":"'"$(id -un)"'","host_key":"'"$host_key"'"}'; }
# From the list. In the settings, Keys and Update are below Tailscale.
tailscale_page() { say 'type s' 'wait 300'; key end up up enter; say 'wait 500'; }
# From the first start, which asks for a server.
open_page() { sleep 9; shot form; key esc; sleep 0.5; tailscale_page; sleep 0.5; shot page; }

source "$HERE/scenarios.sh"
exit $result
