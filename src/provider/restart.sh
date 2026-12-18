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
    printf 'sshpod-restart:unit\n'
    if sshpod_systemctl "$@" cat podman-restart.service 2>/dev/null; then
        printf '\nsshpod-restart:unit-complete\n'
    else
        printf '\nsshpod-restart:version\n'
        if "$sshpod_restart_podman" --version 2>/dev/null; then
            printf '\nsshpod-restart:version-complete\n'
        fi
    fi
}
