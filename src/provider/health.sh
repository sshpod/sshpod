# Print only check identifiers. The configured Podman executable is one argument.
printf 'connected\n'
available() {
    command -v "$1" >/dev/null 2>&1
}
if [ "$2" = ssh ]; then
    if available loginctl && uid=$(id -u) && [ "$uid" != 0 ]; then
        case "$(loginctl show-user "$uid" --property=Linger --value 2>/dev/null)" in
            yes) printf 'linger\n' ;;
            no) printf 'linger-disabled\n' ;;
        esac
    fi
    for tool in git flock mktemp; do
        if available "$tool"; then printf '%s\n' "$tool"; else printf '%s-failed\n' "$tool"; fi
    done
    if realpath -m -- / >/dev/null 2>&1; then printf 'realpath\n'; else printf 'realpath-failed\n'; fi
    help=$(mv --help 2>&1)
    if printf '%s\n' "$help" | grep -Eq '^[[:space:]]*-n([ ,[:space:]]|$)' &&
       printf '%s\n' "$help" | grep -Eq '^[[:space:]]*-T([ ,[:space:]]|$)'; then
        printf 'mv\n'
    else
        printf 'mv-failed\n'
    fi
fi
if available devcontainer; then printf 'devcontainer\n'; else printf 'devcontainer-failed\n'; fi
if "$1" --version >/dev/null 2>&1; then
    printf 'podman\n'
    printf 'runtime-started\n'
    if "$1" info >/dev/null 2>&1; then printf 'runtime\n'; else printf 'runtime-failed\n'; fi
    if [ "${3-}" = compose ]; then
        printf 'compose-started\n'
        if "$1" compose version >/dev/null 2>&1; then printf 'compose\n'; else printf 'compose-failed\n'; fi
    fi
fi
