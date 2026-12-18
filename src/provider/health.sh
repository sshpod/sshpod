# Print only check identifiers. The configured Podman executable is one argument.
printf 'connected\n'
available() {
    command -v "$1" >/dev/null 2>&1
}
# Runtime facts are printed after the capacity facts: each is one framed line
# whose prefix no readiness token or fact line shares, and the bounded payload
# keeps the whole probe under its output limit. The enforcement file is read
# directly, never through the configured executable, whenever a projection was
# captured; its value is used only for a local engine with SELinux enabled.
sshpod_runtime_facts() {
    sshpod_enforce=unknown
    if [ "$sshpod_runtime" != unknown ]; then
        case $(head -c 8 /sys/fs/selinux/enforce 2>/dev/null) in
            0) sshpod_enforce=0 ;;
            1) sshpod_enforce=1 ;;
        esac
    fi
    printf 'sshpod-runtime:selinux-enforce=%s\n' "$sshpod_enforce"
    printf 'sshpod-runtime:info=%s\n' "$sshpod_runtime"
}
if [ "$2" = ssh ]; then
    if available loginctl && uid=$(id -u) && [ "$uid" != 0 ]; then
        case "$(loginctl show-user "$uid" --property=Linger --value 2>/dev/null)" in
            yes) printf 'linger\n' ;;
            no) printf 'linger-disabled\n' ;;
        esac
    fi
    if realpath -m -- / >/dev/null 2>&1; then printf 'realpath\n'; else printf 'realpath-failed\n'; fi
fi
if [ "${7:-}" = restart ]; then
    if [ "$(id -u)" = 0 ]; then
        restart_state=$(systemctl is-enabled podman-restart.service 2>/dev/null)
    else
        restart_state=$(systemctl --user is-enabled podman-restart.service 2>/dev/null)
    fi
    case "$restart_state" in
        enabled) printf 'restart-enabled\n' ;;
        '') printf 'restart-unavailable\n' ;;
        *) printf 'restart-disabled\n' ;;
    esac
fi
for tool in git flock mktemp; do
    if available "$tool"; then printf '%s\n' "$tool"; else printf '%s-failed\n' "$tool"; fi
done
help=$(mv --help 2>&1)
if printf '%s\n' "$help" | grep -Eq '^[[:space:]]*-n([ ,[:space:]]|$)' &&
   printf '%s\n' "$help" | grep -Eq '^[[:space:]]*-T([ ,[:space:]]|$)'; then
    printf 'mv\n'
else
    printf 'mv-failed\n'
fi
if available devcontainer; then printf 'devcontainer\n'; else printf 'devcontainer-failed\n'; fi
sshpod_runtime=unknown
if "$1" --version >/dev/null 2>&1; then
    printf 'podman\n'
    printf 'runtime-started\n'
    # One `info` both checks the engine and projects its runtime facts ($6).
    # Its exit status never shares a stream with engine bytes: it travels on
    # descriptor 3, which the engine does not inherit, and leaves as this
    # substitution's own status once `head` has finished. The trailing x
    # keeps trailing newlines countable, and a capture that reaches the 2 KiB
    # cut may have lost bytes, so it is unknown. Shells drop NUL bytes from a
    # substitution, so each NUL becomes \001 first: it still counts towards
    # the cut, and the decoder rejects it as malformed JSON.
    sshpod_capture=$(
        {
            sshpod_info_status=$({ { "$1" info --format "$6" 2>/dev/null 3>&- 4>&-
                printf '%s' "$?" >&3; } | head -c 2048 2>/dev/null 3>&- |
                tr '\000' '\001' 2>/dev/null >&4 3>&-; } 3>&1)
        } 4>&1
        printf x
        exit "${sshpod_info_status:-1}"
    )
    sshpod_info_status=$?
    sshpod_info=${sshpod_capture%x}
    sshpod_size=$(printf '%s' "$sshpod_info" | wc -c)
    if [ "$sshpod_info_status" = 0 ] && [ "$sshpod_size" -lt 2048 ] 2>/dev/null; then
        printf 'runtime\n'
        sshpod_info=${sshpod_info%'
'}
        case $sshpod_info in
            '' | *'
'*) ;;
            *) sshpod_runtime=$sshpod_info ;;
        esac
    # A failed or cut projection says nothing about readiness; ask plainly.
    elif "$1" info >/dev/null 2>&1; then printf 'runtime\n'; else printf 'runtime-failed\n'; fi
    if [ "${3-}" = compose ]; then
        printf 'compose-started\n'
        if "$1" compose version >/dev/null 2>&1; then printf 'compose\n'; else printf 'compose-failed\n'; fi
    fi
fi
