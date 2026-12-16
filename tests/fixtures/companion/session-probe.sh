#!/bin/sh
set -eu
[ "$#" -eq 6 ] && [ "$1" = ssh-proxy ] && [ "$2" = demo ] &&
    [ "$3" = --provider ] && [ "$4" = "$FIXTURE_PROVIDER" ] &&
    [ "$5" = --sshpod-agent ] && [ "$6" = --check ]
export FIXTURE_ACTION=probe
exec "$FIXTURE_TEST_EXE" --exact companion_runtime_tests::cli_worker --nocapture --quiet
