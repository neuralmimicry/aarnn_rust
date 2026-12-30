# shellcheck shell=bash
# Sourced by the test launch scripts: which hosts this site runs them on.
# Reads multinet.local.env next to this file (untracked; copy
# multinet.example.env), or the file MULTINET_SITE_ENV names: KEY=VALUE lines,
# taken literally. A variable that already has a value keeps it.
_site_env=${MULTINET_SITE_ENV:-$(dirname "${BASH_SOURCE[0]}")/multinet.local.env}
if [ -f "$_site_env" ]; then
  while IFS= read -r _line || [ -n "$_line" ]; do
    [[ $_line =~ ^MULTINET_[A-Z_]+= ]] || continue
    _key=${_line%%=*}
    [ -n "${!_key:-}" ] || export "$_key=${_line#*=}"
  done < "$_site_env"
fi
unset _site_env _line _key
if [ -z "${MULTINET_HOST_A:-}" ]; then
  echo "set MULTINET_HOST_A, or copy multinet.example.env to multinet.local.env" >&2
  exit 2
fi
export MULTINET_HOST_A MULTINET_HOST_B=${MULTINET_HOST_B:-$MULTINET_HOST_A}
# addr HOST: the address peers reach HOST on. MULTINET_ADDR_A/B if set, else
# the node address Slurm holds for it.
addr() {
  if [ "$1" = "$MULTINET_HOST_A" ] && [ -n "${MULTINET_ADDR_A:-}" ]; then
    echo "$MULTINET_ADDR_A"
  elif [ "$1" = "$MULTINET_HOST_B" ] && [ -n "${MULTINET_ADDR_B:-}" ]; then
    echo "$MULTINET_ADDR_B"
  else
    scontrol show node "$1" | sed -n 's/.*NodeAddr=\([^ ]*\).*/\1/p'
  fi
}
