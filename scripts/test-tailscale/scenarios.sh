# The scenarios of run.sh, which sources this.

five_servers() { # ADDRESS
  local list="" n
  for n in 0 1 2 3 4; do list="$list${list:+,}$(server "$n" "$1:$((ssh + n))")"; done
  echo "$list"
}
# COLORS: on both screens. With 9999 next to Tailscale and five servers, live output lacks the memory
# for some of the colors, and opening the pane takes 4 to 6 seconds.
use_shell() { # COLORS
  memory "with the servers"
  key enter; sleep 3
  typing "typing" 10
  say 'type flood 60\n' 'wait 3000'; shot dense
  memory "dense screen"
  say 'type flood 4000\n' 'wait 9000'; shot flood
  memory "much output"
  for n in 1 2 3; do key pageup; sleep 1; done; shot history
  key home; sleep 5; shot top
  memory "history"
  key esc; sleep 2
  typing "typing after the history" 10
  memory "history closed"
  # Like an editor over colored output. Opening it takes more than drawing it.
  say "type both $1\\n" 'wait 4000'; shot both
  key f1; sleep 2; key enter; sleep 4; shot both-opened
  memory "both screens"
  key enter; sleep 1
  typing "typing after both screens" 10
}
# Logs in on a card that has servers.
log_in() { # SERVERS
  card "$1" true
  start sd.img
  # The first server is waited for, but cannot be reached before the login.
  sleep 14
  shot start
  key down down down down down down down enter
  login_link
  approve
  sleep 8
  shot devices
  stop
}

case "$KIND" in
  login)
    card "" false
    start sd.img
    open_page
    key enter
    login_link
    memory "at the QR code"
    approve
    sleep 7
    shot devices
    memory "logged in"
    key down down down enter
    sleep 0.5
    say "type $(id -un)" 'wait 300' 'screenshot form.png'
    key enter down down enter
    connected "new server" 1 60
    sleep 3; shot tree
    key enter; sleep 3; shot shell
    typing "typing" 10
    memory "with one server"
    stop

    start sd.img
    connected "started again" 2 60
    sleep 3; key enter; sleep 3
    typing "typing after the start" 10
    # Refresh, then off and on again, from the server page over the tree.
    key esc f1; sleep 1; say 'type c' 'wait 500'; key down down down down down down down enter; sleep 1
    key down enter; sleep 9; shot refreshed
    key up enter; sleep 3; shot off
    memory "turned off"
    key enter; sleep 12; shot on
    stop
    ;;
  late)
    card "" false
    start sd.img
    open_page
    key enter
    login_link
    sleep 40
    kill "$proxy_pid"; sleep 6; proxy "$control" "$http"
    sleep 145
    approve
    sleep 10
    shot late
    stop
    [[ $(hs nodes list 2>/dev/null | grep -c picocalc) == 1 ]] && ok "approved after 190 s" || bad "it gave up"
    ;;
  damaged)
    log_in "$(five_servers "$peer_ip")"
    cp sd.img whole.img
    offset="$(python3 -I -c 'import struct; print(struct.unpack("<I", open("sd.img", "rb").read(512)[454:458])[0] * 512)')"
    head -c 700 /dev/zero >broken
    count=0
    for slots in 0 1 "0 1"; do
      cp whole.img sd.img
      for slot in $slots; do mcopy -o -i "sd.img@@$offset" broken "::PICO-REX/TS$slot.KEY"; done
      start sd.img
      if [[ "$slots" != "0 1" ]]; then
        connected "broken file $slots" $((count + 1)) 60
        sleep 3; count=$(logins)
      else
        sleep 16; shot damaged
        # The emulator's random numbers repeat: a new identity is the same as the old one.
        hs nodes list -o json | python3 -I -c 'import json, sys; [print(n["id"]) for n in json.load(sys.stdin) if n["name"] == "picocalc"]' |
          while read -r id; do hs nodes delete -i "$id" --force >>delete.log 2>&1; done
        key down down down down down down down enter down down enter enter
        login_link
        approve
        sleep 8; shot repaired
      fi
      stop
    done
    ;;
  forgotten)
    log_in "$(five_servers "$peer_ip")"
    hs nodes list -o json | python3 -I -c 'import json, sys; [print(n["id"]) for n in json.load(sys.stdin) if n["name"] == "picocalc"]' |
      while read -r id; do hs nodes delete -i "$id" --force >>delete.log 2>&1; done
    start sd.img
    sleep 20; shot forgotten
    key down down down down down down down enter; sleep 1; shot page
    stop
    ;;
  ws)
    log_in "$(server 0 "ws://$peer_ip:$rex_http")"
    start sd.img
    sleep 20; shot tree
    key enter; sleep 4
    typing "typing" 10
    say 'type flood 4000\n' 'wait 9000'; shot flood
    key pageup; sleep 1; key pageup; sleep 1; shot history; key esc; sleep 1
    typing "typing after the history" 10
    memory "ws://"
    stop
    ;;
  restart)
    log_in "$(five_servers "$peer_ip")"
    start sd.img
    connected "all servers" 5 90
    sleep 3; key enter; sleep 3
    typing "typing" 10
    kill "$peer_pid"; wait "$peer_pid" 2>/dev/null || true
    sleep 2; peer; wait_for "$TMP/ts.sock"; ts debug force-prefer-derp $force
    # The old connections die with it, and the firmware has to make new ones.
    before=$(logins) at=$(now)
    # It takes until the timeout to notice. Then the servers are there to connect again.
    while (($(logins) == before && $(now) - at < 90000)); do key enter; sleep 2; done
    (($(logins) > before)) && ok "SSH again $(($(now) - at)) ms after the restart" || bad "no SSH after the restart"
    sleep 5; shot after; key enter; sleep 4
    typing "typing after the restart" 10
    stop
    ;;
  elsewhere)
    log_in "$(five_servers "$peer_ip")"
    start sd.img
    connected "all servers" 5 90
    use_shell 32
    stop
    ;;
  idle)
    log_in "$(five_servers "$peer_ip")"
    start sd.img
    connected "all servers" 5 90
    sleep 3; key enter; sleep 3
    typing "typing" 10
    sleep 290
    [[ $(logins) == 5 ]] && ok "still the same connections" || bad "connected again meanwhile"
    typing "typing after 290 s" 10
    memory "idle"
    stop
    ;;
  wifi)
    card "$(five_servers 10.0.2.2)" false
    start sd.img
    connected "all servers" 5 60
    sleep 3; shot tree
    use_shell 9999
    stop
    ;;
  five)
    log_in "$(five_servers "$peer_ip")"
    start sd.img
    connected "first server" 1 60
    connected "all servers" 5 90
    sleep 3; shot tree
    use_shell 32
    stop
    ;;
esac
