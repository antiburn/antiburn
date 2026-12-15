import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import test from "node:test";
import { isDeepStrictEqual } from "node:util";
import { gunzipSync } from "node:zlib";
import { inventory } from "./artifact-files.mjs";
import { assembleAgentIntegrations } from "./assemble-agent-integrations.mjs";

const root = resolve(import.meta.dirname, "..");
const desktop = "apps/desktop/src-tauri";

// Compare in memory. A test failure must not print unexpected names or values.
function checkInventory(actual, expected) {
  if (!isDeepStrictEqual(actual, expected)) {
    throw new Error(
      "Review the public client inventory before adding release files or contracts",
    );
  }
}

const publicFiles = [
  "apps/cli/skills/antiburn/SKILL.md",
  `${desktop}/resources/agent-integrations/README.md`,
  "docs/burn-check/schemas/burn-check.schema.json",
  "docs/cloud/capture-metadata.md",
  "docs/cloud/capture-metadata.schema.json",
  "docs/cloud/capture.md",
  "docs/cloud/codex.md",
  "docs/cloud/cursor.md",
  "docs/cloud/desktop-contract.md",
  "docs/cloud/onboarding.md",
  "docs/cloud/opencode.md",
  "docs/cloud/pi.md",
  "docs/cloud/sqlite-native.md",
  "fixtures/cloud/capture-v1/reference/main.capture-metadata.chunk-00000.gz",
  "fixtures/cloud/capture-v1/reference/main.capture.json",
  "fixtures/cloud/capture-v1/reference/main.transcript.chunk-00000.gz",
  "fixtures/cloud/opencode/reference/main.capture-metadata.chunk-00000.gz",
  "fixtures/cloud/opencode/reference/main.capture.json",
  "fixtures/cloud/opencode/reference/main.native-rows.chunk-00000.gz",
];

test("only public schemas, guides, reference captures and bundle inputs are tracked", () => {
  const files = execFileSync(
    "git",
    [
      "ls-files",
      "-z",
      "--",
      "apps/cli/skills",
      `${desktop}/resources/agent-integrations`,
      `${desktop}/cli-payload`,
      "docs/burn-check/schemas",
      "docs/cloud",
      "fixtures/cloud/*/reference/*",
    ],
    { cwd: root, encoding: "utf8" },
  );
  checkInventory(
    files.split("\0").filter(Boolean).sort(),
    publicFiles.toSorted(),
  );
  assert.throws(
    () =>
      checkInventory(
        [...publicFiles, "docs/cloud/example.schema.json"],
        publicFiles,
      ),
    /Review the public client inventory/,
  );
});

function parseJson(bytes) {
  try {
    return JSON.parse(bytes.toString("utf8"));
  } catch {
    throw new Error("Invalid JSON in a public client inventory input");
  }
}

// The schema and the reference captures can change together. Review their
// field names against a separate inventory, including both relationship forms.
const metadataFields = [
  "version",
  "agent",
  "source_format",
  "native_session_id",
  "native_agent_id",
  "source_agent_version",
  "version_observations",
  "version_scan_complete",
  "owned_version_complete",
  "relationship",
  "history_completeness",
  "sections",
];
const unknownRelationship = ["kind"];
const knownRelationship = ["kind", "parent_source_id", "proof"];
const nestedFields = {
  versionObservation: ["version", "ownership"],
  section: ["schema", "producer", "observation", "evidence", "data"],
  producer: ["name", "version"],
  sourcePosition: ["kind", "stream_id", "expanded_offset"],
  observedAt: ["kind", "unix_millis"],
  nativeStream: ["kind", "stream_id", "expanded_sha256"],
  localObservation: ["kind", "method", "data_sha256"],
};

function checkFields(object, fields) {
  checkInventory(Object.keys(object).sort(), fields.toSorted());
}

function checkSchema(schema) {
  checkFields(schema.properties, metadataFields);
  checkFields(schema.$defs, [
    "safeId",
    "dottedId",
    "sectionName",
    "runtimeVersion",
    "sha256",
    "relationship",
    ...Object.keys(nestedFields),
  ]);
  const variants = schema.$defs.relationship.oneOf;
  checkInventory(variants.length, 2);
  checkFields(variants[0].properties, unknownRelationship);
  checkFields(variants[1].properties, knownRelationship);
  for (const [name, fields] of Object.entries(nestedFields)) {
    checkFields(schema.$defs[name].properties, fields);
  }
}

// Section data is producer-defined. These fields belong to the synthetic
// reference captures only, not to every producer that uses the public schema.
const referenceData = {
  "antiburn.allowance-contribution": [
    "synthetic",
    "contribution_kind",
    "declared_contribution",
    "record_uuid",
    "source_fixture",
    "provider_allowance_claim",
  ],
  "antiburn.capture-checkout": [
    "checkout_label",
    "historical_checkout",
    "observation_scope",
    "synthetic",
    "worktree_label",
  ],
};

function checkMetadata(metadata, provider) {
  checkFields(metadata, metadataFields);
  checkFields(
    metadata.relationship,
    metadata.relationship.kind === "unknown"
      ? unknownRelationship
      : knownRelationship,
  );
  for (const observation of metadata.version_observations) {
    checkFields(observation, nestedFields.versionObservation);
  }
  checkFields(
    metadata.sections,
    provider === "capture-v1" ? Object.keys(referenceData) : [],
  );
  for (const [name, section] of Object.entries(metadata.sections)) {
    checkFields(section, nestedFields.section);
    checkFields(section.producer, nestedFields.producer);
    checkFields(
      section.observation,
      section.observation.kind === "source_position"
        ? nestedFields.sourcePosition
        : nestedFields.observedAt,
    );
    for (const evidence of section.evidence) {
      checkFields(
        evidence,
        evidence.kind === "native_stream"
          ? nestedFields.nativeStream
          : nestedFields.localObservation,
      );
    }
    checkFields(section.data, referenceData[name]);
  }
}

test("the metadata schema and captures use independently approved fields", async () => {
  const schema = parseJson(
    await readFile(join(root, "docs/cloud/capture-metadata.schema.json")),
  );
  checkSchema(schema);
  for (const provider of ["capture-v1", "opencode"]) {
    const chunk = await readFile(
      join(
        root,
        "fixtures/cloud",
        provider,
        "reference/main.capture-metadata.chunk-00000.gz",
      ),
    );
    const metadata = parseJson(gunzipSync(chunk));
    checkMetadata(metadata, provider);
    assert.throws(
      () => checkMetadata({ ...metadata, example: true }, provider),
      /Review the public client inventory/,
    );
    if (provider === "capture-v1") {
      schema.$defs.producer.properties.example = { type: "boolean" };
      metadata.sections["antiburn.capture-checkout"].producer.example = true;
      assert.throws(
        () => checkSchema(schema),
        /Review the public client inventory/,
      );
      assert.throws(
        () => checkMetadata(metadata, provider),
        /Review the public client inventory/,
      );
    }
  }
});

const resources = {
  "../../../LICENSE": "LICENSE",
  "../../../NOTICE": "NOTICE",
  "../../../THIRD_PARTY_NOTICES": "THIRD_PARTY_NOTICES",
  "resources/agent-integrations/": "agent-integrations/",
};

function checkBundle({ build, bundle }, frontend, files, macFiles) {
  checkInventory(build?.frontendDist, frontend);
  checkInventory(bundle.resources, files);
  checkInventory(bundle.externalBin, undefined);
  checkInventory(bundle.macOS?.files, macFiles);
  checkInventory(bundle.linux?.deb?.files, undefined);
}

test("Desktop release configs only bundle approved resources and the CLI", async () => {
  for (const [name, frontend, files, macFiles] of [
    ["tauri.conf.json", "../dist", resources],
    ["tauri.sidecar.conf.json", undefined, { "cli-payload/": "cli-payload/" }],
    [
      "tauri.release.conf.json",
      undefined,
      undefined,
      {
        "embedded.provisionprofile": "antiburn.provisionprofile",
      },
    ],
  ]) {
    const config = parseJson(await readFile(join(root, desktop, name)));
    checkBundle(config, frontend, files, macFiles);
  }
  const extra = {
    bundle: { resources: { ...resources, "example/": "example/" } },
  };
  assert.throws(
    () => checkBundle(extra, undefined, resources),
    /Review the public client inventory/,
  );
});

test("the built Desktop integration payload contains only runtime files", async (t) => {
  const scratch = join(root, ".agent-artifacts");
  await mkdir(scratch, { recursive: true });
  const stage = await mkdtemp(join(scratch, "client-inventory-"));
  t.after(() => rm(stage, { recursive: true, force: true }));
  const payload = join(stage, "payload");
  await assembleAgentIntegrations(payload);
  const files = ["LICENSE", "manifest.json", "pi/package.json"];
  for (const host of ["claude", "codex", "cursor", "opencode", "pi"]) {
    for (const module of [
      "core",
      "discovery",
      "probe",
      "session-checks",
      "session-checks-validation",
      "native-hook",
      "managed-connection",
    ]) {
      files.push(`${host}/lib/${module}.mjs`);
    }
    if (host === "pi" || host === "opencode") {
      const dir = host === "pi" ? "extensions" : "runtime";
      files.push(
        `${host}/${dir}/antiburn.mjs`,
        `${host}/${dir}/session-checks.mjs`,
      );
    } else {
      files.push(`${host}/hooks/session-check-hook.mjs`);
    }
  }
  checkInventory(await inventory(payload), files.sort());
});
