#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.

set -euo pipefail

uid="$(id -u)"
# Multiple matrix jobs can share one self-hosted runner and therefore the
# same run id, attempt, and uid. Include a deterministic short hash of the
# job identity and process id so their rootless overlay stores can never race
# during setup or cleanup while keeping Podman's runroot below its 50-character
# limit (REQ-CI-001).
job_identity="${GITHUB_JOB:-job}-${BASHPID}"
job_key="$(printf '%s' "${job_identity}" | sha256sum | cut -c1-12)"
# /tmp is a size-limited tmpfs on gpu-a. Container layers for the three
# manifest jobs can remain resident long enough to exhaust it before the
# latest-alias promotion starts. Keep Podman's runroot below 50 characters,
# but put its potentially multi-gigabyte graphroot on the disk-backed volume.
runtime_dir="/var/tmp/aarnn-pr-${GITHUB_RUN_ID}-${GITHUB_RUN_ATTEMPT}-${uid}-${job_key}"
storage_root="/var/tmp/aarnn-ps-${GITHUB_RUN_ID}-${GITHUB_RUN_ATTEMPT}-${uid}-${job_key}"
podman_tmp="/var/tmp/aarnn-pt-${GITHUB_RUN_ID}-${GITHUB_RUN_ATTEMPT}-${uid}-${job_key}"

# The job's storage.conf and containers.conf live in the runner's per-job
# temporary directory, which the runner empties after every job. They used to
# be written to ~/.config/containers, which is global for the runner account:
# every other rootless Podman user on the host (other runners, the dphys Webots
# workers, operators) then used this job's store, and the job pruned and
# deleted it, taking their images with it.
conf_dir="${RUNNER_TEMP:?RUNNER_TEMP is not set}/podman-conf-${job_key}"

# Remove global configuration that older versions of this script left behind,
# but only once the store it points at is gone: a job still running on the
# old script keeps reading it until it finishes.
heal_global_podman_conf() {
  local global_dir="${HOME}/.config/containers" stale_root
  [[ -f "${global_dir}/storage.conf" ]] || return 0
  stale_root="$(sed -n 's/^graphroot = "\(\/var\/tmp\/aarnn-ps-[^"]*\)"$/\1/p' "${global_dir}/storage.conf")"
  [[ -n "${stale_root}" && ! -e "${stale_root}" ]] || return 0
  echo "Removing stale global Podman configuration left by an earlier CI job (${stale_root})."
  rm -f "${global_dir}/storage.conf"
  if [[ -f "${global_dir}/containers.conf" ]] \
    && grep -qxE 'runtime = "[^"]*/(runc|crun)"' "${global_dir}/containers.conf" \
    && grep -qx 'cgroup_manager = "cgroupfs"' "${global_dir}/containers.conf" \
    && [[ "$(wc -l < "${global_dir}/containers.conf")" -eq 3 ]]; then
    rm -f "${global_dir}/containers.conf"
  fi
}
heal_global_podman_conf

rm -rf "${conf_dir}" "${runtime_dir}" "${storage_root}" "${podman_tmp}"
mkdir -p "${conf_dir}"
mkdir -p "${runtime_dir}" "${storage_root}" "${podman_tmp}"
chmod 0700 "${runtime_dir}" "${storage_root}" "${podman_tmp}"

printf '[storage]\ndriver = "overlay"\nrunroot = "%s"\ngraphroot = "%s"\n' \
  "${runtime_dir}" "${storage_root}" > "${conf_dir}/storage.conf"

if command -v runc >/dev/null 2>&1; then
  oci_runtime="$(command -v runc)"
elif command -v crun >/dev/null 2>&1; then
  oci_runtime="$(command -v crun)"
else
  echo "Neither runc nor crun is available." >&2
  exit 1
fi
# Network definitions do not follow --root: rootless Podman keeps them in one
# folder under ~/.config for all jobs of the runner user, and the "system
# prune" of one job then deletes the networks of a job that is still running.
mkdir -p "${conf_dir}/networks"
printf '[engine]\nruntime = "%s"\ncgroup_manager = "cgroupfs"\n[network]\nnetwork_config_dir = "%s"\n' \
  "${oci_runtime}" "${conf_dir}/networks" > "${conf_dir}/containers.conf"

# Podman can reuse the user's existing libpod database even when storage.conf
# changes. Explicit CLI roots prevent build layers from returning to the
# persistent rootless store under ~/.local/share/containers.
podman_path="$(command -v podman)"
wrapper_dir="${RUNNER_TEMP}/podman-bin"
wrapper="${wrapper_dir}/podman"
mkdir -p "${wrapper_dir}"
cat > "${wrapper}" <<EOF
#!/usr/bin/env bash
exec "${podman_path}" \\
  --root "${storage_root}" \\
  --runroot "${runtime_dir}" \\
  --tmpdir "${podman_tmp}" \\
  "\$@"
EOF
chmod 0755 "${wrapper}"

for entry in \
  "XDG_RUNTIME_DIR=${runtime_dir}" \
  "CONTAINERS_STORAGE_CONF=${conf_dir}/storage.conf" \
  "CONTAINERS_CONF=${conf_dir}/containers.conf" \
  "AARNN_PODMAN_ROOT=${storage_root}" \
  "AARNN_PODMAN_RUNROOT=${runtime_dir}" \
  "AARNN_PODMAN_TMPDIR=${podman_tmp}" \
  "PATH=${wrapper_dir}:${PATH}"; do
  echo "${entry}" >> "${GITHUB_ENV}"
done

export XDG_RUNTIME_DIR="${runtime_dir}"
export CONTAINERS_STORAGE_CONF="${conf_dir}/storage.conf"
export CONTAINERS_CONF="${conf_dir}/containers.conf"
export PATH="${wrapper_dir}:${PATH}"
podman info >/dev/null
