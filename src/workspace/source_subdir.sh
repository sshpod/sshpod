# Paths and selector components arrive as separate, executor-quoted arguments.
# Ancestors may be links; only the checkout leaf must be a real directory.
# Validate every intermediate result here, returning only a bounded final pair.
set -eu
unset CDPATH
checkout=$1
shift
parent=${checkout%/*}
leaf=${checkout##*/}
if ! cd -P -- "$parent" 2>/dev/null; then
    printf 'absent\0'; exit 0
fi
physical_parent=$PWD
if [ -L "./$leaf" ]; then
    printf 'link\0'; exit 0
fi
if ! cd -P -- "./$leaf" 2>/dev/null; then
    printf 'absent\0'; exit 0
fi
# The leaf may have become a link after the test above; entering it must
# still land on the leaf itself.
if [ "$PWD" != "$physical_parent/$leaf" ]; then
    printf 'link\0'; exit 0
fi
anchor=$PWD
# Byte-oriented length and control checks match the persisted UTF-8 selector.
LC_ALL=C
export LC_ALL
c1=$(printf '\302[\200-\237]')
prefix=
for component do
    prefix=${prefix:+$prefix/}$component
    if ! cd -P -- "./$component" 2>/dev/null; then
        printf 'missing\0%s\0' "$prefix"; exit 0
    fi
    case "$PWD" in
        "$anchor") printf 'root\0'; exit 0 ;;
        "$anchor"/*) relative=${PWD#"$anchor"/} ;;
        *) printf 'outside\0'; exit 0 ;;
    esac
    case /$relative/ in
        */.[gG][iI][tT]/*) printf 'git\0'; exit 0 ;;
    esac
    case "$relative" in
        *[[:cntrl:]]*|*$c1*) printf 'control\0'; exit 0 ;;
    esac
    # Count bytes, matching the persisted selector's limit.
    if [ "${#relative}" -gt 1024 ]; then
        printf 'long\0'; exit 0
    fi
done
printf '%s\0%s\0' "$anchor" "$PWD"
