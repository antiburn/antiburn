# Cutting a release

How a version of antiburn gets from a commit to something a reader can install.

The measured baseline, conservative after-model, output invariants, and
post-merge ratification thresholds live in
[`docs/ci-release-efficiency.md`](../ci-release-efficiency.md).

There are two release trains, tagged separately and released separately:

| Train               | Tag                         | Workflow                                                           | What it produces                                                                                              |
| ------------------- | --------------------------- | ------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------- |
| Desktop application | `antiburn-v<version>`       | [`release-app.yml`](../../.github/workflows/release-app.yml)       | Installers, bootstrap scripts, updater bundles, signatures, checksums, inventories, provenance, `latest.json` |
| Engine crate        | `antiburn-local-v<version>` | [`release-engine.yml`](../../.github/workflows/release-engine.yml) | A source tarball, checksums, an inventory, provenance                                                         |

Both are **draft-first**. The workflow builds, signs, hashes, attests, and
drafts; a person reads the draft and presses Publish. There is no auto-publish
and there will not be one — the review is the point, not a formality on the way
to it.

GitHub Releases hosts published artifacts. Manual builds store their assets in
GitHub Actions. There is no
separate download host, no object store, and no content-delivery layer: the
release page is the canonical artifact host and the updater host at once.

---

## Part 1 — One-time repository setup

The `release` environment, updater key, Apple credentials, and Azure Windows
signing configuration are configured.
Use this section when credentials rotate or the environment must be recreated.
The workflows fail early if required material is missing, so an unconfigured
repository cannot produce something that looks like a signed release.

### 1.1 The `release` environment

Create an environment named exactly **`release`** (Settings → Environments).
Store signing credentials in this environment. Only the six jobs in
[Build](../../.github/workflows/build.yml) request it. The application Release
workflow calls Build after it verifies the source and version.

When you add a build secret, declare it in `build.yml` under
`on.workflow_call.secrets` and pass it by name in `release-app.yml` under
`jobs.build.secrets`. [GitHub requires both steps](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows#using-inputs-and-secrets-in-a-reusable-workflow)
even for secrets stored only in the environment. If a signing check reports
a missing secret, check both workflows and the environment before replacing the key.

Configure the `release` environment as follows:

- **Deployment branches and tags:** _Selected branches and tags_ → add the tag
  rule `antiburn-v*` and branch rule `main`. Manual builds run only on `main`.
- **Required reviewers:** optional. The draft-then-publish step is already a
  human gate; add reviewers here as well if you want the pause to happen
  _before_ the credentials are used rather than after.
- **Wait timer:** not needed.

Fork pull requests can never reach this: the release workflows have no
`pull_request` trigger at all, and their first job refuses to run unless
`github.repository` is this repository.

### 1.2 Secrets

Add these to the **`release` environment** (not to repository-wide secrets).
Placeholders below show the shape, never a real value.

| Secret                               | Required                  | What it is                                                                                                                | How to produce it                                                                                                                                                                                                                    |
| ------------------------------------ | ------------------------- | ------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `TAURI_SIGNING_PRIVATE_KEY`          | **Always**                | The updater's private signing key. Signs every updater bundle; the app verifies against the public half compiled into it. | `pnpm --filter @antiburn/desktop exec tauri signer generate -w "$HOME/antiburn.key"` (absolute path — a relative one lands in the working tree), then paste the contents of `antiburn.key`. Placeholder: `dW50cnVzdGVkIGNvbW1lbnQ6…` |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | If the key has one        | The passphrase for the above. Give the key a passphrase.                                                                  | Chosen when generating the key. Placeholder: `<passphrase>`                                                                                                                                                                          |
| `APPLE_CERTIFICATE`                  | For signed macOS builds   | Base64 of the **Developer ID Application** certificate and its private key, exported as `.p12`.                           | `base64 -i DeveloperID.p12 \| pbcopy`. Placeholder: `MIIM…`                                                                                                                                                                          |
| `APPLE_CERTIFICATE_PASSWORD`         | If the `.p12` has one     | The `.p12` export passphrase.                                                                                             | Chosen during export. Leave this secret unset when the export has no passphrase. Placeholder: `<passphrase>`                                                                                                                         |
| `APPLE_PROVISIONING_PROFILE`         | For signed macOS builds   | Base64 of the Developer ID profile for `ai.antiburn.desktop`, with Communication Notifications enabled.                   | Download `antiburn.provisionprofile` from Apple Developer, then run `base64 -i antiburn.provisionprofile \| pbcopy`.                                                                                                                 |
| `APPLE_ID`                           | For notarization          | The Apple ID that owns the notarization submission.                                                                       | Placeholder: `releases@example.org`                                                                                                                                                                                                  |
| `APPLE_PASSWORD`                     | For notarization          | An **app-specific password** for that Apple ID — never the account password.                                              | appleid.apple.com → Sign-In and Security → App-Specific Passwords. Placeholder: `abcd-efgh-ijkl-mnop`                                                                                                                                |
| `APPLE_TEAM_ID`                      | For notarization          | The ten-character Apple Developer team identifier.                                                                        | Apple Developer → Membership. Placeholder: `ABCDE12345`                                                                                                                                                                              |
| `ANTIBURN_ANALYTICS_URL`             | For official analytics    | The first-party analytics endpoint compiled into official builds.                                                         | Store the production HTTPS origin. Never commit it.                                                                                                                                                                                  |
| `ANTIBURN_ANALYTICS_OPERATOR`        | With the analytics URL    | The operator name shown in Settings → Privacy.                                                                            | `Cadence AI (Vic) Pty Ltd`                                                                                                                                                                                                           |

`GITHUB_TOKEN` is provided by Actions; it is not configured and must not be
replaced by a personal access token in the build and signing workflows. The
separate Homebrew publication workflow uses a tap-only PAT for its
cross-repository write; see [Homebrew publication](#homebrew-publication).

The workflow compiles Desktop with `distribution,analytics,cloud` and the
bundled CLI with `cloud` on every target. The local Cargo defaults omit Cloud.
Keep both analytics secrets unset until the privacy policy is ready. A missing
or invalid endpoint or operator leaves analytics unavailable.

**The updater key is not optional.** `build.yml` fails immediately if
`TAURI_SIGNING_PRIVATE_KEY` is absent, and it fails _before that_ if
`plugins.updater.pubkey` in `apps/desktop/src-tauri/tauri.conf.json` is still
empty. Both halves have to exist for an update to be verifiable, and an update
that cannot be verified is worse than no updater at all. See
[`updater-key-recovery.md`](updater-key-recovery.md) for custody.

#### Communication Notifications profile

The Focus-status API needs more than a Developer ID signature. The signed app
must carry a matching Developer ID provisioning profile that authorizes the
restricted `com.apple.developer.usernotifications.communication` entitlement.

1. In Apple Developer, select the explicit App ID `ai.antiburn.desktop`.
2. Enable **Communication Notifications** and save the App ID.
3. Create a **Developer ID** provisioning profile for that App ID. Select the
   same Developer ID Application certificate stored in `APPLE_CERTIFICATE`.
4. Download it as `antiburn.provisionprofile`.
5. Store it in the `release` environment:

   ```bash
   base64 -i antiburn.provisionprofile | gh secret set \
     --env release APPLE_PROVISIONING_PROFILE --repo antiburn/antiburn
   ```

Regenerate the profile after the App ID capability or signing certificate
changes. Never commit it. The release workflow checks its team, application
identifier, capability, distribution type, and expiration before embedding it.

### 1.3 Azure Windows signing and variables

Windows uses **Azure Artifact Signing Basic**, an Organization / Public identity
validation, and a **Public Trust** certificate profile. Microsoft added Australian
organization eligibility on 2026-07-23. The legal publisher is
`Cadence AI (Vic) Pty Ltd`. The East US service endpoint is
`https://eus.codesigning.azure.net`; the company can be Australian even though
the signing service is hosted in another region.

Basic includes 5,000 signatures per month at a published USD 9.99/month before
tax. Each file signed consumes a signature. Tauri signs the app, NSIS plugin
copies, uninstaller, and installer, so each release target uses several
signatures. The Windows signing probe adds one signature per target and verifies
live authentication before the full compile. Check current [pricing](https://azure.microsoft.com/pricing/details/artifact-signing/)
before changing the subscription.

Add these as **environment variables** under Settings → Environments → `release`:

| Variable | Value |
| --- | --- |
| `AZURE_CLIENT_ID` | Application (client) ID of the dedicated Entra signing application |
| `AZURE_TENANT_ID` | Entra tenant ID that owns the signing subscription |
| `AZURE_SUBSCRIPTION_ID` | Subscription ID containing the signing account |
| `AZURE_SIGNING_ENDPOINT` | Region-specific HTTPS signing endpoint |
| `AZURE_SIGNING_ACCOUNT_NAME` | Artifact Signing account name |
| `AZURE_SIGNING_CERTIFICATE_PROFILE_NAME` | Public Trust certificate profile name |

These are configuration identifiers, not private keys. No PFX, certificate
password, or client secret is used. All six variables are required for signed
Windows releases.

#### Azure identity and GitHub federation setup

1. Register `Microsoft.CodeSigning` in the paid Azure subscription. Create a
   Basic signing account in a supported region.
2. Give the human onboarding account `Artifact Signing Identity Verifier`
   access. Submit Organization / Public validation using the legal business
   details and complete the representative identity checks. Wait for
   **Completed**, then create a **Public Trust** certificate profile with
   Program Type **None**.
3. Create a single-tenant Entra app registration for Windows release signing.
   Under Certificates & secrets → Federated credentials, add a GitHub credential
   for organization `antiburn`, repository `antiburn`, entity type **Environment**,
   and environment `release`.
4. Confirm issuer `https://token.actions.githubusercontent.com`, subject
   `repo:antiburn/antiburn:environment:release`, and audience
   `api://AzureADTokenExchange`.
5. Assign the app's service principal `Artifact Signing Certificate Profile Signer`
   at the certificate-profile scope, not subscription Owner. For example:

   ```bash
   az role assignment create \
     --assignee-object-id "<service-principal-object-id>" \
     --assignee-principal-type ServicePrincipal \
     --role "Artifact Signing Certificate Profile Signer" \
     --scope "/subscriptions/<subscription-id>/resourceGroups/<resource-group>/providers/Microsoft.CodeSigning/codeSigningAccounts/<account>/certificateProfiles/<profile>"
   ```

6. Configure the six GitHub environment variables and keep the environment's
   `antiburn-v*` tag and `main` branch restrictions. Azure login uses OIDC through
   the CLI. The
   signing client excludes all credential types except Azure CLI.

The build matrix has `id-token: write`. Only Windows builds log in to Azure.
All six builds require source verification and the protected environment.
Installer tests have no signing identity.

Follow Microsoft's [setup guide](https://learn.microsoft.com/azure/artifact-signing/quickstart)
and [role guide](https://learn.microsoft.com/azure/artifact-signing/tutorial-assign-roles)
when renewing identity validation or recreating the resources. Check the Azure
portal for validation expiry and renew it before it expires. Microsoft rotates
the three-day signing certificates; do not pin a leaf certificate thumbprint.

#### Toolchain and signing order

`scripts/setup-windows-signing.ps1` downloads hash-verified, pinned Windows SDK
BuildTools 10.0.26100.4188, Artifact Signing Client 1.0.128, and the x64 .NET
8.0.31 runtime. The x64 SignTool and client DLL run natively on x64 and through
x64 emulation on the existing `windows-11-arm` runner. The official Artifact
Signing GitHub action does not support ARM runners, so this integration uses
Microsoft's documented SignTool interface instead.

Validate checks the x64 runtime and SignTool on Windows x64 only. Both tagged
and manual application releases run these installer checks on Windows x64 and
ARM64 without credentials. This check does not prove live client authentication
or signing: the signed prerelease must prove the full path on both targets before
production acceptance. If ARM64 signing fails, stop the release and investigate;
do not drop that target or publish an unsigned substitute.

The temporary Tauri `bundle.windows.signCommand` overlay calls
`scripts/windows-signing.ps1` with each file as a separate argument. It signs
with SHA-256 and the RFC 3161 service `http://timestamp.acs.microsoft.com`, verifies
the signature, and requires the full expected publisher subject and a timestamp.
Tauri calls this hook for the app and NSIS contents before producing the final
installer and its updater signature. Never sign an installer again after its
detached updater signature, checksum, or provenance is generated.

The build rejects SignTool warnings and errors. Final verification checks the
NSIS installer, silently installs it into a runner temporary directory, and
checks the installed executable and uninstaller before uninstalling. Tauri
restores its unsigned raw build executable after packaging, so checking that
file would reject a correctly signed installer. A valid timestamp lets
signatures remain valid after leaf expiry;
the verifier uses Windows trust validation rather than rejecting every expired
leaf certificate.

If signing fails, check the logged error, OIDC subject, profile-level signer
role, matching endpoint region, and identity validation status. A wrong role or
endpoint commonly produces 403. Do not change the role to Owner or add a secret
fallback. Runtime or DLL-load errors require checking the pinned x64 toolchain
and its `DOTNET_ROOT` configuration, especially on ARM64.

#### Required Windows signing

Both Windows targets require Azure Authenticode signing. Missing configuration,
signing failures, or failed verification stop the build. The former
`ALLOW_UNSIGNED_WINDOWS` waiver is removed and has no effect. macOS releases
require Developer ID signing and notarization.

#### Enabling Windows installer signature enforcement

The PowerShell bootstrap installer requires SHA-256 verification today but permits
unsigned Windows packages. Activate strict bootstrap verification after the
first signed production release passes Windows acceptance and becomes latest:

1. Rehearse both Windows targets with the configured Azure signing profile.
2. Confirm both inventory entries use `authenticode`; unsigned Windows builds
   are no longer permitted.
3. Extend `Assert-InstallerIntegrity` in the root `install.ps1` with
   `Get-AuthenticodeSignature`. Require `Valid` status and the expected antiburn
   publisher identity.
4. Add tests for a missing signature, a wrong publisher, an invalid chain, and an
   expired leaf certificate with and without a valid timestamp to
   `scripts/install-ps1.test.ps1`.
5. Remove the unsigned-installer warning from `install.ps1` and the README only
   after a signed release passes the Windows acceptance check.

Do not merge strict bootstrap enforcement while latest still points at an
unsigned release. That would stop the public install command from working.
Decide how explicit requests for historical unsigned versions are handled, and
document any rejection clearly. Keep current unsigned warnings accurate until
the signed release is available. Authenticode signing does not guarantee that
SmartScreen warnings disappear; Microsoft no longer promises an EV bypass.

### 1.4 Tag protection

The tag is what authorizes a signed build, so it needs to be at least as
protected as the default branch. Settings → Rules → Rulesets → **New tag
ruleset**:

- Target tags: `antiburn-v*` and `antiburn-local-v*`
- **Restrict creations** — bypass list: the maintainers who cut releases
- **Restrict updates** and **Restrict deletions** — no bypass. A published tag
  never moves and is never deleted.

Also confirm, under Settings → Actions → General:

- Workflow permissions: **Read repository contents and packages permissions**
  (each workflow escalates per job where it genuinely needs to)
- **Require approval for all external contributors** before running workflows

### 1.5 Branch protection and required checks

Cut releases from `main`. Application Release checks that the tagged commit
belongs to the history of protected `main`. Manual builds require the `main`
branch. Both build the event commit even if `main` advances. Neither waits
for Validate or reads its results, artifacts, or cache.

`main` requires signed commits, a pull request with one approval, approval of
the latest push, and an up-to-date `Finalise validation` check. It blocks force-pushes
and deletion. Repository rules are managed in GitHub rather than duplicated in
the source tree. The aggregate check is deliberately stable while its platform
jobs remain free to run or skip according to the semantic diff classifier.

Only engine Release requires a successful
`push` run of `.github/workflows/ci.yml` on `main` for the exact tag commit.
A pull request, scheduled run, manual run or run for another commit cannot
replace it.

### 1.6 Attestations

Build provenance is recorded with `actions/attest-build-provenance`, which needs
`id-token: write` and `attestations: write`. Only the assemble job has
`attestations: write`; the build job also needs `id-token: write` for Azure login.
Public repositories get attestations for free; nothing else needs enabling.

---

## Part 2 — Cutting an application release

### Manual full-matrix build

Run the same signed packaging pipeline without creating a tag or GitHub Release:

```bash
gh workflow run release-app.yml --ref main -f version=0.9.0
```

The version input is required and can be an existing version or a supported
prerelease such as `0.10.0-rc.1`. The workflow applies it only in runner checkouts
to all application manifests and lockfile entries. It runs all six
desktop targets, SBOMs, dependency and advisory checks,
installer tests, updater signing, platform signature checks, checksum assembly,
and provenance. Artifact and installer names are the
same as tag builds. Download individual platform artifacts or the assembled
`release` artifact from the Actions run.

Manual builds require release credentials. They do not require a matching
engine release tag or a changelog entry. `BUILD-INFO.json` records the source
SHA, version, event, and engine tree identity. Tag builds retain engine-release
and changelog checks.

Only tag pushes can reach the GitHub Releases write job. A manual build cannot
create or update a release or change Latest. The assembled `latest.json` retains
the normal version-based release URLs for packaging validation; the workflow
does not host those newly built files at those URLs. Use the Actions artifacts
for manual acceptance, not the published update endpoint.

Signing and notarization consume the existing service quotas. Installing a
manual build with the same version uses the regular app identity and paths;
perform acceptance on the intended Windows test systems.

Linux packaging pins both architecture assets from retained linuxdeploy release
`1-alpha-20251107-1` by asset ID and SHA-256. Do not pin the moving `continuous`
release: upstream replaces its assets and deletes their old IDs. Keep the
post-build host-Wayland boundary check when changing this tool.

### 2.1 Decide the version

Semantic versioning against what a reader experiences. A pre-release version
(`1.2.0-rc.1`) is allowed everywhere and is the supported way to do a full
rehearsal: it produces a real signed draft that is never marked as the latest
release, and a draft can simply be deleted afterwards.

### 2.2 Bump every manifest, in one commit

Four files state the version and all four must agree, or the tag is refused:

```text
apps/desktop/package.json                  "version"
apps/desktop/src-tauri/tauri.conf.json     "version"
apps/desktop/src-tauri/Cargo.toml          [package] version
Cargo.lock                                the `antiburn` package entry
```

Refresh the root lockfile after editing the manifest:

```bash
cargo update --package antiburn
```

If `cargo update` also moves unrelated entries in a lockfile, edit only the
version line by hand instead. Do not pass `--offline`: it resolves from the
local cache and moves unrelated entries.

Check the whole set locally before pushing anything:

```bash
cargo fetch --locked
node scripts/verify-release-version.mjs app antiburn-v<version>
node scripts/verify-app-engine-release.mjs
```

The second check proves that the complete in-tree `antiburn-local` crate is
identical to the annotated `antiburn-local-v<version>` tag named by its own
manifest, that the tag is an ancestor of the application commit, and that the
root lockfile records the same engine version. The standalone engine must also
resolve the same dependencies at both commits. If the engine source or its
standalone dependencies changed, release the engine first.

### 2.3 Write the release notes

Add a section to [`CHANGELOG.md`](../../CHANGELOG.md):

```markdown
## [1.2.0] - 2026-09-01
```

That section _is_ the release notes, the body of the in-app update prompt, and
the `notes` field of `latest.json`. Write it for somebody who is deciding
whether to install this. Internal refactors, CI changes, and documentation
nobody acts on stay out.

### 2.4 Open a pull request, get it reviewed, merge it

Merge the reviewed version bump and changelog through the usual pull request
checks. For an app version bump, Validate runs Desktop and CLI Cloud tests on
Linux, macOS and Windows x64. All Windows checks in Validate use x64 only,
including installer checks and scheduled or manual runs. Release does not
repeat the Cloud tests.

### 2.5 Tag the merged commit and push the tag

```bash
git checkout main && git pull
git tag -a antiburn-v1.2.0 -m "antiburn 1.2.0"
git push origin antiburn-v1.2.0
```

Annotated tags, always: a tag is a claim and it should carry an author. Push the
tag only after the commit is on `main`.

### 2.6 What the workflow then does

1. Release verifies main ancestry, version files, engine source and dependencies,
   updater configuration, and release notes.
2. Build packages and signs macOS, Windows, and Linux for ARM64 and x64. Each
   target produces installers, an updater bundle, a detached signature, and a
   fragment of `latest.json`. Signing jobs build without a shared Cargo cache.
   A missing cache needs no repair. Cargo fetches the locked dependencies.
3. In parallel, Release generates the Desktop, CLI, and frontend inventories,
   checks licenses, bans, advisories, and notices, and tests the POSIX installer
   on Linux and the PowerShell installer on both Windows x64 and ARM64.
   The CLI inventory uses a separate workspace to exclude Desktop features.
   Cargo trims the root lockfile offline. Release rejects unreviewed packages
   and fails if CycloneDX changes either Rust lockfile.
4. Assembly requires all six builds and all release checks to pass. It adds
   `install.sh` and `install.ps1`, merges the updater fragments, checks platform
   keys, immutable URLs, assets, signatures, signing modes, and `SHA256SUMS`,
   attests provenance, and uploads the `release` artifact.
5. For a tag push, Release creates or updates the draft with those assets.

To measure release time, record the time from tag push to the first build and
from tag push to the draft separately. Include runner queue time in both.

### 2.7 Review the draft

The workflow summary lists the signing mode for each target and the complete
checksum table. Before the draft exists, the
workflow has already required the six platform keys, immutable URLs, matching
detached signatures, present assets, and a successful `sha256sum --check`.
Those are machine gates, not boxes for a person to repeat.

Windows ships `antiburn_<version>_x64-setup.exe` and
`antiburn_<version>_arm64-setup.exe`. The ARM64 job uses the native
`windows-11-arm` runner and the `aarch64-pc-windows-msvc` Rust target.
`install.ps1` reads `Win32_Processor.Architecture` to select the package even
when PowerShell runs under emulation. The updater uses `windows-x86_64` and
`windows-aarch64` respectively. The NSIS installer runs under x86 emulation
on ARM64; the installed application runs natively.

Open the draft release and perform the checks that need a real reader or
installed operating system:

The debug updater simulator described in
[`docs/debugging.md`](../debugging.md#test-the-updater-interface) helps with UI
work, but it does not replace these signed-artifact checks.

- [ ] **It installs and runs.** On each platform you can reach: install from the
      downloaded installer, launch it, confirm the tray item appears, open the
      popover, and check that Settings → About shows the new version. On macOS,
      confirm it opens without a Gatekeeper prompt (which is what notarization
      buys); on Windows, note whether SmartScreen warns.
      Check both Windows architectures, including an ARM64 install from
      Windows PowerShell 5.1 and an emulated x64 PowerShell 7 session.
- [ ] **Workspace sync requires approval.** On all six targets, use disposable
      profiles and synthetic sessions. Test a clean install and an upgrade
      with local sessions. Confirm that Sessions works offline and the
      installed CLI accepts `workspaces --help`. Reconnect, open
      **Settings > Sessions**, select **Sign in with GitHub** and finish
      in the browser. Confirm that Desktop connects without a separate
      approval step. Check for session uploads before and after
      sign-in. Expect none. Choose a folder and a personal or team workspace.
      Confirm sync. Check that the synthetic session appears in that workspace
      and that an unrelated folder stays local. With Desktop running, use
      `antiburn workspaces --json` to find the workspace ID. Run
      `antiburn search "synthetic marker" --source cloud --workspace <id> --json`
      with a unique phrase from the session. Confirm the CLI finds the upload.
      Upgrade a signed-in profile and verify that the folder destinations
      and paused or active state persist. See [CLI acceptance](../cli-installation.md#repeatable-acceptance-runsheet).
- [ ] **Windows publisher and timestamps verify.** Dot-source
      `scripts/windows-signing.ps1` and call `Assert-WindowsSignature -FilePath`
      for the downloaded installer, installed `antiburn.exe`, and installed
      uninstaller on both architectures. All must have valid Authenticode,
      the expected company subject, and timestamps. Test uninstall as well.
      Download through a browser on clean supported Windows systems to retain
      Mark of the Web, and record SmartScreen behavior separately from signature
      validity.
- [ ] **The previous version can update to this one.** The real test of a
      release: install the previous version, point it at the draft only after
      publishing (drafts are not reachable), or rehearse with a pre-release tag.
      On macOS and Linux AppImage, leave the popover closed and confirm the app
      downloads, installs, and restarts without approval. Confirm About shows the
      new version after restart. On Windows, confirm the passive NSIS installer
      exits and relaunches the updated application. The Debian package is
      install-only and must report that in-app updates are unavailable.
- [ ] **Updater failures stay safe and visible.** In a release rehearsal, interrupt
      one download and serve one bundle with a bad updater signature. Each attempt
      must end in a visible install failure with a retry action. The bad bundle must
      not replace the installed application.
- [ ] **"Set as the latest release" is checked.** The application's updater
      reads `releases/latest/download/latest.json`; if this release is not the
      latest one, nobody is offered the update. The workflow sets this already —
      confirm it survived.
- [ ] **The release notes and signing modes tell the truth.** Read the notes and
      compare any Gatekeeper or SmartScreen behavior with the workflow summary.
- [ ] **The bootstrap scripts install this release.** Run `install.sh` on macOS
      and Linux and `install.ps1` on Windows. Run each script twice and confirm
      the second run replaces or upgrades the same installation. Interrupt one
      package download and confirm the installed version does not change.
- [ ] **Provenance verifies where available:**
      `gh attestation verify <asset> --repo antiburn/antiburn`.

### 2.8 Publish

Press **Publish release**. That is the whole publication step, and it is
deliberately a person's action.

### 2.9 Verify after publishing

For a prerelease, verify that Latest still points to the previous stable
desktop release. Skip the stable release checks below.

For a stable desktop release, confirm that
[Update Homebrew tap](../../.github/workflows/update-homebrew-tap.yml)
succeeds and that the tap's own native macOS CI passes. A failed tap update
does not unpublish the desktop release.

```bash
curl -sSL https://github.com/antiburn/antiburn/releases/latest/download/latest.json | jq .
curl -fsSL https://github.com/antiburn/antiburn/releases/latest/download/install.sh | sh -s -- --help
curl -fsSL https://github.com/antiburn/antiburn/releases/latest/download/install.ps1 > /dev/null
```

The `version` must be the one just published and the URLs must point at its tag.
Then open an installed copy of the previous version and use Settings → About →
Check for updates. It should report the new version and complete the install and
restart flow described above.

If anything here is wrong, **do not fix the assets**. Go to
[`rollback.md`](rollback.md).

---

## Part 3 — Cutting an engine release

The engine is consumed as a Git dependency pinned to a tag; there is no
crates.io publish. The release is a reviewable source snapshot with a checksum
and a provenance record.

The desktop path-depends on the in-tree engine while developing, but an
application release requires an exact engine subtree match and the same
standalone dependency resolution as the annotated engine tag. Release the
changed engine before tagging the app, including the first app release after
moving the engine into the root workspace.

1. Bump `version` in `crates/antiburn-local/Cargo.toml`. Update only the
   `antiburn-local` version in both `Cargo.lock` and
   `crates/antiburn-local/tests/sqlite-compat/Cargo.lock`. The SQLite consumer
   resolves dependencies separately. Add a section to
   `crates/antiburn-local/CHANGELOG.md`. Check the result with
   `node scripts/verify-release-version.mjs engine antiburn-local-v<version>`.
2. After review and merge, check out the release commit on `main`. Create an
   annotated tag and push it. Replace `1.2.3` with the engine version.

   ```sh
   git tag -a antiburn-local-v1.2.3 -m "antiburn-local 1.2.3"
   git push origin refs/tags/antiburn-local-v1.2.3
   ```

   Release rejects lightweight tags and tags that point to another commit.
   If you pushed a lightweight tag, cut a new version. Never move a tag.
3. The workflow requires the successful main push run for the exact tag SHA
   and passing `cargo deny` bans, licenses, and advisories checks for the
   engine and `pnpm notices:check`. It packages a deterministic source tarball
   with `LICENSE`, `NOTICE`,
   `THIRD_PARTY_NOTICES`, the pricing and OpenCode test fixtures, and three
   coverage documents under `docs/`: `check-coverage.md`, `session-coverage.md`,
   and `support.md`. The archive adds a standalone workspace and relative
   SQLite patch to the engine manifest. Cargo trims the reviewed root lockfile
   offline. Packaging rejects unreviewed dependencies and Tauri. Release tests
   the extracted archive outside the checkout, generates its CycloneDX inventory
   there, and uploads the assets with checksums. Packaging has read-only
   repository access. A separate job verifies the downloaded assets, attests
   provenance, and creates the draft.
   The catalog parity test runs in repository CI and depends on the plugin
   checkout. The source tarball excludes that test.
4. Review the draft: verify its checksum and provenance, inspect its contents,
   and read the release notes. The workflow already tests the extracted archive.
   To reproduce that gate locally, extract into an empty directory, enter
   `antiburn-local-<version>`, then run `cargo fetch --locked`,
   `cargo nextest run --locked --offline`, and `cargo test --doc --locked --offline`.
   Coverage tests read the bundled `docs/` files and fail on missing inputs.

5. Publish. **Leave "Set as the latest release" unchecked** — the workflow
   already sets `--latest=false`, and for good reason: "latest" is a property of
   the repository, and the application's updater reads
   `releases/latest/download/latest.json`. An engine release wearing that badge
   would point every installed copy of the app at a release that has no such
   file.

### How consumers pin the engine

A consumer depends on the crate by pinning the full commit SHA of a released
tag — the SHA, not the tag name, is the contract, and restoring the previous
SHA is the supported rollback:

```toml
antiburn-local = { git = "https://github.com/antiburn/antiburn", rev = "<full-sha>" } # antiburn-local-v<version>
```

The consumer's workspace root must also select the vendored SQLite security
backport at the same SHA:

```toml
[patch.crates-io]
libsqlite3-sys = { git = "https://github.com/antiburn/antiburn", rev = "<full-sha>" }
```

Cargo ignores dependency-local patches. Updating only the engine SHA leaves
consumers exposed to RUSTSEC-2026-0459. See the
[backport notes](../../crates/antiburn-local/vendor/libsqlite3-sys/BACKPORT.md)
for source-archive consumers, verification, and external-library exceptions.

---

## Homebrew publication

The macOS cask lives in the public
[`antiburn/homebrew-tap`](https://github.com/antiburn/homebrew-tap) repository.
Use `brew install --cask antiburn/tap/antiburn`. The tap supports stable desktop
releases only; an upstream `homebrew/cask` submission is not required.

[`update-homebrew-tap.yml`](../../.github/workflows/update-homebrew-tap.yml)
updates the cask only when a stable desktop release is published. Drafts,
prereleases, engine releases and manual builds do not update the tap. There
is no manual dispatch for the tap workflow. It reads the published release and its
`SHA256SUMS`, requires both macOS DMGs, updates only the cask version and two
hashes, and runs Homebrew style and online strict audit before pushing a
signed-off version-bump commit. The tap's push CI then tests both native macOS
architectures. The build and signing workflow still stops at a draft.

Updates are serialized. An identical rerun is a no-op. Older versions and
changed hashes for an existing version fail. Policy changes to the cask need
normal review; the updater does not rewrite them. Published assets never change.

### Tap credential

Store a fine-grained PAT as repository Actions secret `HOMEBREW_TAP_TOKEN` in
`antiburn/antiburn`. Select resource owner `antiburn`, only repository
`homebrew-tap`, and Contents read/write. Metadata read access is automatic.
Do not grant Workflows or Administration permissions. Complete organization
approval if required. The normal product `GITHUB_TOKEN` reads release data;
the PAT authenticates only the tap checkout and push.

```sh
gh secret set HOMEBREW_TAP_TOKEN --repo antiburn/antiburn
```

Use the interactive prompt. Keep the token owner, expiration, and renewal
reminder in the maintainer's private credential record. On rotation, replace the
secret, verify tap access, and revoke the old token. Never log the value.

Validate runs the updater unit tests for pull requests that change the updater.
These tests do not need the tap secret.

### Retry a failed cask update

Find the failed **Update Homebrew tap** run for the original published stable
desktop release. Fix the cause, then rerun its failed jobs. Replace `<run-id>`
with the ID of that run.

```sh
gh run rerun <run-id> --failed --repo antiburn/antiburn
```

Inspect the Actions result, the cask version/hashes, and the tap's CI result.
If access fails, check the token's expiration, approval, permissions, and tap
branch rules. If a maintainer changed the tap concurrently, rerun against its
latest state. Do not force-push or downgrade the tap.

A failed tap update leaves the desktop release available through curl and
manual downloads. Do not rebuild or
unpublish the product release to repair the tap.

## When a run fails

| Failure                              | What it means                                                     | What to do                                                                                                                                                                                                                                                                                                                                         |
| ------------------------------------ | ----------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `verify` rejects the tag             | A manifest, the lockfile, or the changelog disagrees with the tag | Fix on `main`, delete the _unpublished_ tag, re-tag. Deleting a tag that was never published is fine; deleting a published one is not. Deleting any release tag requires an admin to temporarily disable the tag-immutability ruleset (Settings → Rules → Rulesets), then re-enable it immediately after re-tagging — that friction is deliberate. |
| Engine `trusted-main-ci` fails or times out | The exact tag SHA has no successful main push run                 | For a transient failure, re-run CI for that exact SHA, wait for success, then re-run the release workflow. For a code failure, fix it on `main` and cut a new version and tag; never move the failed tag to the corrected commit. Do not substitute a PR run.                                                                                      |
| A `build` job fails                  | Usually a credential or a platform toolchain                      | Fix, then re-run the failed jobs. The draft is rebuilt idempotently.                                                                                                                                                                                                                                                                               |
| `dependency-checks` fails            | A banned crate, a license, a new RustSec advisory, or stale notices | Read the `cargo deny` output. Fix on `main` (update or replace the crate, or record a reviewed exception in `deny.toml`), then cut a new version and tag. Do not move the tag. |
| `installer-tests` fails              | An installer script or a test runner image changed                | For a runner problem, re-run the failed job. For a script defect, fix it on `main`, then cut a new version and tag.                                                                                                                                                                              |
| `draft` refuses: "already published" | The tag has a published release                                   | Stop. This is the immutability rule doing its job — go to [`rollback.md`](rollback.md).                                                                                                                                                                                                                                                            |

Re-running the workflow on an existing **draft** re-uploads every asset with
`--clobber`, which is safe and expected. It refuses outright to touch a
published one.

## What is never done

- Replacing, deleting, or re-uploading an asset on a published release.
- Deleting or moving a published tag.
- Publishing by hand from a local build. Every published artifact comes from a
  tagged run of these workflows, which is what the provenance attestation
  actually attests to.
- Signing with anything but the credentials in the `release` environment.
  `ALLOW_UNSIGNED_WINDOWS` uses no signing identity; it does not make an
  identity claim from outside the environment.
