#!/bin/sh
# The `$SHELL` of fixture containers, which sshpod's session script starts
# with fixed startup flags. A real `-i` shell enables job control and takes
# over the controlling terminal of whoever runs the tests, which stops the
# test run, so the flags are emulated without job control. Startup files are
# fixture-local and exist only when a test creates them: `-l` reads
# `$HOME/session-login` and `-i` reads `$HOME/session-interactive`. An
# inherited `$ENV` is never read, so the developer's own startup cannot leak in.
unset ENV
login=
interactive=
while :; do
    case ${1-} in
        -l) login=1 ;;
        -i) interactive=1 ;;
        *) break ;;
    esac
    shift
done
if [ -n "$login" ] && [ -f "$HOME/session-login" ]; then . "$HOME/session-login"; fi
if [ -n "$interactive" ] && [ -f "$HOME/session-interactive" ]; then . "$HOME/session-interactive"; fi
exec /bin/sh "$@"
