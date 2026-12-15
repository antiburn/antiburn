#!/usr/bin/env bash
set -euo pipefail

# The Desktop test starts this CLI against its own broker and a loopback service.
cargo build --manifest-path apps/cli/Cargo.toml --locked --features cloud --bin antiburn
export ANTIBURN_TEST_CLI="${CARGO_TARGET_DIR:?}/debug/antiburn.exe"
cargo nextest run --manifest-path apps/desktop/src-tauri/Cargo.toml \
  --locked --features cloud --lib --no-tests=fail --run-ignored only \
  -E 'test(=cloud::engine::device_grant::tests::integration_tests::cli_search_uses_only_the_requested_child_and_fails_closed_on_bad_echo)'
cargo nextest run --manifest-path apps/desktop/src-tauri/Cargo.toml \
  --locked --features cloud --lib --no-tests=fail \
  -E 'test(/^cloud::device_broker::/) | test(/^cloud::engine::device_grant::/)'
cargo nextest run --manifest-path apps/cli/Cargo.toml \
  --locked --features cloud --lib --no-tests=fail -E 'test(/^cloud::device::windows::/)'
