#!/bin/bash
# Keep the test harness outside release packages and the Cargo target directory.
set -euo pipefail
cd "$(dirname "$0")/.."
out=.agent-artifacts/scratch/family-replay-tests
mkdir -p "$(dirname "$out")"
binary="$(cargo test --locked --offline -p antiburn --lib --features cloud \
  --no-run --message-format=json-render-diagnostics | node -e '
    const lines = require("node:readline").createInterface({input: process.stdin});
    const binaries = [];
    lines.on("line", line => {
      const item = JSON.parse(line);
      if (item.executable && item.profile.test) binaries.push(item.executable);
    });
    lines.on("close", () => {
      if (binaries.length !== 1) process.exit(1);
      console.log(binaries[0]);
    });
  ')"
"$binary" --list | grep -Fx 'cloud::folder_sync::receipts::family_replay::desktop_family_replay: test' >/dev/null
cp "$binary" "$out.new"
mv "$out.new" "$out"
echo "ANTIBURN_FAMILY_REPLAY_BIN=$PWD/scripts/desktop-family-replay.sh"
