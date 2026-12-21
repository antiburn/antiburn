#!/bin/bash
# Run the compiled Desktop test with only a synthetic loopback account on stdin.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
export PATH=/usr/bin:/bin
# The Cloud harness clears HOME. Desktop needs a home for protected path checks.
home="$(mktemp -d "${TMPDIR:-/tmp}/antiburn-family.XXXXXXXX")"
trap 'rm -rf "$home"' EXIT
export HOME="$home"
"$root/.agent-artifacts/scratch/family-replay-tests" \
  --ignored --exact cloud::folder_sync::receipts::family_replay::desktop_family_replay \
  --nocapture | /usr/bin/awk '
    /^family-report / { sub(/^family-report /, ""); print; reports++; next }
    /FAILED/ { print > "/dev/stderr" }
    END { if (reports != 1) exit 1 }
  '
