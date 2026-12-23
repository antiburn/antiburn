import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { parse } from "yaml";

import {
  classify,
  membersFromMetadata,
  ownerOf,
  planOutputs,
  readMembers,
  routeChanges,
  withConsumers,
} from "./classify-ci-changes.mjs";

const members = readMembers();
const plan = (...files) => planOutputs(files, members);
const matrix = (output) => JSON.parse(output.rust_platforms);
function packages(output, host = "linux") {
  const row = matrix(output).find((row) => row.name === host);
  assert.ok(row, host);
  return [...row.args.matchAll(/-p (\S+)/g)].map((match) => match[1]);
}

function json(version, extra = {}) {
  return `${JSON.stringify({ name: "antiburn", version, ...extra }, null, 2)}\n`;
}

function cargoToml(version, dependency = "1") {
  return `[package]\nname = "antiburn"\nversion = "${version}"\n\n[dependencies]\nserde = "${dependency}"\n`;
}

function cargoLock(packageName, version, dependencyVersion = "1.0.0") {
  return `version = 4\n\n[[package]]\nname = "${packageName}"\nversion = "${version}"\ndependencies = [\n "serde",\n]\n\n[[package]]\nname = "serde"\nversion = "${dependencyVersion}"\n`;
}

const APP_RELEASE_FILES = [
  "CHANGELOG.md",
  "apps/desktop/package.json",
  "Cargo.lock",
  "apps/desktop/src-tauri/Cargo.toml",
  "apps/desktop/src-tauri/tauri.conf.json",
];

/** Every manifest of an app release bumped from `from` to `to`, and nothing else. */
function appReleaseValues(from, to) {
  return {
    "base:apps/desktop/package.json": json(from, { private: true }),
    "head:apps/desktop/package.json": json(to, { private: true }),
    "base:apps/desktop/src-tauri/tauri.conf.json": json(from, {
      productName: "antiburn",
    }),
    "head:apps/desktop/src-tauri/tauri.conf.json": json(to, {
      productName: "antiburn",
    }),
    "base:apps/desktop/src-tauri/Cargo.toml": cargoToml(from),
    "head:apps/desktop/src-tauri/Cargo.toml": cargoToml(to),
    "base:Cargo.lock": cargoLock("antiburn", from),
    "head:Cargo.lock": cargoLock("antiburn", to),
  };
}

function reader(values) {
  return (ref, file) => values[`${ref}:${file}`];
}

// Engine test helpers that read a file from the repository docs/ directory.
// The scan checks that each helper still resolves docs/ the same way.
const DOC_READERS = [
  {
    source: "crates/antiburn-local/tests/check_coverage_contract.rs",
    call: /\bcoverage_document\(\s*"([^"]+)"\s*\)/g,
    resolves: 'manifest_dir.join("../../docs")',
  },
];

// Catch new cross-package includes before an input change can skip its reader.
test("routes files embedded by Rust to their readers", () => {
  const root = execFileSync("git", ["rev-parse", "--show-toplevel"], {
    encoding: "utf8",
  }).trim();
  const sources = execFileSync(
    "git",
    [
      "ls-files",
      "--cached",
      "--others",
      "--exclude-standard",
      "--",
      "crates/**/*.rs",
      "apps/cli/**/*.rs",
      "apps/desktop/src-tauri/**/*.rs",
    ],
    { cwd: root, encoding: "utf8" },
  )
    .split("\n")
    .filter((file) => file && existsSync(path.join(root, file)));
  const embed =
    /include_(?:str|bytes)!\s*\(\s*(?:concat!\s*\(\s*env!\s*\(\s*"([A-Z_]+)"\s*\)\s*,\s*"([^"]+)"|"([^"]+)")/g;
  // A string such as "/../../../docs/support.md" that the code appends to
  // CARGO_MANIFEST_DIR.
  const manifestRelative = /"(\/\.\.\/[^"]+)"/g;
  const readers = new Map();
  const record = (target, workspace) => {
    if (ownerOf(target, members)?.name === workspace.name) return;
    if (!readers.has(target)) readers.set(target, new Set());
    readers.get(target).add(workspace.name);
  };
  let embeds = 0;
  let runtimeReads = 0;
  for (const source of sources) {
    if (source.includes("/vendor/") || source.includes("/tests/sqlite-compat/"))
      continue;
    const workspace = ownerOf(source, members);
    const dir = workspace.directory;
    const text = readFileSync(path.join(root, source), "utf8");
    for (const match of text.matchAll(embed)) {
      const [, variable, joined, relative] = match;
      // OUT_DIR holds build output, not a repository file.
      if (variable === "OUT_DIR") continue;
      const base = variable === "ANTIBURN_TEST_FIXTURES" ? "fixtures" : dir;
      embeds += 1;
      record(
        path.posix.normalize(
          variable === undefined
            ? path.posix.join(path.posix.dirname(source), relative)
            : path.posix.join(base, joined),
        ),
        workspace,
      );
    }
    if (text.includes("CARGO_MANIFEST_DIR")) {
      for (const [, relative] of text.matchAll(manifestRelative)) {
        runtimeReads += 1;
        record(path.posix.normalize(path.posix.join(dir, relative)), workspace);
      }
    }
  }
  for (const reader of DOC_READERS) {
    const text = readFileSync(path.join(root, reader.source), "utf8");
    assert.ok(
      text.includes(reader.resolves),
      `${reader.source}: the docs directory changed; update DOC_READERS`,
    );
    const workspace = ownerOf(reader.source, members);
    for (const [, name] of text.matchAll(reader.call)) {
      runtimeReads += 1;
      record(`docs/${name}`, workspace);
    }
  }
  assert.ok(embeds > 100, `found only ${embeds} embeds`);
  assert.ok(runtimeReads > 10, `found only ${runtimeReads} runtime reads`);
  for (const [file, names] of readers) {
    const changes = routeChanges([file], members);
    for (const name of names)
      assert.ok(changes.packages?.has(name), file + " must run " + name);
  }
});

test("Cargo paths include renamed, target, optional, build and dev dependencies", () => {
  const packages = ["library", "tool", "app"].map((name) => ({
    name,
    id: name,
    manifest_path: path.resolve(name, "Cargo.toml"),
    dependencies: [],
  }));
  packages[1].dependencies.push({
    name: "library",
    rename: "alias",
    kind: "build",
    target: "cfg(windows)",
    optional: true,
    path: path.resolve("library"),
  });
  packages[2].dependencies.push({
    name: "tool",
    kind: "dev",
    path: path.resolve("tool"),
  });
  const graph = membersFromMetadata({
    workspace_root: process.cwd(),
    workspace_members: packages.map((pkg) => pkg.id),
    packages,
  });
  assert.deepEqual(
    [...withConsumers(["library"], graph)],
    ["library", "tool", "app"],
  );
});

test("ordinary docs and templates only need repository checks", () => {
  const checks = plan(
    "docs/testing.md",
    "README.md",
    ".github/ISSUE_TEMPLATE/bug.yml",
    ".github/PULL_REQUEST_TEMPLATE.md",
  );
  assert.deepEqual(matrix(checks), []);
  for (const [key, flag] of Object.entries(checks))
    if (key.startsWith("run_")) assert.equal(flag, "false", key);
});

test("frontend and plugin changes select their own checks", () => {
  const ui = plan("apps/desktop/src/App.tsx");
  assert.equal(ui.run_frontend, "true");
  assert.equal(ui.run_plugin, "false");
  assert.equal(ui.run_backend, "false");
  const plugin = plan("packages/antiburn-plugin-core/core.mjs");
  assert.equal(plugin.run_plugin, "true");
  assert.equal(plugin.run_layout, "false");
  assert.equal(plugin.run_frontend, "false");
  assert.equal(plugin.run_backend, "false");
  assert.equal(plan("plugins/antiburn-live/hooks/usage.ts").run_layout, "true");
  const catalog = plan("plugins/antiburn-live/hooks/catalog.ts");
  assert.equal(catalog.run_plugin, "true");
  assert.ok(packages(catalog).includes("antiburn-local"));
});

test("CLI source runs its package and the Windows Desktop broker without retesting the engine", () => {
  const cli = plan("apps/cli/src/main.rs");
  assert.deepEqual(packages(cli), ["antiburn-cli"]);
  assert.deepEqual(packages(cli, "windows"), ["antiburn", "antiburn-cli"]);
  assert.ok(matrix(cli).find((row) => row.broker).cli);
  const desktop = plan("apps/desktop/src-tauri/src/lib.rs");
  assert.equal(matrix(desktop).find((row) => row.broker).cli, false);
  assert.deepEqual(
    matrix(cli)
      .filter((row) => row.broker)
      .map((row) => row.os),
    ["windows-latest"],
  );
  assert.deepEqual(
    packages(plan("apps/cli/tests/cloud_integration_tests/full.rs"), "windows"),
    ["antiburn-cli"],
  );
});

test("local tests select the nearest member, shared source and fixtures include consumers", () => {
  assert.deepEqual(
    packages(plan("apps/desktop/src-tauri/crates/hud/src/tests.rs")),
    ["antiburn-hud"],
  );
  assert.deepEqual(
    packages(plan("apps/desktop/src-tauri/crates/hud/src/lib.rs")),
    ["antiburn", "antiburn-hud"],
  );
  assert.deepEqual(
    packages(plan("crates/antiburn-local/tests/claude_characterization.rs")),
    ["antiburn-local"],
  );
  const engine = [
    "antiburn",
    "antiburn-checks-store",
    "antiburn-cli",
    "antiburn-local",
  ];
  for (const file of [
    "crates/antiburn-local/src/claude/reader.rs",
    "crates/antiburn-local/tests/fixtures/tool_catalog.json",
    "docs/support.md",
    "scripts/build-tool-catalog.mjs",
  ])
    assert.deepEqual(packages(plan(file)), engine, file);
  assert.deepEqual(packages(plan("fixtures/cloud/six-routes/materialize.rs")), [
    "antiburn",
    "antiburn-cloud-capture",
    "antiburn-cloud-sync",
  ]);
  assert.ok(
    packages(
      plan("crates/antiburn-cloud-sync/tests/support/loopback.rs"),
    ).includes("antiburn"),
  );
});

test("native gates and frontend contracts do not depend on platform names", () => {
  for (const file of [
    "crates/antiburn-cli-runtime/tests/shell_profile_acl.rs",
    "apps/cli/src/checks/state_tests.rs",
  ]) {
    const hosts = matrix(plan(file)).map((row) => row.name);
    assert.ok(hosts.includes("macos") && hosts.includes("windows"), file);
  }
  for (const input of [
    "capabilities/main.json",
    "icons/tray.png",
    "src/interface_scale.rs",
    "tauri.conf.json",
    "crates/hud/src/lib.rs",
  ])
    assert.equal(plan(`apps/desktop/src-tauri/${input}`).run_frontend, "true");
});

test("native contracts run for the patched libraries and WSL inputs", () => {
  const tray = plan("apps/desktop/src-tauri/vendor/tray-icon/src/lib.rs");
  assert.equal(tray.run_tray, "true");
  assert.deepEqual(packages(tray, "macos"), ["antiburn"]);
  const sqlite = plan(
    "crates/antiburn-local/vendor/libsqlite3-sys/sqlite3/sqlite3.c",
  );
  assert.equal(sqlite.run_sqlite, "true");
  assert.deepEqual(packages(sqlite), [
    "antiburn",
    "antiburn-checks-store",
    "antiburn-cli",
    "antiburn-cloud-capture",
    "antiburn-cloud-sync",
    "antiburn-local",
  ]);
  assert.equal(
    plan("crates/antiburn-local/tests/sqlite-compat/Cargo.toml").run_sqlite,
    "true",
  );
  for (const file of [
    "scripts/run-opencode-wsl-acceptance.ps1",
    "scripts/opencode-wsl-acceptance.test.mjs",
    "crates/antiburn-local/tests/fixtures/opencode_wsl_acceptance/server.mjs",
    "crates/antiburn-local/src/lib.rs",
  ]) {
    const check = plan(file);
    assert.ok(packages(check, "windows").includes("antiburn-local"));
    assert.deepEqual(
      matrix(check)
        .filter((row) => row.wsl)
        .map((row) => row.name),
      ["windows"],
    );
  }
});

test("the full run enables only the normal Cloud and analytics features", () => {
  const full = planOutputs(null, members);
  assert.equal(members.size, 14);
  assert.deepEqual(
    matrix(full).map((row) => row.name),
    ["linux", "linux-arm64", "windows", "macos"],
  );
  for (const row of matrix(full))
    assert.equal(
      row.args,
      "--workspace --features antiburn-cli/cloud,antiburn-cloud-capture/cloud,antiburn-cloud-sync/cloud,antiburn/analytics,antiburn/cloud",
    );
  const capture = matrix(
    plan("crates/antiburn-cloud-capture/tests/capture.rs"),
  )[0];
  assert.equal(
    capture.args,
    "-p antiburn-cloud-capture --features antiburn-cloud-capture/cloud",
  );
});

test("missing history, unknown ownership and resolution changes select full coverage", () => {
  const full = planOutputs(null, members);
  assert.deepEqual(classify("base", "head", undefined), full);
  for (const file of [
    ".github/workflows/ci.yml",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "crates/deleted/src/lib.rs",
    "apps/desktop/src-tauri/crates/removed/src/lib.rs",
    "crates/antiburn-checks/Cargo.toml",
    "unknown/input",
  ]) {
    assert.deepEqual(plan(file), full, file);
  }
  for (const base of ["", "0000000", "unavailable"])
    assert.deepEqual(
      classify(base, "HEAD", members, () => {
        throw new Error("no history");
      }),
      full,
    );
});

test("a move between owners runs both checks and preserves special characters", () => {
  const scope = classify("base", "merge", members, (...args) => {
    assert.deepEqual(args, [
      "diff",
      "--name-only",
      "--no-renames",
      "-z",
      "base",
      "merge",
      "--",
    ]);
    return "apps/desktop/src/a\nb.tsx\0apps/cli/src/main.rs\0";
  });
  assert.equal(scope.run_frontend, "true");
  assert.deepEqual(packages(scope), ["antiburn-cli"]);
});

test("version bumps check the Windows broker and reject dependency changes", () => {
  const values = appReleaseValues("1.0.0", "1.0.1");
  const output = planOutputs(APP_RELEASE_FILES, members, reader(values));
  assert.equal(output.release_app, "true");
  assert.deepEqual(packages(output, "windows"), ["antiburn", "antiburn-cli"]);
  assert.ok(matrix(output).find((row) => row.name === "windows").broker);
  values["head:Cargo.lock"] = cargoLock("antiburn", "1.0.1", "2.0.0");
  assert.deepEqual(
    planOutputs(APP_RELEASE_FILES, members, reader(values)),
    planOutputs(null, members),
  );
  const manifest = "crates/antiburn-local/Cargo.toml";
  const consumer = "crates/antiburn-local/tests/sqlite-compat/Cargo.lock";
  const files = [
    manifest,
    "crates/antiburn-local/CHANGELOG.md",
    "Cargo.lock",
    consumer,
  ];
  const read = (ref, file) => {
    const version = ref === "base" ? "1.0.0" : "1.0.1";
    return file === manifest
      ? cargoToml(version)
      : cargoLock("antiburn-local", version);
  };
  const engine = planOutputs(files, members, read);
  assert.equal(engine.release_engine, "true");
  assert.ok(packages(engine).includes("antiburn-local"));
  assert.deepEqual(
    planOutputs(files, members, (ref, file) =>
      ref === "head" && file === consumer
        ? cargoLock("antiburn-local", "1.0.1", "2.0.0")
        : read(ref, file),
    ),
    planOutputs(null, members),
  );
});

test("only publishing a release triggers the tap workflow", () => {
  const file = new URL(
    "../.github/workflows/update-homebrew-tap.yml",
    import.meta.url,
  );
  assert.deepEqual(parse(readFileSync(file, "utf8")).on, {
    release: { types: ["published"] },
  });
});

test("only a new target branch makes a pull request edit run validation", () => {
  const file = new URL("../.github/workflows/ci.yml", import.meta.url);
  const workflow = parse(readFileSync(file, "utf8"));
  // These GitHub expressions are valid JavaScript after null-safe lookups.
  const evaluate = (expression, context) =>
    new Function(
      ...Object.keys(context),
      `return ${expression.replace(/^\$\{\{|\}\}$/g, "").replaceAll(".", "?.")}`,
    )(...Object.values(context));
  const plan = (event_name, event, run_id) => {
    const github = { event_name, event, run_id, ref: "ref", sha: "sha" };
    const { classify, repository, "ci-required": required } = workflow.jobs;
    const validates = Boolean(evaluate(classify.if, { github }));
    const needs = { classify: { result: validates ? "success" : "skipped" } };
    assert.equal(
      evaluate(repository.if, { needs, cancelled: () => false }),
      validates,
    );
    assert.equal(evaluate(required.steps[0].if, { needs }), validates);
    assert.equal(required.if, "always()");
    return {
      validates,
      group: workflow.concurrency.group.replace(/\$\{\{.*?\}\}/g, (value) =>
        evaluate(value, { github }),
      ),
      required: evaluate(required.name, { needs }) === "Finalise validation",
    };
  };

  const pr = { validates: true, group: "ci-pull_request-ref-pr", required: true };
  for (const action of ["opened", "synchronize", "reopened"])
    assert.deepEqual(plan("pull_request", { action }, 1), pr);
  const target = { base: { ref: { from: "main" }, sha: { from: "sha" } } };
  assert.deepEqual(plan("pull_request", { action: "edited", changes: target }, 2), pr);
  for (const changes of [{ title: { from: "old" } }, { body: { from: "" } }, {}])
    assert.deepEqual(plan("pull_request", { action: "edited", changes }, 3), {
      validates: false,
      group: "ci-pull_request-ref-3",
      required: false,
    });
  for (const event of ["push", "schedule", "workflow_dispatch"])
    assert.deepEqual(plan(event, {}, 4), {
      validates: true,
      group: `ci-${event}-ref-sha`,
      required: true,
    });
});

test("reset, release and tooling checks follow their own inputs", () => {
  const reset = plan("scripts/reset.sh");
  assert.equal(reset.run_reset, "true");
  assert.equal(reset.reset_macos_only, "true");
  assert.deepEqual(JSON.parse(reset.script_tests), []);
  const desktop = plan("apps/desktop/src-tauri/tauri.conf.json");
  assert.equal(desktop.run_reset, "true");
  assert.equal(desktop.reset_macos_only, "false");
  assert.ok(matrix(desktop).some(({ name }) => name === "macos"));
  const builder = plan("scripts/build-cli-sidecar.mjs");
  assert.equal(builder.run_frontend, "true");
  assert.equal(builder.run_reset, "false");
  const release = JSON.parse(builder.script_tests);
  const tooling = JSON.parse(plan("scripts/mem-report.mjs").script_tests);
  assert.ok(release.includes("scripts/update-homebrew-cask.test.mjs"));
  assert.ok(tooling.includes("scripts/mem-report.test.mjs"));
  assert.ok(tooling.every((file) => !release.includes(file)));
  assert.deepEqual(
    [...release, ...tooling].sort(),
    JSON.parse(planOutputs(null, members).script_tests),
  );
});

test("checks, installer scripts and bundled notices run their own contracts", () => {
  const checks = plan(".antiburn/checks/fast-mode-value.yml");
  assert.equal(checks.run_validator, "true");
  assert.ok(packages(checks).includes("antiburn-checks"));
  assert.equal(plan("docs/burn-check/specification.md").run_validator, "true");
  for (const file of [
    "install.ps1",
    "install.sh",
    "scripts/windows-signing.ps1",
  ])
    assert.equal(plan(file).run_installers, "true");
  const notices = plan("THIRD_PARTY_NOTICES");
  assert.equal(notices.run_licenses, "true");
  assert.equal(notices.run_frontend, "true");
  assert.deepEqual(packages(notices), ["antiburn"]);
});
