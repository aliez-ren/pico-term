# A shell on hvc$1, as the leader of a session of its own. It starts with program $4, if any.
exec </dev/hvc$1 >/dev/hvc$1 2>&1
stty sane iutf8 cols "$2" rows "$3"
echo $$ >/run/shell$1
export HOME=/root USER=root SHELL=/bin/bash PATH=/bin TERM=xterm-256color COLORTERM=truecolor \
  LANG=C.UTF-8 TERMINFO=/etc/terminfo PAGER=less EDITOR=vim \
  SEEN=/run/seen$1 START=$4
cd
welcome
exec bash
