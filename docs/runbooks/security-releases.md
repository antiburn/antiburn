# Shipping a security fix

Use this guide for client security releases. See
[`SECURITY.md`](../../SECURITY.md) for reporting instructions.

If a signing key or a published artifact may be in someone else's hands, this is
not the runbook — start at
[`compromised-release.md`](compromised-release.md).

## Receiving a report

Reports arrive by email or through the private GitHub form. Keep reports
private. Send Cloud service reports to the Cloud maintainers. For client
reports, use a private GitHub security advisory to coordinate the fix.

1. **Acknowledge within a day**, even if the answer is "we are still reading
   it". A reporter who hears nothing assumes nothing is happening and starts
   thinking about disclosure.
2. **Reproduce it**, and say whether you could. A report you cannot reproduce is
   not a report you can dismiss — ask for the missing detail.
3. **Decide the severity in terms of this application.** Compare the report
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

1. **Version.** A patch bump on the supported line. Security fixes target the
   latest release, as `SECURITY.md` states — antiburn does not maintain
   long-term branches, so "backporting" means telling people to move to the
   current version.
2. **Notes.** Say what the fault allowed, in the reader's terms, and what to do.
   Credit the reporter by name unless they asked otherwise. Include the advisory
   identifier once it exists. Do not include the exploit.
3. **Public review and merge.** Use the required pull request and review
   process to merge the fix and release metadata to `main`. Keep the report
   and exploit details private.
4. **Build.** Push an annotated release tag for the merged commit. Before
   signing, the release workflow waits for successful `main` push CI on that
   exact commit. Pull request CI cannot replace it.
5. **Publish.** Monitor the checks and builds. Resolve failures before
   proceeding. Verify the draft and publish the release promptly to limit
   the time users must wait for the fix after the code becomes public.

## Publishing the advisory

Publish the GitHub advisory once the release is out, not before. It should
carry:

- affected versions and the fixed version;
- what an affected reader is exposed to, stated plainly;
- how to tell whether they are affected, if that is knowable;
- the fix — normally "update to X.Y.Z";
- credit for the reporter unless they asked to remain anonymous or declined credit.

Then, if the fault reached a shipped release, mention it in the following
release's notes as well. Readers who skipped a version still need to know.

## What is never done

- A silent fix. If a shipped version was vulnerable, the advisory is published
  even when the fault was found internally and never reported.
- Publishing the advisory before users can install the fix.
- Asking a reporter to sign anything, or offering payment in exchange for
  silence.
- Shipping a security fix in a release that also carries unrelated risk.
