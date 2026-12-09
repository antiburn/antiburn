#!/usr/bin/env bash
set -euo pipefail

if [[ "$EUID" -eq 0 || -n "${SUDO_UID:-}" ]]; then
  echo 'Reset stopped before deletion. Run scripts/reset.sh without sudo, from the OS login that runs Desktop.' >&2
  exit 1
fi

if ! command -v node >/dev/null; then
  echo 'Desktop reset requires Node.js 22 or later on PATH.' >&2
  exit 127
fi

script_path=${BASH_SOURCE[0]}
links=0
while [[ -L "$script_path" ]]; do
  if (( links >= 40 )); then
    echo 'Could not locate the Desktop reset script. Too many symbolic links.' >&2
    exit 1
  fi
  (( links += 1 ))
  link_target=$(readlink -- "$script_path")
  if [[ "$link_target" == /* ]]; then
    script_path=$link_target
  else
    script_path=$(dirname -- "$script_path")/$link_target
  fi
done
script_dir=$(CDPATH='' cd -P -- "$(dirname -- "$script_path")" && pwd -P)
exec node -- "$script_dir/reset.mjs" "$@"
