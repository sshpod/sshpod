# The directory came from mktemp under a validated temporary base. Retire it
# before forwarding cancellation so a child that ignores TERM cannot keep
# the file around. Keep the original stdin for the asynchronous command.
set +x
dir=$1
shift
if [ "$#" -eq 0 ]; then
    exec rm -rf -- "$dir"
fi
exec 3<&0
child=
trap 'rm -rf -- "$dir"' 0
stop() {
    rm -rf -- "$dir"
    if [ -n "$child" ]; then
        kill -TERM "$child" 2>/dev/null
        # Reap cooperative children. A session that ignores TERM cannot
        # hold up the wrapper indefinitely.
        if kill -0 "$child" 2>/dev/null; then sleep 1; fi
        if ! kill -0 "$child" 2>/dev/null; then wait "$child" 2>/dev/null; fi
    fi
    exit "$1"
}
trap 'stop 129' HUP
trap 'stop 130' INT
trap 'stop 143' TERM
"$@" <&3 3<&- &
child=$!
wait "$child"
