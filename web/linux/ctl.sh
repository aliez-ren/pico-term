# Runs on ttyS0, where the page's server asks for shells on hvc0 to hvc7:
#   open N COLS ROWS [PROGRAM]   ->  @exit N   once the shell there has exited
#   close N            ends the shell
#   size N COLS ROWS
#   seen N 0|1         whether a client shows it, for programs that only draw
#   info N             ->  @info N PID COMMAND DIRECTORY
exec 2>/dev/null
stty -echo
# Without job control, what runs in the background ignores Ctrl+C, and so would the shells.
set -m

# The processes of session $1 other than its leader.
others() {
  for stat in /proc/[0-9]*/stat; do
    pid=${stat#/proc/}
    pid=${pid%/stat}
    set -- "$1" $(sed 's/^.*) //' "$stat")
    [ "$5" = "$1" ] && [ "$pid" != "$1" ] && echo "$pid"
  done
}

echo "@ready"
while read -r cmd n cols rows program; do
  case $cmd in
  open)
    (
      setsid sh /lib/session.sh "$n" "$cols" "$rows" "$program"
      kill -9 $(others "$(cat /run/shell$n)")
      echo "@exit $n"
    ) &
    ;;
  close) kill -9 "$(cat /run/shell$n)" ;;
  size) stty -F /dev/hvc$n cols "$cols" rows "$rows" ;;
  seen) if [ "$cols" = 1 ]; then : >/run/seen$n; else rm -f /run/seen$n; fi ;;
  info)
    pid=$(cat /run/shell$n)
    set -- $(sed 's/^.*) //' /proc/$pid/stat)
    fg=$6
    [ -d "/proc/$fg" ] || fg=$pid
    echo "@info $n $fg $(cat /proc/$fg/comm) $(readlink /proc/$fg/cwd)"
    ;;
  esac
done
