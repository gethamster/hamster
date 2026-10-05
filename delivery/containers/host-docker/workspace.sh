#!/bin/sh
# Preserve the legacy repository path while Git state lives on the host bind.
link_workspace() {
    workspace_root=$1
    workspace_alias=$2
    case "$workspace_root" in
        /*) ;;
        *) echo 'Delivery workspace root must be absolute' >&2; return 1 ;;
    esac
    if [ ! -d "$workspace_root" ] || [ -L "$workspace_root" ]; then
        echo 'Delivery requires its real persistent workspace directory' >&2
        return 1
    fi
    if [ "$workspace_root" = "$workspace_alias" ]; then
        return 0
    fi
    if [ -L "$workspace_alias" ]; then
        [ "$(readlink "$workspace_alias")" = "$workspace_root" ] && return 0
        echo 'Existing Delivery workspace alias points elsewhere' >&2
        return 1
    fi
    if [ -e "$workspace_alias" ]; then
        if ! rmdir "$workspace_alias" 2>/dev/null; then
            echo 'Existing Delivery workspace content requires explicit migration' >&2
            return 1
        fi
    fi
    ln -s "$workspace_root" "$workspace_alias"
}
