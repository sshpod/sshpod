#!/bin/sh
for command do :; done
export XDG_CACHE_HOME="$FIXTURE/provider cache"
if [ -f "$FIXTURE/home-alias-mode" ]; then
    export HOME="$FIXTURE/home-alias"
    unset XDG_CACHE_HOME
fi
case $command in
    *sshpod-agent-provider*)
        export COMPANION_UPLOAD_LOG="$FIXTURE/uploads"
        ;;
    *sshpod-agent-launch*)
        wc -c >"$FIXTURE/ssh-container-stdin"
        ;;
esac
exec /bin/sh -c "$command"
