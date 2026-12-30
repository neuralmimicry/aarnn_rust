# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
# shellcheck shell=bash
#
# Sourced by launch scripts whose defaults depend on the site (host names,
# addresses). load_site_env REPO_ROOT exports the KEY=VALUE lines of the first
# file that exists of:
#   $AARNN_SITE_ENV
#   REPO_ROOT/site.local.env          (untracked; copy site.example.env)
#   ${XDG_CONFIG_HOME:-~/.config}/aarnn/site.local.env
# A variable that already has a value keeps it. Values are taken literally:
# no quotes, no expansion.
load_site_env() {
    local root="$1" file line key
    if [ -n "${AARNN_SITE_ENV:-}" ]; then
        file="$AARNN_SITE_ENV"
        if [ ! -f "$file" ]; then
            echo "AARNN_SITE_ENV names a missing file: $file" >&2
            return 1
        fi
    elif [ -f "$root/site.local.env" ]; then
        file="$root/site.local.env"
    else
        file="${XDG_CONFIG_HOME:-${HOME:-}/.config}/aarnn/site.local.env"
        [ -f "$file" ] || return 0
    fi
    while IFS= read -r line || [ -n "$line" ]; do
        [[ "$line" =~ ^[A-Za-z_][A-Za-z0-9_]*= ]] || continue
        key="${line%%=*}"
        [ -n "${!key:-}" ] || export "$key=${line#*=}"
    done < "$file"
}
