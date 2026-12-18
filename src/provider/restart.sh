# Append optional checks after readiness and host facts. The bounded probe
# can cut this tail without turning a slow or oversized unit into a failure.
sshpod_systemctl() {
    SYSTEMD_COLORS=0 SYSTEMD_PAGER=cat systemctl "$@"
}
sshpod_restart() {
    sshpod_restart_podman=$1
    sshpod_uid=$(id -u 2>/dev/null) || return
    case "$sshpod_uid" in
        0) set --; printf 'restart-system\n' ;;
        '' | *[!0-9]*) return ;;
        *) set -- --user; printf 'restart-user\n' ;;
    esac
    sshpod_state=$(sshpod_systemctl "$@" is-enabled podman-restart.service 2>/dev/null)
    case "$?:$sshpod_state" in
        0:enabled) printf 'restart-enabled\n' ;;
        *:enabled | *:) ;;
        *) printf 'restart-disabled\n' ;;
    esac

    # The client keeps this raw tail out of all other token and fact parsers.
    sshpod_executable=$(command -v -- "$sshpod_restart_podman" 2>/dev/null) || sshpod_executable=
    case "$sshpod_executable" in
        *[!a-zA-Z0-9/._-]* | */) sshpod_executable= ;;
        /*) ;;
        *) sshpod_executable= ;;
    esac
    # The unit may name the same file through another path, as /usr/bin and
    # /bin do on a merged-usr host. Offer the resolved path as a second name.
    if [ -n "$sshpod_executable" ]; then
        sshpod_resolved=$(readlink -f -- "$sshpod_executable" 2>/dev/null) || sshpod_resolved=
        case "$sshpod_resolved" in
            "$sshpod_executable" | *[!a-zA-Z0-9/._-]* | */) ;;
            /*) sshpod_executable="$sshpod_executable $sshpod_resolved" ;;
        esac
    fi
    printf 'sshpod-restart:unit\n%s\n%s\n' "$sshpod_executable" "$sshpod_version"
    if sshpod_systemctl "$@" cat podman-restart.service 2>/dev/null; then
        printf '\nsshpod-restart:unit-complete\n'
    else
        printf '\nsshpod-restart:unit-unreadable\n'
    fi
}
