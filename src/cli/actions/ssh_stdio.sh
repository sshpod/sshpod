# The custom config is passed as argv across both the provider and shell boundaries.
fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

if [ -f /usr/sbin/sshd ] && [ -x /usr/sbin/sshd ]; then
    sshd=/usr/sbin/sshd
elif [ -f /sbin/sshd ] && [ -x /sbin/sshd ]; then
    sshd=/sbin/sshd
else
    sshd=$(command -v sshd) || sshd=
    [ -f "$sshd" ] && [ -x "$sshd" ] ||
        fail 'Install openssh-server in the workspace image to use OpenSSH --stdio'
    # OpenSSH may re-exec itself and requires an absolute argv[0].
    case $sshd in /*) ;; *) sshd="$PWD/$sshd" ;; esac
fi

if [ -n "$1" ]; then
    [ -f "$1" ] && [ -r "$1" ] || fail 'The --sshd-config file must be regular and readable'
    exec "$sshd" -i -f "$1"
fi

case ${HOME:-} in /*) ;; *) fail 'OpenSSH --stdio requires an absolute HOME inside the workspace' ;; esac
state_dir="${XDG_STATE_HOME:-$HOME/.local/state}/sshpod-sshd"
case $state_dir in /*) ;; *) fail 'OpenSSH --stdio requires an absolute XDG_STATE_HOME' ;; esac
case $state_dir in *[[:cntrl:]]*) fail 'OpenSSH --stdio state directory contains a control character' ;; esac
key="$state_dir/ssh_host_ed25519_key"

refuse_symlinks() {
    if [ -L "$state_dir" ] || [ -L "$key" ]; then
        fail 'OpenSSH --stdio refuses a symlink at its state directory or host key'
    fi
}

umask 077
refuse_symlinks
mkdir -p "$state_dir" || fail 'Cannot create the OpenSSH --stdio state directory'
refuse_symlinks
chmod 700 "$state_dir" || fail 'Cannot secure the OpenSSH --stdio state directory'
if [ ! -e "$key" ]; then
    command -v ssh-keygen >/dev/null 2>&1 ||
        fail 'Install ssh-keygen in the workspace image to generate an OpenSSH --stdio host key'
    tmp=$(mktemp -d "$state_dir/.hostkey.XXXXXXXX") || fail 'Cannot create a temporary host-key directory'
    trap 'rm -rf -- "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM
    ssh-keygen -q -t ed25519 -N "" -f "$tmp/key" </dev/null >&2 ||
        fail 'Cannot generate the OpenSSH --stdio host key'
    chmod 600 "$tmp/key" || fail 'Cannot secure the OpenSSH --stdio host key'
    refuse_symlinks
    # A hard link publishes a complete key and leaves any competing winner intact.
    # -T also prevents ln from following a directory at the destination.
    if ! ln -T "$tmp/key" "$key" 2>/dev/null && [ ! -f "$key" ]; then
        fail 'Cannot publish the OpenSSH --stdio host key'
    fi
    rm -rf -- "$tmp" || fail 'Cannot clean up the temporary host-key directory'
    trap - EXIT HUP INT TERM
fi
refuse_symlinks
[ -f "$key" ] && [ -r "$key" ] && [ -s "$key" ] ||
    fail 'The OpenSSH --stdio host key must be a non-empty, readable regular file'

# sshd parses -o values using sshd_config quoting after the shell has run.
case $key in
    *[[:space:]\"\'\\]*)
        escaped=$(printf '%s' "$key" | sed 's/["\\]/\\&/g') || fail 'Cannot quote the OpenSSH host-key path'
        key="\"$escaped\""
        ;;
esac
set_env=
append_env() {
    case $2 in
        ''|*[!A-Za-z0-9._:/@-]*) return 0 ;;
    esac
    set_env="${set_env:+$set_env }$1=$2"
}
append_env SSHPOD "${SSHPOD:-}"
append_env SSHPOD_WORKSPACE_ID "${SSHPOD_WORKSPACE_ID:-}"
append_env SSHPOD_WORKSPACE_UID "${SSHPOD_WORKSPACE_UID:-}"
append_env REMOTE_CONTAINERS "${REMOTE_CONTAINERS:-}"
if [ -n "${SSHPOD:-}" ]; then
    case ${PWD:-} in
        /*)
            # Omit paths with controls, double quotes, or backslashes so OpenSSH
            # 7.8..8.6 and 8.7+ parse SetEnv identically without rejecting sshd -i.
            case $PWD in
                *[[:cntrl:]\"\\]*) ;;
                *[[:space:]\'#\$%]*)
                    set_env="${set_env:+$set_env }\"SSHPOD_WORKSPACE_FOLDER=$PWD\""
                    ;;
                *)
                    set_env="${set_env:+$set_env }SSHPOD_WORKSPACE_FOLDER=$PWD"
                    ;;
            esac
            ;;
    esac
fi

# A file keeps ordinary resolved values out of sshd's arguments. OpenSSH
# reads config files line by line, so a literal line break needs -o instead.
config=/dev/null
case ${SSHPOD_SSHD_SETENV:-} in
    '') ;;
    *) set_env="${set_env:+$set_env }$SSHPOD_SSHD_SETENV" ;;
esac
if [ -n "${SSHPOD_SSHD_SETENV:-}" ]; then
    case $set_env in
        *'
'*) ;;
        *)
            tmp=$(mktemp /dev/shm/sshpod-sshd-config.XXXXXXXX) || fail 'Cannot stage the OpenSSH stdio environment in /dev/shm'
            trap 'rm -f -- "$tmp"' EXIT
            trap 'exit 1' HUP INT TERM
            printf 'SetEnv %s\n' "$set_env" >"$tmp" || fail 'Cannot write the OpenSSH stdio environment'
            config=$tmp
            set_env=
            ;;
    esac
fi
unset SSHPOD_SSHD_SETENV

set -- -i -f "$config" \
    -o "HostKey=$key" \
    -o AuthorizedKeysFile=.ssh/authorized_keys \
    -o PasswordAuthentication=no \
    -o KbdInteractiveAuthentication=no \
    -o PubkeyAuthentication=yes \
    -o UsePAM=no \
    -o PidFile=none \
    -o StrictModes=yes \
    -o AllowAgentForwarding=yes \
    -o 'Subsystem=sftp internal-sftp'
if [ -n "$set_env" ]; then
    set -- "$@" -o "SetEnv=$set_env"
fi
if [ "$config" = /dev/null ]; then
    exec "$sshd" "$@"
fi
"$sshd" "$@"
