# The only consumer of binary stdin is cat, after the fd itself is verified.
umask 077
shift
unset CDPATH
cd -P "$1" && [ "$(pwd -P)" = "$1" ] || exit 1
file=./$2
[ ! -L "$file" ] && [ ! -e "$file" ] || exit 1
verified=no
set -C
exec 3>"$file"
while read -r key value; do
    if [ "$key" = mnt_id: ]; then
        [ "$value" = "$3" ] || exit 1
        verified=yes
        break
    fi
done < /proc/self/fdinfo/3
[ "$verified" = yes ] && chmod "${4:-600}" "$file" || exit 1
printf 'ready\n'
exec cat >&3
