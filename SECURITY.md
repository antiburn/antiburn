# Security policy

## Reporting a vulnerability

**[Report a vulnerability privately on GitHub](https://github.com/antiburn/antiburn/security/advisories/new).**
Do not open a public issue. For other bugs and feature requests, see
[Support](SUPPORT.md).

We will acknowledge your report promptly and keep you informed of progress.
We will credit you in the release notes for the fix unless you prefer otherwise.

## Scope

Please report any of these problems:

- Antiburn uploads sessions without approval or to the wrong workspace.
- Someone can access sessions without permission.
- Any code in `antiburn-local` can send data over the network.
- Session discovery reads outside documented provider folders, follows a
  symlink outside an approved folder, or writes to a provider's data store.
- Antiburn logs a provider credential or token, caches it beyond its intended
  use, or sends it anywhere except to the issuing provider on your behalf.
- Transcript content appears in logs, analytics, or requests outside the
  features you enabled.

## Expected network activity

You can analyze sessions locally without an account. Local analysis does
not upload sessions. The [privacy policy](docs/privacy-policy.md) explains
what Antiburn stores and sends.

- Signing in does not approve uploads. When you [approve a folder](docs/cloud/onboarding.md#choose-folders),
  Antiburn uploads full matching sessions to the personal or team workspace
  you chose. Sessions can include private thinking and file content from
  outside that folder.
- A CLI workspace search can send your query to Antiburn even if you have
  not approved uploads. Use `antiburn search "example" --source local` to
  search only on this computer.
- If you enable [model-based checks](docs/privacy-policy.md#model-based-checks),
  Antiburn can send selected session data to your chosen endpoint.
  Model requests exclude private thinking.
- Official releases start with [product analytics](docs/analytics.md) on.
  Analytics exclude transcripts and credentials. You can turn analytics off
  in **Settings > Privacy**.

## Supported versions

Security fixes target the latest release. We publish fixes in new releases
instead of replacing files under an existing tag.

## What happens after you report

Our [security release guide](docs/runbooks/security-releases.md) explains how
we review reports, prepare fixes privately, and publish releases and advisories.
We also document how we:

- [Respond to a compromised release or signing key](docs/runbooks/compromised-release.md).
- [Correct a bad release](docs/runbooks/rollback.md) without deleting or replacing published files.
- [Protect and rotate the update signing key](docs/runbooks/updater-key-recovery.md).
