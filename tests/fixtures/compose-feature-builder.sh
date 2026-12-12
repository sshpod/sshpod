#!/bin/sh
set -eu
case "$1" in
    --version) echo 0.92.0 ;;
    features)
        test "$2 $3" = "info manifest"
        test "$5 $6 $7" = "--output-format json --oci-auth-hardening"
        echo "manifest $4" >> "$HOME/feature-events"
        cat "$HOME/manifests/${4##*@sha256:}"
        ;;
    build)
        test ! -f "$HOME/fail-build" || exit 97
        echo build >> "$HOME/feature-events"
        shift
        frozen=
        while [ "$#" -gt 0 ]; do
            case "$1" in
                --workspace-folder) shift; workspace=$1 ;;
                --image-name) shift; tag=$1 ;;
                --frozen-lockfile) frozen=1 ;;
            esac
            shift
        done
        # The build is bound to exactly the project's validated lockfile.
        test "$frozen" = 1 || exit 95
        cmp -s "$workspace/.devcontainer/devcontainer-lock.json" \
            "$HOME/project/.devcontainer/devcontainer-lock.json" || exit 95
        if [ -f "$HOME/update-lock" ]; then
            cp "$HOME/update-lock" "$workspace/.devcontainer/devcontainer-lock.json"
        fi
        cp "$workspace/.devcontainer/devcontainer.json" "$HOME/feature-build-config"
        if [ -f "$HOME/changed-model" ]; then cp "$HOME/changed-model" "$HOME/compose-model"; fi
        touch "$HOME/feature-present"
        echo "$tag" >> "$HOME/feature-tags"
        # Exercise the upstream builder's double-quoted environment-file boundary.
        choice=$(sed -n 's/.*"choice":"\([^"]*\)".*/\1/p' "$HOME/feature-build-config")
        container_user=$(sed -n 's/.*"containerUser":"\([^"]*\)".*/\1/p' "$HOME/feature-build-config")
        remote_user=$(sed -n 's/.*"remoteUser":"\([^"]*\)".*/\1/p' "$HOME/feature-build-config")
        printf 'export _CONTAINER_USER="%s"\nexport _REMOTE_USER="%s"\nexport CHOICE="%s"\n' "$container_user" "$remote_user" "$choice" > "$TMPDIR/options.env"
        if [ -f "$HOME/install.sh" ]; then
            sh -c '. "$TMPDIR/options.env"; exec sh "$HOME/install.sh"'
        fi
        ;;
    *) exit 96 ;;
esac
