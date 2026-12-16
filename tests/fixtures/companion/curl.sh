#!/bin/sh
[ "$1" = -q ] && [ "$2" = -fsSL ] && [ "$3" = --globoff ] &&
    [ "$4" = --proto ] && [ "$5" = '=https' ] &&
    [ "$6" = --proto-redir ] && [ "$7" = '=https' ] &&
    [ "$8" = --tlsv1.2 ] && [ "$9" = --connect-timeout ] || exit 1
shift 9
[ "$1" = 15 ] && [ "$2" = --max-time ] && [ "$3" = 120 ] &&
    [ "$4" = --max-filesize ] && [ "$6" = -- ] && [ "$#" = 7 ] || exit 1
case $7 in
    https://mirror.test/releases/0.1.2/*|https://github.com/sshpod/agent/releases/download/0.1.2/*) ;;
    *) exit 1 ;;
esac
printf '%s\n' "$7" >>"$FIXTURE/downloads"
case ${7##*/} in
    SHA256SUMS) [ "$5" = 65536 ] || exit 1 ;;
    fixture.tar.gz) [ "$5" = 16777216 ] || exit 1 ;;
    *) exit 1 ;;
esac
if [ -f "$FIXTURE/oversized" ]; then
    exec /usr/bin/head -c "$(($5 + 1))" /dev/zero
fi
exec cat "$FIXTURE/assets/${7##*/}"
