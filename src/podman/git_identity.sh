# Only names leave this pipeline. Translate embedded newlines before turning
# NUL record delimiters into newlines, so a value cannot impersonate a name.
set -f
names=$(
    # The initial environment also includes image names that sh drops because
    # they are not shell identifiers, such as an orphaned KEY with a dash.
    { cat &&
      printf 'END\000'; } |
        LC_ALL=C tr '\n\000' '\001\n' |
        LC_ALL=C sed -n '
            /^GIT_TRACE[A-Za-z0-9_]*=/s/=.*//p
            /^GIT_CONFIG_KEY_[^=]*=/s/.*/KEY/p
            /^GIT_CONFIG_VALUE_[^=]*=/s/.*/VALUE/p
            /^GIT_CONFIG_COUNT=/s/.*/COUNT/p
            /^GIT_CONFIG_PARAMETERS=/s/.*/PARAMETERS/p
            /^GIT_CONFIG=/s/.*/CONFIG/p
            /^END$/p
        '
) || exit 2
set -- $names
count=0 key=0 value=0 parameters=0 redirect=0
while [ "$#" -gt 1 ]; do
    case $1 in
        GIT_TRACE*) unset "$1" || exit 2 ;;
        COUNT) count=1 ;;
        KEY) key=1 ;;
        VALUE) value=1 ;;
        PARAMETERS) parameters=1 ;;
        CONFIG) redirect=1 ;;
        *) exit 2 ;;
    esac
    shift
done
[ "${1-}" = END ] || exit 2
# Override configured Trace2 targets so the probe's Git reads cannot append
# to a file chosen by the configuration, including a Git config file itself.
export GIT_TRACE2=0 GIT_TRACE2_EVENT=0 GIT_TRACE2_PERF=0
unset GIT_CONFIG
printf 'SSHPOD_GIT_BEGIN\n'
command -v git >/dev/null 2>&1 || { printf 'missing\nSSHPOD_GIT_END\n'; exit 0; }

# Ask Git to open the system file at its own installation prefix. Normal
# discovery can silently skip it. Keep parser diagnostics inside the container.
check_default_system_file() {
    {
        LC_ALL=C git config --system --no-includes --name-only --list 2>&1 >/dev/null
        printf 'status %s\n' "$?"
    } | LC_ALL=C awk '
        /^fatal: unable to read config file .*: No such file or directory$/ { missing++; next }
        /^status [0-9]+$/ { status=$2; next }
        { bad=1 }
        END {
            if (bad) exit 1
            if (status == "0" && !missing) exit 0
            exit !(status == "128" && missing == 1)
        }
    '
}
check_file() {
    [ -n "$1" ] || return 0
    if [ -r "$1" ]; then [ ! -d "$1" ]; return; fi
    # test -e also returns false for an unsearchable parent. Ask for the
    # underlying error, following symlinks, without reading the file.
    diagnostic=$(LC_ALL=C ls -Ld -- "$1" 2>&1 >/dev/null) && return 1
    case $diagnostic in
        *': No such file or directory') return 0 ;;
        *) return 1 ;;
    esac
}
check_sources() {
    if [ "${GIT_CONFIG_GLOBAL+x}" ]; then
        check_file "$GIT_CONFIG_GLOBAL" || return 1
    else
        if [ "${HOME+x}" ]; then check_file "$HOME/.gitconfig" || return 1; fi
        if [ -n "${XDG_CONFIG_HOME:-}" ]; then
            check_file "$XDG_CONFIG_HOME/git/config" || return 1
        elif [ "${HOME+x}" ]; then
            check_file "$HOME/.config/git/config" || return 1
        fi
    fi
    if [ -n "${GIT_CONFIG_NOSYSTEM:-}" ]; then
        disabled=$(git -c "sshpod.nosystem=$GIT_CONFIG_NOSYSTEM" config --bool --get sshpod.nosystem 2>/dev/null) || return 1
        [ "$disabled" != true ] || return 0
    fi
    if [ "${GIT_CONFIG_SYSTEM+x}" ]; then
        check_file "$GIT_CONFIG_SYSTEM"
    else
        check_default_system_file
    fi
}

printf '%s%s%s%s%s\n' "$count" "$key" "$value" "$parameters" "$redirect"
# Only the two fixed names can match. Reduce duplicates as Git emits them.
# Descriptor 3 carries names and status, and wc counts only Git's stderr.
observation=$(
    {
        { git config --includes --name-only --get-regexp '^user\.(name|email)$' 2>&1 >&3
          printf 'status %s\n' "$?" >&3
        } | wc -c
    } 3>&1 | LC_ALL=C awk '
        /^user\.name$/ { name=1; next }
        /^user\.email$/ { email=1; next }
        /^status [0-9]+$/ { status=$2; next }
        /^[[:space:]]*[0-9]+[[:space:]]*$/ { clean=($1 == 0); next }
        { bad=1 }
        END {
            if (!bad && clean && ((status == "0" && (name || email)) ||
                                  (status == "1" && !name && !email)))
                printf "%d%d\n", name, email
            else print "read-error"
        }
    '
) || exit 2
if [ "$observation" != read-error ] && ! check_sources; then observation=inaccessible; fi
printf '%s\n' "$observation"
# --show-scope distinguishes command configuration from a coincidental
# sshpod.probe entry in a file. Match the literal value even if earlier entries are nonnumeric.
support=$(unset GIT_CONFIG_PARAMETERS
    GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=sshpod.probe GIT_CONFIG_VALUE_0=1 \
        git config --show-scope --get sshpod.probe '^1$' 2>/dev/null
) && [ "$support" = 'command	1' ] && echo supported || echo unsupported
printf 'SSHPOD_GIT_END\n'
