# Pi session capture

The [capture library](capture.md) preserves one Pi session file, including
every recorded branch. It checks the session ID in the first record and
in filenames that contain an ID. The host finds the file, verifies access and full-session
consent, and schedules library calls on a bounded blocking worker.

For a folder match, use the working directory in the session header. For
a repository match, the worker can also check [recorded tool calls and
results](#recorded-routing-evidence). A path in a prompt cannot prove either.

## Source identity and folder permission

`reopen_pi(path, expected_id, limits)` selects one absolute Pi session filename.
Pi uses `<timestamp>_<id>.jsonl` names. The part after the last underscore
must exactly match the expected ID. An ID at the end of a longer filename
component does not match. The caller must authorize the path as a Pi source.
The library does not search provider roots or distinguish other producers that
use the same layout.

The first physical line must be a complete JSON object with `type: "session"`
and the expected `id`. The line must fit within 64 KiB, including its newline.
The filename and later records cannot prove ownership. The file must be regular
with one hard link. No path component may be a symlink.

`Candidate::in_source_scope` binds `pi/<id>` to the caller's stable source
scope. `Candidate::project_evidence()` uses only the first header's `cwd`.
The encoded workspace directory, `parentSession` path, later CWDs, and paths in
tool arguments grant no project permission. A missing or invalid CWD leaves the
session ineligible for folder-selected capture. Apply `ProjectSelection::admit`
to test the recorded CWD against approved folder trees.

## Saved subagents

Use `Candidate::reopen_pi_child(path, expected_id, &parent, limits)` with
an independently discovered, unscoped Pi parent. Authorize both files for
local reads in the same source scope first. For a nested child, pass its
immediate launcher. Read `expected_id` from the child's own session header.
Check for duplicate IDs within the source scope before selection. Apply
folder consent to the child's own CWD. A parent approval grants no child access.

The reader supports these `pi-subagents` 0.91.0 layouts without loading the
extension. `stem` is the parent path without its final `.jsonl`.

- Fresh: `<stem>/<run>/run-<index>/session.jsonl`.
- Fork: `<stem>/forks/<run>/<timestamp>_<id>.jsonl`.

Desktop discovery and saved queue locators support only the layouts under
`stem`. For direct capture from a separately authorized directory in the
same source scope, use
`Candidate::reopen_configured_pi_child(path, expected_id, &parent, directory, limits)`.
The paths relative to `directory` are `<run>/run-<index>/session.jsonl`
and `<run>/forks/<run>/<timestamp>_<id>.jsonl`. Never use a recorded
`parentSession`, `sessionFile` or tool argument to locate or open a file.

Both files need a V3 header and unique entry IDs. The parent can have
branches. Each result must match a call in the last assistant batch on
its branch, with no intervening user message. Two results for the same
subagent call are ambiguous even on separate branches. A wait call must
descend from the launch result. A second launch for the same run or
conflicting claims for a saved file make the delegation ambiguous.
The child's `parentSession` must match the admitted parent file. An owned
assistant `subagent` call must have a matching tool result for the run.
The reader checks `details.results[].sessionFile` or a later matched
`subagent_wait` result in `details.completions[].results[]`. The reader
ignores launch and wait results marked `isError: true`. The saved file
must match exactly. A wait can omit the index. Parallel results can each
use index zero. Match the worker's `results[].runId` and `sessionFile`
when the batch has a different run ID. A parallel wait must identify the
launch batch and name the worker run listed at launch.

A fresh child shares no entry IDs with its parent. A delegated fork must
preserve the launch's ancestors in order, without sibling branches. The reader
checks each copied entry's ID, type and ancestry even if Pi rewrote the
content. The first owned entry follows the last copied entry. For a fresh
child, the first owned entry starts the journal. All later entries must
have new IDs and descend from the first owned entry. Activity includes
all owned branches and excludes the copied prefix. The native stream
keeps the prefix. Desktop discovery also checks that copied timestamps
precede the child header and owned timestamps do not. This keeps copied
usage out of the child's totals. An ordinary fork with `parentSession`
has no proved activity or delegation. If a launch, file or boundary cannot
be verified, defer child capture and retry after the evidence changes.
The parent remains eligible for independent capture.

Pi can repeat cumulative worker usage in a parent's wait results. Keep those
observations in the native transcript. Count the worker's own requests only
in its verified session. If that session is missing, its usage is unknown.
Do not add the repeated totals to the parent or report zero worker usage.

Each verification checks up to eight launch levels, 65,536 entries per
file and 4,096 owned tool calls in the immediate parent. The two file scans
share a 30-second deadline. Reopen after either file changes.

## Export and evidence limits

Capture pins the file generation before reservation. After reservation, capture
rechecks the pinned file's first header and any approved folder policy before
spooling bytes. A file change during capture interrupts it. If the spool has an
interrupted entry, cancel it before using a new capture ID for a later generation.

The `transcript` stream, with role `native_transcript` and schema `pi-jsonl`,
retains the full file within `Limits::source_bytes` (512 MiB by default).
It preserves physical order, all recorded branches, tool calls and results,
unknown fields, original line endings, and invalid or incomplete bytes after the
header. It does not select a branch, repair the body, or follow parent paths,
attachments, external files, or URLs.

The [metadata stream](capture-metadata.md) uses `agent: "pi"` and
`source_format: "PiJsonl"`. The first header supplies `native_session_id`.
Branch, message, and tool IDs do not prove independent worker IDs.
`native_agent_id` and `source_agent_version` are null. The header's numeric
`version` describes the session format, not a historical runtime.
`version_observations` stays empty and both version completeness flags are
false. `history_completeness` stays unknown. `relationship` stays unknown
unless the reader verifies a saved child. Then `kind` is `child`, `proof`
is `pi-subagents-v1` and `parent_source_id` is the scoped `pi/<parent-id>`.
The `pi.subagent` section uses schema `pi-subagents-v1`. Its data contains
`launch_entry_id`, `result_entry_id`, `run_id`, `inherited_entries` and
`session_file_sha256`. The digest is the lowercase hexadecimal SHA-256 of
the exact UTF-8 `sessionFile` string in the matched result. It distinguishes
parallel children without adding a path to the section.
The source position points to the first owned entry in `transcript`.
The evidence binds the full transcript digest.

Appending an owned entry changes the evidence digest and metadata fingerprint.
The delegation data can stay the same. Verify each digest against its own
transcript. A reader that requires identical unknown sections across captures
cannot merge these appends. Deploy a compatible reader before enabling Pi
child uploads. An integrity receipt alone does not prove publication.

The [synthetic capture fixture](../../crates/antiburn-cloud-capture/tests/fixtures/pi)
uses the header and branch shape from the
[pinned Pi V3 fixture contract](../../crates/antiburn-local/tests/fixtures/pi_characterization/README.md#core-retained-v3-contract).
Ordinary capture uses only header identity and CWD. Only the child reader
requires the delegation checks above.

## Recorded routing evidence

`Candidate::routing_evidence` can read a bounded Pi V3 journal without opening
the recorded checkout. It requires an exact session header and a linear chain
of unique entries. It joins each tool result to the exact earlier call in the
same call batch. A fork, broken chain, or unsupported source cannot prove routing.
The result includes the pinned file generation. Hosts must recheck the source
version and consent before they use saved evidence.

- A completed `bash` call for exactly `git remote -v` needs explicit success and
  complete Git output with one fetch URL for `origin`. It also needs a CWD
  recorded with the call batch that matches the session header. Push URLs and
  other remotes cannot prove origin. Conflicting or incomplete successful
  lookups leave origin unknown. Git can apply URL rewrites to the reported endpoint.
- Completed built-in `write` and `edit` calls need the exact success result
  for the recorded target. Relative targets also need a CWD recorded with the
  call batch that matches the session header. Pi can resume a session in another
  directory without changing the header. If the call has no CWD, only an
  absolute target can prove a write. Returned paths are lexical. They do not
  prove where a symlink led or what exists at the path now.
- A successful `git fetch <url>` with an explicit supported endpoint records
  the requested repository target. It cannot prove the checkout's origin.
  A remote nickname, package metadata, task link, or unbound shell text proves
  neither value.
- A successful `gh pr view <url> --json url` records a GitHub pull request
  target when the response contains the exact requested URL. The reader
  requires the full HTTPS URL with owner, repository, and pull request number.
  The link cannot prove the checkout's origin.

The reader follows the core Bash, write, and edit tool shapes in
[Pi commit `b79e4cc`](https://github.com/badlogic/pi-mono/tree/b79e4cc834970cca69daebffab7df1da7d1e52c4/packages/coding-agent/src/core/tools).
Stock Pi at that commit omits the call CWD, so checkout-origin lookups and
relative writes and edits stay unverified. Absolute targets and explicit
repository actions can still qualify with their own proof.
The journal does not authenticate the tool implementation or rule out custom
shell configuration. The reader does not execute Git or follow any link. None
of this evidence changes the existing project selection or grants upload consent.
Saved origin or write evidence without the verified call details cannot qualify
for an upload. The host can qualify the source again using a fresh read.
