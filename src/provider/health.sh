# Print only check identifiers. The configured Podman executable is one argument.
printf 'connected\n'
available() {
    command -v "$1" >/dev/null 2>&1
}
# The exit status travels separately on descriptor 3, which the command
# doesn't inherit. The trailing x preserves newlines in the substitution.
# Replace NUL bytes before the shell drops them so the decoder rejects them.
sshpod_capture_output() {
    sshpod_limit=$1
    shift
    {
        sshpod_command_status=$({ { "$@" 2>/dev/null 3>&- 4>&-
            printf '%s' "$?" >&3; } | head -c "$sshpod_limit" 2>/dev/null 3>&- |
            tr '\000' '\001' 2>/dev/null >&4 3>&-; } 3>&1)
    } 4>&1
    printf x
    return "${sshpod_command_status:-1}"
}
sshpod_check_version() {
    if [ "$2" != restart ]; then
        "$1" --version >/dev/null 2>&1
        return
    fi
    if ! sshpod_release=$(sshpod_capture_output 128 "$1" --version); then
        # A verbose command can get SIGPIPE at the cap. Keep the original
        # readiness check available even if collecting its version fails.
        "$1" --version >/dev/null 2>&1
        return
    fi
    sshpod_release=${sshpod_release%x}
    [ "${#sshpod_release}" -lt 128 ] || return 0
    sshpod_release=${sshpod_release%'
'}
    # Only a single printable version line can precede the raw unit data.
    case "$sshpod_release" in
        *[!a-zA-Z0-9.+~\ -]*) ;;
        *) sshpod_version=$sshpod_release ;;
    esac
    return 0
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
# Checkout purge also resolves python3 with command -v in the provider shell.
if available python3; then printf 'python3\n'; else printf 'python3-failed\n'; fi
sshpod_runtime=unknown
sshpod_version=
if sshpod_check_version "$1" "${7:-}"; then
    printf 'podman\n'
    printf 'runtime-started\n'
    # One info checks the engine and projects its runtime facts. Discard a
    # projection at the limit because it might have been cut mid-value.
    sshpod_capture=$(sshpod_capture_output 2048 "$1" info --format "$6")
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
