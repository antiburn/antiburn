# Shipping a security fix

Use this guide for client security releases. See
[`SECURITY.md`](../../SECURITY.md) for reporting instructions.

If a signing key or a published artifact may be in someone else's hands, this is
not the runbook — start at
[`compromised-release.md`](compromised-release.md).

## Receiving a report

Keep reports private. Acknowledge each report within two business days,
even if you are still investigating. Ask how the reporter wants credit.

Send Cloud reports and credit preferences privately to the Cloud maintainers.
They update the reporter on progress, confirm when they deploy a fix, and
honor the reporter's credit preferences in any public notice.

For Desktop and CLI reports, coordinate the fix in a private GitHub security
advisory.

1. Try to reproduce the problem. Tell the reporter what you found and ask for
   any missing details.
2. **Decide the severity in terms of this application.** Compare the report
   with [expected network activity](../../SECURITY.md#expected-network-activity).
   Check for:
   - uploads without approval or to the wrong workspace;
   - anything that causes network egress from `antiburn-local`, which is
     supposed to have none;
   - discovery escaping its documented provider roots, following a symlink out
     of an approved root, or writing to a provider-owned store;
   - a credential or token read for one purpose ending up logged, cached
     beyond that purpose, or sent anywhere but its issuing provider;
   - transcript content leaving app-controlled local storage, reaching logs,
     or appearing in an export that did not ask;
   - anything reachable through the updater, which is the one channel that can
     cause code to run on someone else's machine.

## Fixing it in private

Develop, test, and review the fix in the private fork of the GitHub advisory.
Prepare the version bump, changelog, and advisory there. Coordinate the
release with the reporter. The first public commit or pull request can reveal
the fault before users can install the fix. Wait until the release team is
ready before making the change public.

Keep the fix as small as the fault. A security release is the worst possible
place to also land a refactor: the reviewers are working under time pressure and
the reader has to take the whole thing.

Write a test that fails without the fix. Test the behavior at the narrowest
stable interface. A boundary that was crossed once had a gap in it, and the
test closes the gap rather than only covering the patch.

For analytics reports, check the event schema and the send conditions in
`apps/desktop/src-tauri/src/analytics`. Look for fields outside the schema,
requests to an endpoint the build did not specify, or requests before setup
or while analytics is off.

## Releasing it

Follow the [release guide](release.md).

1. **Version.** Bump the patch version of the latest Desktop and CLI release.
2. **Notes.** Use a neutral entry such as "This update fixes a bug" in
   `CHANGELOG.md`. The workflow copies it into the release notes and updater
   metadata. Draft the full notes privately. Explain the impact and what
   users should do. Omit exploit details.
3. **Public review and merge.** Before opening the public pull request,
   confirm that reviewers and a maintainer who can tag and publish are
   available, CI and signing are operational, and the team can stay through
   publication. Wait if any of these conditions are missing. Keep the pull
   request description and commit messages neutral. Use the required review
   process and confirm readiness again before merging to `main`.
4. **Build.** Push an annotated release tag for the merged commit. Before
   signing, the release workflow waits for successful `main` push CI on that
   exact commit. Pull request CI cannot replace it.
5. **Publish.** Monitor the checks and builds. Resolve failures before
   proceeding. Verify the draft and publish the release promptly to limit
   the time users must wait for the fix after the code becomes public.

## Publishing the advisory

Verify that users can download the signed release before publishing the
GitHub advisory. Include:

- affected versions and the fixed version;
- what an affected reader is exposed to, stated plainly;
- how to tell whether they are affected, if that is knowable;
- the fix — normally "update to X.Y.Z";
- credit for the reporter unless they asked to remain anonymous or declined credit.

Add the full notes and advisory ID to the GitHub release description and,
through a follow-up pull request, to `CHANGELOG.md`. Credit the reporter
unless they asked otherwise. Leave the published tag and files, including
`latest.json`, unchanged.

Then, if the fault reached a shipped release, mention it in the following
release's notes as well. Readers who skipped a version still need to know.

## What is never done

- A silent fix. If a shipped version was vulnerable, the advisory is published
  even when the fault was found internally and never reported.
- Publishing the advisory before users can install the fix.
- Asking a reporter to sign anything, or offering payment in exchange for
  silence.
- Shipping a security fix in a release that also carries unrelated risk.
