# The custom config is passed as argv across both the provider and shell boundaries.
fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

overlay=
stage=${2:-}
if [ -n "$stage" ]; then
    [ -d "$stage" ] && [ ! -L "$stage" ] &&
        [ -f "$stage/environment" ] && [ ! -L "$stage/environment" ] ||
        fail 'Cannot read the private OpenSSH stdio environment'
    {
        IFS= read -r home && IFS= read -r state && IFS= read -r path &&
            IFS= read -r overlay
    } <"$stage/environment" || fail 'Incomplete private OpenSSH stdio environment'
    case $home in +*) HOME=${home#+}; export HOME ;; -) unset HOME ;; esac
    case $state in +*) XDG_STATE_HOME=${state#+}; export XDG_STATE_HOME ;; -) unset XDG_STATE_HOME ;; esac
    case $path in +*) PATH=${path#+}; export PATH ;; -) unset PATH ;; esac
fi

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

session_umask=$(umask) || fail 'Cannot read the OpenSSH session umask'
umask 077
refuse_symlinks
if [ "${3:-}" = verify ]; then
    [ -f "$key" ] || fail 'Error: OpenSSH host key has not been initialized; use sshpod ssh-config --check to initialize it'
else
    mkdir -p "$state_dir" || fail 'Cannot create the OpenSSH --stdio state directory'
    refuse_symlinks
    chmod 700 "$state_dir" || fail 'Cannot secure the OpenSSH --stdio state directory'
    if [ ! -e "$key" ]; then
        command -v ssh-keygen >/dev/null 2>&1 ||
            fail 'Install ssh-keygen in the workspace image to generate an OpenSSH --stdio host key'
        tmp=$(mktemp -d "$state_dir/.hostkey.XXXXXXXX") || fail 'Cannot create a temporary host-key directory'
        trap 'rm -rf -- "$tmp"' EXIT
        trap 'exit 1' HUP INT TERM PIPE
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
        trap - EXIT HUP INT TERM PIPE
    fi
    refuse_symlinks
fi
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

config=/dev/null
if [ -n "$overlay" ]; then
    # Older OpenSSH builds silently misparse escaped quotes and backslashes.
    # Check the parser with a fixed value so diagnostics never disclose remoteEnv.
    case $overlay in
        *\\*)
            # A failed test run is not a parser result: sshd may be unable to
            # start at all, as without its privilege separation directory.
            parsed=$("$sshd" -T -f /dev/null -o "HostKey=$key" -o 'SetEnv="SSHPOD_SSHD_TEST=a\"b"' 2>/dev/null) ||
                fail 'Cannot check how the workspace sshd reads escaped remoteEnv values: sshd -T failed. Run it in the workspace to see why; escaped values also need OpenSSH 8.7 or newer for stdio'
            printf '%s\n' "$parsed" | grep -Fqx 'setenv SSHPOD_SSHD_TEST=a"b' ||
                fail 'Escaped remoteEnv values require OpenSSH 8.7 or newer for stdio'
            ;;
    esac
    config=$stage/config
    printf 'SetEnv %s%s\n' "${set_env:+$set_env }" "$overlay" >"$config" ||
        fail 'Cannot write the private OpenSSH stdio configuration'
    set_env=
fi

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
umask "$session_umask" || fail 'Cannot restore the OpenSSH session umask'
exec "$sshd" "$@"
