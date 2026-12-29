#!/usr/bin/env bash
# Runs the web page in Chromium against Headscale and an official Tailscale client with an SSH
# server, and a Rex server and a herdr-core of their own behind it, all on this computer. Takes about a minute.
# Its scenarios, in browser.mjs, run at the same time.
# FIRMWARE=UF2: another firmware than the last pico-term.uf2.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$HERE/../.." && pwd)"
if [[ -z "${WEB_TEST_TOOLS:-}" ]]; then
  export WEB_TEST_TOOLS=1
  exec nix shell --inputs-from "$ROOT_DIR" nixpkgs#headscale nixpkgs#tailscale nixpkgs#openssl nixpkgs#openssh \
    nixpkgs#python3 nixpkgs#nodejs nixpkgs#chromium --command "$0" "$@"
fi
REX="$(command -v rex)" || { echo "This needs the rex command" >&2; exit 1; }
HC="$(command -v hc)" || { echo "This needs the hc command" >&2; exit 1; }
unset REX_BLOCK REX_SERVER REX_SESSION
FIRMWARE="$(realpath "${FIRMWARE:-$ROOT_DIR/pico-term.uf2}")"

DIR="$ROOT_DIR/poc/web"
rm -rf "$DIR"
mkdir -p "$DIR"
cd "$DIR"
# Its name claims the ports, as in ../test-tailscale/run.sh.
until base=$((20000 + RANDOM % 798 * 16)) TMP="/tmp/pico-web.$base"; mkdir -m 700 "$TMP" 2>/dev/null; do sleep 0.1; done
pids=()
cleanup() {
  [[ ! -d "$TMP/run" ]] || hc server stop >/dev/null 2>&1 || true
  kill "${pids[@]}" 2>/dev/null || true
  wait 2>/dev/null || true
  rm -rf "$TMP" 2>/dev/null || { sleep 1; rm -rf "$TMP"; }
}
trap cleanup EXIT
background() { "$@" & pids+=($!); }
wait_for() { for _ in $(seq 100); do [[ -S "$1" ]] && return; sleep 0.1; done; echo "No $1" >&2; exit 1; }
control=$base http=$((base + 1)) stun=$((base + 2)) ssh=$((base + 3)) page=$((base + 4)) offline=$((base + 5))

# The page, with the address of this Headscale in place of Tailscale's.
# shellcheck disable=SC2016
nix build --impure --no-link --print-out-paths --expr '
  let web = (builtins.getFlake "git+file://'"$ROOT_DIR"'").packages.${builtins.currentSystem}.web;
  in [ web (web.tailnet.override { CONTROL_HOST = "localhost:00000"; }) ]' >paths 2>build.log || { tail -40 build.log; exit 1; }
{ read -r web; read -r tailnet; } <paths
# Nix gives them in any order.
[[ -d "$web/tailnet" ]] || { other="$web"; web="$tailnet"; tailnet="$other"; }
cp -rL --no-preserve=mode "$web" site
cp -L --no-preserve=mode "$tailnet"/* site/tailnet/
gzip -1c "$FIRMWARE" >site/firmware.uf2.gz
mkdir site/dictionaries
gzip -1c "$ROOT_DIR/crates/pico-term-core/assets/selftest/PINYIN.DIC" >site/dictionaries/PINYIN.DIC.gz
python3 -I - site/tailnet/tailfeather_web_bg.wasm "$control" <<'PY'
import sys
data = open(sys.argv[1], "rb").read()
old = b"localhost:00000"
if old not in data:
    sys.exit("The page does not have the address of the server")
open(sys.argv[1], "wb").write(data.replace(old, b"localhost:%05d" % int(sys.argv[2])))
PY
background python3 -I -m http.server -b 127.0.0.1 -d site "$page" >site.log 2>&1

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout key.pem -out cert.pem -days 2 \
  -subj /CN=localhost -addext subjectAltName=DNS:localhost 2>/dev/null
cat >config.yaml <<Y
server_url: https://localhost:$control
listen_addr: 127.0.0.1:$http
metrics_listen_addr: 127.0.0.1:0
grpc_listen_addr: 127.0.0.1:0
noise: {private_key_path: $DIR/noise.key}
prefixes: {v4: 100.64.0.0/10, v6: "fd7a:115c:a1e0::/48"}
derp: {server: {enabled: true, region_id: 999, region_code: near, region_name: near, verify_clients: false, stun_listen_addr: "127.0.0.1:$stun", private_key_path: $DIR/derp.key, automatically_add_embedded_derp_region: false}, urls: [], paths: [$DIR/derp.yaml], auto_update_enabled: false}
database: {type: sqlite, sqlite: {path: $DIR/db.sqlite}}
policy: {mode: database}
disable_check_updates: true
dns: {magic_dns: false, base_domain: tailnet.invalid, override_local_dns: false}
unix_socket: $TMP/hs.sock
log: {level: info}
Y
echo "regions: {999: {regionid: 999, regioncode: near, regionname: near, nodes: [{name: 999a, regionid: 999, hostname: localhost, ipv4: 127.0.0.1, stunport: $stun, stunonly: false, derpport: $control, insecurefortests: true}]}}" >derp.yaml
hs() { headscale -c config.yaml "$@"; }
background headscale serve -c config.yaml >headscale.log 2>&1
background python3 -I "$HERE/proxy.py" cert.pem key.pem "$control" "$http" >proxy.log 2>&1

touch "$TMP/empty.lua"
background "$REX" server run --listen "unix://$TMP/rex.sock" --state-dir "$TMP/rex" --restore=false --config "$TMP/empty.lua" >rex.log 2>&1
for name in host user; do ssh-keygen -q -t ed25519 -N '' -C test -f "$TMP/$name"; done
# On the SD card from the start, as a user's own sshd cannot check passwords.
python3 -I - site/main.js "$TMP/user" <<'PY'
import json, sys
page, old = open(sys.argv[1]).read(), "let files = {},"
if page.count(old) != 1:
    sys.exit("main.js has no place for the key")
key = json.dumps(open(sys.argv[2]).read())
open(sys.argv[1], "w").write(page.replace(old, 'let files = { "SSH.KEY": new TextEncoder().encode(%s) },' % key))
PY
# A herdr-core of its own, too: with this environment it does not find that of whoever runs this.
mkdir -m 700 "$TMP/run" "$TMP/home"
hc() { env -i PATH="$PATH" HOME="$TMP/home" XDG_RUNTIME_DIR="$TMP/run" HC_SESSION=test SHELL=/bin/sh PS1='$ ' "$HC" "$@"; }
cat >"$TMP/dial" <<S
#!/bin/sh
case "\$SSH_ORIGINAL_COMMAND" in
  *"hc connect"*) echo herdr-core >>"$TMP/logins"; exec env -i PATH="$PATH" HOME="$TMP/home" XDG_RUNTIME_DIR="$TMP/run" HC_SESSION=test "$HC" connect 2>/dev/null ;;
  *) echo rex >>"$TMP/logins"; REX_SERVER="unix://$TMP/rex.sock" exec "$REX" __internal dial-stdio 2>/dev/null ;;
esac
S
chmod 700 "$TMP/dial"
echo "restrict,command=\"$TMP/dial\" $(cat "$TMP/user.pub")" >"$TMP/authorized"
printf '%s\n' "Port $ssh" "ListenAddress 127.0.0.1" "HostKey $TMP/host" "AuthorizedKeysFile $TMP/authorized" "StrictModes no" \
  "PasswordAuthentication no" "KbdInteractiveAuthentication no" "PidFile none" >"$TMP/sshd.conf"
background "$(command -v sshd)" -D -e -f "$TMP/sshd.conf" >sshd.log 2>&1

wait_for "$TMP/hs.sock"
hs users create test >/dev/null 2>&1
background tailscaled --tun=userspace-networking --state="$TMP/state" --statedir="$TMP" --socket="$TMP/ts.sock" --port=0 --no-logs-no-support >peer.log 2>&1
wait_for "$TMP/ts.sock"
ts() { tailscale --socket="$TMP/ts.sock" "$@"; }
timeout 20 tailscale --socket="$TMP/ts.sock" up --login-server="http://127.0.0.1:$http" --hostname=server \
  --authkey="$(hs preauthkeys create --user 1 --expiration 20m 2>/dev/null | tail -1)" >up.log 2>&1
ts serve --bg --tcp 22 "tcp://127.0.0.1:$ssh" >serve.log 2>&1
wait_for "$TMP/rex.sock"
"$REX" -S "unix://$TMP/rex.sock" --autostart=false new test --json -- /usr/bin/env ENV= HISTFILE=/dev/null INPUTRC=/dev/null PS1='$ ' /bin/sh -i >new.json

(cd "$TMP/home" && hc run --bg /bin/sh) >hc.json
export TMP OFFLINE_PORT="$offline" PAGE="http://127.0.0.1:$page/" CONFIG="$DIR/config.yaml" OUT="$DIR"
touch "$TMP/logins"
result=0 runs=()
for scenario in loading typed dictionary offline rex herdr-core; do
  timeout 100 node "$HERE/browser.mjs" "$scenario" >"test-$scenario.log" 2>&1 & runs+=($!)
done
for run in "${runs[@]}"; do wait "$run" || result=1; done
cat test-{loading,typed,dictionary,offline,rex,herdr-core}.log
exit $result
