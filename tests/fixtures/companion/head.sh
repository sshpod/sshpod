#!/bin/sh
if [ -n "${COMPANION_UPLOAD_LOG:-}" ]; then
    printf '%s\n' upload >>"$COMPANION_UPLOAD_LOG"
fi
exec /usr/bin/head "$@"
