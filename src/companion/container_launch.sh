# Runs on the provider. The container never sees the provider path, and SSH
# carries only the bounded response. Reopening the file lets us retry after
# a failed write or a noexec mount without retaining any container scratch.
source=$1
shift
[ ! -L "$source" ] && [ -f "$source" ] || exit 35

# The async invocation lets the launcher forward cancellation to Podman.
child=
stop() {
    [ -z "$child" ] || kill -TERM "$child" 2>/dev/null
    exit "$1"
}
trap 'stop 129' HUP
trap 'stop 130' INT
trap 'stop 143' TERM

for candidate in state runtime envtmp tmp shm vartmp; do
    "$@" "$candidate" <"$source" &
    child=$!
    wait "$child"
    status=$?
    child=
    case $status in
        0) exit 0 ;;
        30|31|32|33) ;;
        *) exit "$status" ;;
    esac
done
exit 36
