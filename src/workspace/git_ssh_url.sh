# Classify Git's first fetch URL after insteadOf rewrites. A URL with
# :// names its protocol. A scheme-like prefix followed by :: selects a
# remote helper. For the scp-like form, a colon must precede the first slash.
# Git refuses rsync: outright.
git_uses_ssh() {
    set -- "${1%%"
"*}"
    case "$1" in
        rsync:*) return 1 ;;
        ssh://* | git+ssh://* | ssh+git://*) return 0 ;;
        *://*) return 1 ;;
        *::*)
            case "${1%%::*}" in
                [!A-Za-z0-9]* | *[!A-Za-z0-9+.-]*) ;;
                *) return 1 ;;
            esac ;;
    esac
    case "$1" in
        *:*) case "${1%%:*}" in */*) return 1 ;; *) return 0 ;; esac ;;
        *) return 1 ;;
    esac
}
