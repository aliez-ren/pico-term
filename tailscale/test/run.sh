#!/usr/bin/env bash
# Runs the firmware in the emulator against Headscale, a second relay region and an official
# Tailscale client, all on this computer: run.sh SCENARIO...
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$HERE/../.." && pwd)"

usage() {
  cat <<USAGE
Usage: $0 SCENARIO...

Log in with the QR code (tslogin):
  login           approve, connect to a peer, start again without a login
  full            more devices than the table holds; then the server forgets this one
  late            approve after 190 seconds, with the server gone for a while
  damaged         either or both files with the identity are broken

Load data from a peer (tsprobe), directly or, with -relay, never directly:
  restart[-relay]    the peer restarts
  elsewhere[-relay]  the peer's home relay is not ours
  idle[-relay]       a relay that is not used gives its memory back
  idle-restart       the peer restarts while nothing is sent for 250 seconds

Everything ends up in poc/tailscale/SCENARIO. Compare the output by eye: SYNC, GET and
PROBE lines tell how it went.
USAGE
}
[[ $# -gt 0 && "$1" != -* ]] || { usage; exit; }

if [[ -z "${TAILSCALE_TEST_TOOLS:-}" ]]; then
  export TAILSCALE_TEST_TOOLS=1
  exec nix shell --inputs-from "$ROOT_DIR" nixpkgs#headscale nixpkgs#tailscale nixpkgs#openssl nixpkgs#mtools nixpkgs#python3 \
    --command "$0" "$@"
fi
if [[ $# -gt 1 ]]; then
  for scenario; do "$0" "$scenario"; done
  exit
fi

SCENARIO="$1"
DIR="$ROOT_DIR/poc/tailscale/$SCENARIO"
BIN=tsprobe
export RELAY="" IDLE=12
force=999 restart="" seconds=52 fakes=0 think=6
case "$SCENARIO" in
  login) BIN=tslogin fakes=12 ;;
  full) BIN=tslogin fakes=12 ;;
  late) BIN=tslogin think=190 ;;
  damaged) BIN=tslogin ;;
  restart) restart=20 IDLE=16 ;;
  restart-relay) restart=22 IDLE=16 RELAY=1 ;;
  # Without direct paths the firmware does not measure, and takes the first region.
  elsewhere) force=998 ;;
  elsewhere-relay) RELAY=1 ;;
  idle) force=998 IDLE=185 seconds=235 ;;
  idle-relay) RELAY=1 IDLE=290 seconds=360 ;;
  idle-restart) restart=60 IDLE=250 seconds=320 ;;
  *) echo "Unknown scenario '$SCENARIO'" >&2; usage >&2; exit 1 ;;
esac
# An unset variable is not the same as an empty one to the firmware's build.
[[ -n "$RELAY" ]] || unset RELAY

if [[ -n "${PICOCALC_SIM_BUILD:-}" ]]; then
  EMULATOR="$PICOCALC_SIM_BUILD/picocalc-sim"
  MKCARD="$PICOCALC_SIM_BUILD/tools/mkcard/picocalc-sim-mkcard"
else
  sim_package="$(nix build "$ROOT_DIR#picocalc-sim" --no-link --print-out-paths)"
  EMULATOR="$sim_package/bin/picocalc-sim"
  MKCARD="$sim_package/bin/picocalc-sim-mkcard"
fi

rm -rf "$DIR"
mkdir -p "$DIR/elsewhere"
cd "$DIR"
# Sockets need a short path.
SOCKETS="$(mktemp -d /tmp/pico-ts.XXXX)"
pids=()
cleanup() {
  kill "${pids[@]}" 2>/dev/null || true
  wait 2>/dev/null || true
  rm -rf "$SOCKETS"
}
trap cleanup EXIT
background() { "$@" & pids+=($!); }
wait_for() { for _ in $(seq 100); do [[ -S "$1" ]] && return; sleep 0.1; done; echo "No $1" >&2; exit 1; }

base=$((20000 + RANDOM % 4000 * 8))
control=$base http=$((base + 1)) stun=$((base + 2)) http2=$((base + 4)) control2=$((base + 5)) stun2=$((base + 6)) slow_stun=$((base + 7))
export PORT=$((base + 3))

# A certificate authority for this run alone.
openssl ecparam -name secp384r1 -genkey -noout -out ca.key
openssl req -x509 -new -key ca.key -sha384 -days 30 -subj "/CN=pico-rex test CA" -out ca.pem 2>/dev/null
openssl x509 -in ca.pem -outform der -out ca.der
openssl ecparam -name prime256v1 -genkey -noout -out key.pem
openssl req -new -key key.pem -subj "/CN=localhost" -out leaf.csr
openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -sha384 -days 30 -out cert.pem 2>/dev/null \
  -extfile <(printf 'basicConstraints=critical,CA:FALSE\nsubjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n')

node() { # ID CODE STUN PORT
  echo "  $1: {regionid: $1, regioncode: $2, regionname: $2, nodes: [{name: ${1}a, regionid: $1, hostname: localhost, ipv4: 127.0.0.1, stunport: $3, stunonly: false, derpport: $4, insecurefortests: true}]}"
}
# 998 is the slower one, so everyone's home is 999 unless told otherwise.
{ echo "regions:"; node 999 near "$stun" "$control"; node 998 far "$slow_stun" "$control2"; } >derp.yaml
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
config "$DIR" 999 near "$control" "$http" "$stun" "$SOCKETS/hs.sock" >config.yaml
config "$DIR/elsewhere" 998 far "$control2" "$http2" "$stun2" "$SOCKETS/hs2.sock" >elsewhere/config.yaml

hs() { headscale -c config.yaml "$@"; }
ts() { tailscale --socket="$SOCKETS/ts.sock" "$@"; }
proxy() { background python3 -I "$HERE/proxy.py" cert.pem key.pem "$1" "$2" >>proxy.log 2>&1; }
peer() { background tailscaled --tun=userspace-networking --state="$SOCKETS/state" --statedir="$SOCKETS" --socket="$SOCKETS/ts.sock" --port=0 --no-logs-no-support >>peer.log 2>&1; peer_pid=$!; }
hskey() { hs preauthkeys create --user 1 --expiration 20m 2>/dev/null | tail -1; }

background headscale serve -c config.yaml >headscale.log 2>&1
background headscale serve -c elsewhere/config.yaml >elsewhere/headscale.log 2>&1
proxy "$control" "$http"; proxy_pid=$!
proxy "$control2" "$http2"
background python3 -I "$HERE/stun.py" "$slow_stun" 60 >stun.log 2>&1
if [[ $BIN == tslogin ]]; then
  background python3 -I "$HERE/greet.py" "$PORT" >server.log 2>&1
else
  background python3 -I "$HERE/bulk.py" "$PORT" 200000 >server.log 2>&1
fi
wait_for "$SOCKETS/hs.sock"
hs users create probe >/dev/null 2>&1
peer
wait_for "$SOCKETS/ts.sock"
timeout 20 tailscale --socket="$SOCKETS/ts.sock" up --login-server="http://127.0.0.1:$http" --authkey="$(hskey)" --hostname=official >up.log 2>&1
ts debug force-prefer-derp $force
ts debug restun
for n in $(seq $fakes); do
  id="$(printf 'hskey-authreq-%024d' "$n")"
  { hs debug create-node --name "fake$n" --user probe --key "$id" && hs auth register --auth-id "$id" --user probe; } >>fake.log 2>&1
done

export SIM=1 CONTROL="https://localhost:$control" CA_DER="$DIR/ca.der" SSH_PORT="$PORT"
PEER="$(ts ip -4)" AUTHKEY="$(hskey)" BIN=$BIN
export PEER AUTHKEY BIN
# One build at a time: they share a target folder.
until mkdir "$ROOT_DIR/tailscale/target/test.lock" 2>/dev/null; do mkdir -p "$ROOT_DIR/tailscale/target"; sleep 0.3; done
built=0
"$ROOT_DIR/tailscale/build.sh" fw.uf2 >build.log 2>&1 || built=$?
rmdir "$ROOT_DIR/tailscale/target/test.lock"
[[ $built == 0 ]] || { tail -40 build.log; exit 1; }

# sim LOG SECONDS CARD KEYS
sim() {
  printf '%b\nquit\n' "$4" >"$1.pcs"
  timeout $(($2 * 3 / 2 + 10)) "$EMULATOR" --headless --board pico2_w --flash none $3 --console --script "$1.pcs" -t $(($2 * 3 / 2)) fw.uf2 >"$1.log" 2>&1 || true
}
show() { echo "--- $SCENARIO: $1"; grep -aE '^\[[0-9]+\]|PANIC' "$2.log" || true; }

if [[ $BIN == tsprobe ]]; then
  sim probe "$seconds" --no-card "wait $((seconds * 1000))" & sim_pid=$!
  if [[ -n "$restart" ]]; then
    sleep "$restart"
    kill "$peer_pid"; wait "$peer_pid" 2>/dev/null || true
    sleep 2
    peer
  fi
  wait "$sim_pid"
  show probe probe
  exit
fi

mkdir -p files/PICO-REX
echo '{"wifi_ssid":"PicoCalc-Sim","wifi_pass":"picocalc"}' >files/PICO-REX/CONFIG.JSN
"$MKCARD" sd.img -s 64 files >/dev/null
card="--card sd.img"
approve() { # LOG
  local url=""
  for _ in $(seq 300); do
    url="$(grep -ao 'LOGIN https.*' "$1" 2>/dev/null | head -1 | tr -d '\r')" && break
    sleep 0.2
  done
  sleep $think
  hs auth register --auth-id "${url##*/}" --user probe >approve.log 2>&1
}
approve login.log & pids+=($!)
case "$SCENARIO" in
  login)
    sim login 75 "$card" 'wait 7000\nscreenshot qr.png\nwait 25000\nkey enter\nwait 6000\nscreenshot connected.png\nkey down\nwait 300\nkey enter\nwait 26000\nscreenshot offline.png'
    show login login
    sim again 30 "$card" 'wait 16000\nkey enter\nwait 4000\nscreenshot again.png'
    show "started again" again
    ;;
  full)
    sim login 50 "$card" 'wait 22000\nkey down\nkey down\nkey down\nkey down\nwait 300\nkey enter\nwait 23000\nscreenshot full.png'
    show "a device without a place in the table" login
    id="$(hs nodes list -o json | python3 -I -c 'import json, sys; print([n["id"] for n in json.load(sys.stdin) if n["name"] == "picocalc"][0])')"
    hs nodes delete -i "$id" --force >delete.log 2>&1
    sim deleted 20 "$card" 'wait 14000\nscreenshot deleted.png'
    show "deleted on the server" deleted
    ;;
  late)
    { sleep 45; kill "$proxy_pid"; sleep 6; exec python3 -I "$HERE/proxy.py" cert.pem key.pem "$control" "$http" >>proxy.log 2>&1; } & pids+=($!)
    sim login 216 "$card" 'wait 215000\nscreenshot late.png'
    show late login
    ;;
  damaged)
    sim login 26 "$card" 'wait 24000'
    show login login
    offset="$(python3 -I -c 'import struct; print(struct.unpack("<I", open("sd.img", "rb").read(512)[454:458])[0] * 512)')"
    head -c 700 /dev/zero >broken
    for slots in 0 1 "0 1"; do
      # The emulator's random numbers repeat: a new identity is the same as the old one.
      [[ "$slots" != "0 1" ]] || hs nodes delete -i 2 --force >delete.log 2>&1
      cp sd.img broken.img
      for slot in $slots; do mcopy -o -i "broken.img@@$offset" broken "::PICO-REX/TS$slot.KEY"; done
      sim "broken${slots// /}" 25 "--card broken.img" "wait 13000\nscreenshot broken${slots// /}.png\nkey enter\nwait 9000"
      show "broken: $slots" "broken${slots// /}"
    done
    ;;
esac
