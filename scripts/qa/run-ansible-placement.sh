#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/site_env.sh
source "${repo_root}/scripts/site_env.sh"
load_site_env "${repo_root}"
ansible_dir="${AARNN_ANSIBLE_DIR:-${HOME}/Developer/swarmhpc/swarmhpc/ansible}"
inventory="${AARNN_ANSIBLE_INVENTORY:-${ansible_dir}/inventory/hosts.ini}"
# Site defaults; options on the command line come later and win.
site_args=()
[[ -z "${AARNN_PLACEMENT_HOSTS:-}" ]] || site_args+=(--hosts "${AARNN_PLACEMENT_HOSTS}")
[[ -z "${AARNN_COMPUTE_GRANTS:-}" ]] || site_args+=(--grant-compute "${AARNN_COMPUTE_GRANTS}")

exec python3 "${repo_root}/scripts/qa/ansible_placement_smoke.py" \
  --ansible-dir "${ansible_dir}" \
  --inventory "${inventory}" \
  "${site_args[@]}" \
  "$@"
