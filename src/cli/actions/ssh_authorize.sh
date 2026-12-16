# Run as the workspace session user. Stdin ends with an empty commit marker.
set -eu
set -f
umask 077

case "${HOME:-}" in
    /*) ;;
    *) exit 20 ;;
esac
# C0, DEL, and UTF-8 C1 controls. POSIX sh cannot represent NUL.
c1=$(printf '\302')
c1_start=$(printf '\200')
c1_end=$(printf '\237')
export LC_ALL=C
case "$HOME" in
    *[[:cntrl:]]*|*"$c1"["$c1_start"-"$c1_end"]*) exit 20 ;;
esac

ssh_dir=${HOME%/}/.ssh
[ ! -L "$ssh_dir" ] || exit 21
mkdir -p -- "$ssh_dir"
[ ! -L "$ssh_dir" ] || exit 21
cd -P -- "$ssh_dir"
[ ! -L "$ssh_dir" ] && [ . -ef "$ssh_dir" ] || exit 21
chmod 700 .

destination=./authorized_keys
check_destination() {
    [ ! -L "$destination" ] || exit 22
    if [ -e "$destination" ] && [ ! -f "$destination" ]; then
        exit 23
    fi
}

tab=$(printf '\t')
nl='
'
default_ifs=" ${tab}${nl}"
seen=$nl

trim_blanks() {
    trimmed=$1
    while :; do
        case $trimmed in
            '        '*) trimmed=${trimmed#'        '} ;;
            ' '*) trimmed=${trimmed#' '} ;;
            "$tab"*) trimmed=${trimmed#"$tab"} ;;
            *) break ;;
        esac
    done
}

# Skip an optional leading authorized_keys options field (which may contain
# double-quoted spaces and backslash escapes) and extract "type base64".
key_pair() {
    trim_blanks "$1"
    line=$trimmed
    pair=''
    case $line in
        ''|'#'*) return 0 ;;
        ssh-*|sk-*|ecdsa-*) ;;
        *)
            scan=$line
            in_quote=0
            matched_opt=0
            while [ -n "$scan" ]; do
                if [ "$in_quote" -eq 0 ]; then
                    case $scan in
                        ' '*|"$tab"*)
                            if [ "$matched_opt" -eq 1 ]; then
                                trim_blanks "$scan"
                                line=$trimmed
                            fi
                            break
                            ;;
                        '"'*)
                            in_quote=1
                            matched_opt=1
                            scan=${scan#'"'}
                            ;;
                        '\'*)
                            scan=${scan#'\'}
                            [ -n "$scan" ] || break
                            matched_opt=1
                            scan=${scan#?}
                            ;;
                        *)
                            matched_opt=1
                            scan=${scan#?}
                            ;;
                    esac
                else
                    case $scan in
                        '"'*)
                            in_quote=0
                            scan=${scan#'"'}
                            ;;
                        '\'*)
                            scan=${scan#'\'}
                            [ -n "$scan" ] || break
                            scan=${scan#?}
                            ;;
                        *)
                            scan=${scan#?}
                            ;;
                    esac
                fi
            done
            ;;
    esac
    IFS=" $tab"
    set -- $line
    IFS=$default_ifs
    if [ "$#" -ge 2 ]; then
        pair="$1 $2"
    fi
}

seen_has() {
    case $1 in
        *'*'*|*'?'*|*'['*|*']'*|*'\'*)
            remaining=$seen
            while [ -n "$remaining" ]; do
                entry=${remaining%%"$nl"*}
                remaining=${remaining#*"$nl"}
                [ "$entry" = "$1" ] && return 0
            done
            return 1
            ;;
    esac
    case $seen in
        *"$nl$1$nl"*) return 0 ;;
        *) return 1 ;;
    esac
}

# Serialize sshpod writers so two merges cannot lose each other's updates.
lock=./.sshpod-authorize.lock
mkdir -- "$lock" 2>/dev/null || exit 24
tmp=
trap 'if [ -n "$tmp" ]; then rm -f -- "$tmp"; fi; rm -f -- "$lock/existing"; rmdir -- "$lock"' EXIT
trap 'exit 1' HUP INT TERM
check_destination
tmp=$(mktemp ./.sshpod-authorize.XXXXXXXXXX)
existing=/dev/null
if [ -f "$destination" ]; then
    # A physical hard link pins the file without opening a raced symlink or FIFO.
    existing=$lock/existing
    ln -T -- "$destination" "$existing"
    [ ! -L "$existing" ] || exit 22
    [ -f "$existing" ] || exit 23
fi
# Preserve existing lines and restrictions. Options may have quoted spaces.
{
    while IFS= read -r raw || [ -n "$raw" ]; do
        printf '%s\n' "$raw"
        key_pair "$raw"
        if [ -n "$pair" ] && ! seen_has "$pair"; then
            seen="${seen}${pair}${nl}"
        fi
    done < "$existing"
    complete=0
    while IFS= read -r raw || [ -n "$raw" ]; do
        if [ "$complete" -eq 1 ]; then
            exit 1
        fi
        if [ -z "$raw" ]; then
            complete=1
            continue
        fi
        key_pair "$raw"
        [ -n "$pair" ] || exit 1
        if ! seen_has "$pair"; then
            seen="${seen}${pair}${nl}"
            printf '%s\n' "$raw"
        fi
    done
    [ "$complete" -eq 1 ] || exit 1
} > "$tmp"
chmod 600 "$tmp"
check_destination
# Linux container mv must replace the file itself even if the name races to a directory.
mv -fT -- "$tmp" "$destination"
tmp=
