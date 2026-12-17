# antiburn-local

`antiburn-local` is the local engine behind the antiburn desktop application.
It discovers coding-agent sessions, analyzes transcripts, resolves repository
identity, calculates API-equivalent cost estimates, and owns versioned local
data contracts.

The crate has no project service, account, telemetry, or private dependency. It
reads local agent data and provider-owned stores without modifying them.

## Use

The crate is released as a source archive and is not published to crates.io.
Consumers pin the full commit SHA for an `antiburn-local-v*` release tag. See
the [release guide](../../docs/runbooks/release.md#how-consumers-pin-the-engine).

**SQLite security:** downstream consumers must apply the workspace-root patch
documented in [the backport notes](vendor/libsqlite3-sys/BACKPORT.md). Updating
the engine dependency alone does not apply the WAL initialization fix.

Public modules and compatibility changes are documented in the
[crate changelog](CHANGELOG.md). The [API support notes](API-SUPPORT.md)
classify public surfaces that the desktop application does not call directly.
Run these checks from the engine directory or the extracted source archive:

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo nextest run --locked
cargo test --locked --doc
```

The project is licensed under the [MIT License](../../LICENSE).
