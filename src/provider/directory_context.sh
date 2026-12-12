# Read-only records: source, optional HOME/passwd/roots, then SELinux enabled.
# A sentinel retains pwd's final newline and any newlines in the path.
directory_record() {
    case "$1" in
        /*) ;;
        *) printf '\0'; return ;;
    esac
    if resolved=$( (CDPATH= cd -P -- "$1" && pwd -P) 2>/dev/null && printf '.'); then
        resolved=${resolved%.}
        resolved=${resolved%?}
        printf '%s\0' "$resolved"
    else
        printf '\0'
    fi
}

comparison_record() {
    remaining=${1#/}
    prefix=
    while [ -n "$remaining" ]; do
        component=${remaining%%/*}
        case "$remaining" in
            */*) remaining=${remaining#*/} ;;
            *) remaining= ;;
        esac
        prefix=$prefix/$component
        if [ -L "$prefix" ]; then
            if resolved=$( (CDPATH= cd -P -- "$prefix" && pwd -P) 2>/dev/null && printf '.'); then
                resolved=${resolved%.}
                prefix=${resolved%?}
            else
                printf '\0'
                return
            fi
        fi
    done
    printf '%s\0' "${prefix:-/}"
}

selinux_record() {
    if [ -e /sys/fs/selinux/enforce ]; then printf '1\0'; else printf '0\0'; fi
}

directory_record "$1"
shift
# Planning fingerprints needs only the source, without probing relabel policy.
if [ "$#" -eq 0 ]; then selinux_record; exit 0; fi
directory_record "${HOME-}"
passwd_home=
if uid=$(id -u) && [ -r /etc/passwd ]; then
    while IFS=: read -r name password entry_uid gid gecos home shell || [ -n "$entry_uid" ]; do
        if [ "$entry_uid" = "$uid" ]; then
            passwd_home=$home
            break
        fi
    done < /etc/passwd
fi
directory_record "$passwd_home"
for path do
    # Inspect prefixes for links without entering ordinary directories.
    comparison_record "$path"
done
selinux_record
