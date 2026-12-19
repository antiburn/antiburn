import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { execFileSync, spawnSync } from "node:child_process";
import test from "node:test";
import { parse } from "yaml";

function readWorkflow(name) {
  return parse(
    readFileSync(
      new URL(`../.github/workflows/${name}`, import.meta.url),
      "utf8",
    ),
  );
}

const workflow = readWorkflow("release-app.yml");
const packaging = readWorkflow("build.yml");
const matrix = packaging.jobs.build;
const engine = readWorkflow("release-engine.yml");
const checks = readWorkflow("dependency-checks.yml");

test("both release build paths include Cloud", () => {
  const steps = matrix.steps;
  const builds = steps.flatMap(
    ({ run }) =>
      run
        ?.replaceAll("\\\n", " ")
        .split("\n")
        .filter((line) => line.includes("tauri build")) ?? [],
  );
  assert.equal(builds.length, 2);
  for (const build of builds) {
    assert.match(build, /--features distribution,analytics,cloud --target /);
  }

  const build = steps.findIndex(
    ({ run }) =>
      run === 'node scripts/build-cli-sidecar.mjs --cloud --target "$TARGET"',
  );
  const seal = steps.findIndex(({ run }) =>
    run?.startsWith(
      'node scripts/build-cli-sidecar.mjs --finalize --cloud --target "$TARGET"\n',
    ),
  );
  assert.ok(
    build >= 0 &&
      seal < steps.findIndex(({ run }) => run?.includes("tauri build")),
  );
  for (const name of [
    "Sign CLI before app signing and notarization",
    "Sign native Windows CLI",
    "Prepare Linux CLI for AppImage bundling",
  ]) {
    const prepare = steps.findIndex((step) => step.name === name);
    assert.ok(build < prepare && prepare < seal, name);
  }
});

test("absent, pending, failed or canceled main validation cannot block app builds", () => {
  assert.equal(
    workflow.jobs.verify.if,
    "github.repository == 'antiburn/antiburn'",
  );
  assert.equal(workflow.jobs.verify.needs, undefined);
  assert.equal(workflow.jobs.build.needs, "verify");
  assert.equal(workflow.jobs.build.uses, "./.github/workflows/build.yml");
  assert.deepEqual(Object.keys(packaging.on), ["workflow_call"]);
  assert.equal(matrix.environment, "release");
  assert.equal(matrix.needs, undefined);
  assert.equal(matrix.if, undefined);
  assert.doesNotMatch(
    JSON.stringify([workflow, packaging]),
    /wait-for-main-ci|trusted-main-ci|windows-cloud|actions\/runs|ci\.yml|rust-cache/,
  );
});

test("the caller passes only the secrets the reusable build reads", () => {
  const names = new Set(
    Array.from(
      JSON.stringify(matrix.steps).matchAll(/\bsecrets\.([A-Z0-9_]+)/g),
      (match) => match[1],
    ),
  );
  assert.ok(names.has("TAURI_SIGNING_PRIVATE_KEY"));
  assert.deepEqual(
    new Set(Object.keys(packaging.on.workflow_call.secrets)),
    names,
  );
  assert.deepEqual(
    workflow.jobs.build.secrets,
    Object.fromEntries(
      Array.from(names, (name) => [name, `\${{ secrets.${name} }}`]),
    ),
  );
});

test("release failures block assembly and drafts", () => {
  const { assemble, draft } = workflow.jobs;
  assert.deepEqual(
    new Set(assemble.needs),
    new Set([
      "verify",
      "sbom",
      "build",
      "dependency-checks",
      "installer-tests",
    ]),
  );
  assert.equal(assemble.if, undefined);
  assert.deepEqual(draft.needs, ["verify", "assemble"]);
  assert.equal(draft.if, "github.event_name == 'push'");
  for (const name of assemble.needs) {
    assert.equal(workflow.jobs[name]["continue-on-error"], undefined);
  }
  assert.equal(matrix["continue-on-error"], undefined);
  const { package: assets, draft: engineDraft } = engine.jobs;
  assert.deepEqual(
    new Set(assets.needs),
    new Set(["verify", "trusted-main-ci", "dependency-checks"]),
  );
  assert.deepEqual(assets.permissions, { contents: "read" });
  assert.equal(assets.if, undefined);
  assert.equal(assets["continue-on-error"], undefined);
  assert.deepEqual(engineDraft.needs, ["verify", "package"]);
  assert.equal(engineDraft.if, undefined);
  assert.equal(engineDraft.permissions.contents, "write");
  const upload = assets.steps.find((step) =>
    step.uses?.startsWith("actions/upload-artifact@"),
  );
  const download = engineDraft.steps.find((step) =>
    step.uses?.startsWith("actions/download-artifact@"),
  );
  assert.equal(download.with.name, upload.with.name);
});

test("every installer and updater checks the CLI against the pre-bundle seal", () => {
  const steps = matrix.steps;
  const seal = steps.findIndex(({ run }) =>
    run?.includes(
      'cp apps/desktop/src-tauri/cli-payload/manifest.json "$RUNNER_TEMP/sealed-cli.json"',
    ),
  );
  const bundle = steps.findIndex(({ run }) => run?.includes("tauri build"));
  const collect = steps.findIndex(({ id }) => id === "collect");
  assert.ok(seal >= 0 && seal < bundle && bundle < collect);
  const checks = steps.slice(bundle + 1, collect);
  for (const [os, patterns] of [
    [
      "Linux",
      [/verify-linux-appimage\.mjs .*sealed-cli\.json/, /dpkg-deb --extract/],
    ],
    [
      "macOS",
      [
        /hdiutil attach/,
        /tar -xzf .*\.app\.tar\.gz/,
        /for root in .*updater.*dmg/,
      ],
    ],
    [
      "Windows",
      [
        /Assert-WindowsSignature .*antiburn-cli\.exe/,
        /if \(\$LASTEXITCODE -ne 0\)/,
      ],
    ],
  ]) {
    const step = checks.find(
      ({ run, if: condition }) =>
        condition?.includes(`runner.os == '${os}'`) &&
        run?.includes("verify-packaged-cli.mjs"),
    );
    assert.ok(step, os);
    assert.match(step.run, /verify-packaged-cli\.mjs .*sealed-cli\.json/);
    for (const pattern of patterns) assert.match(step.run, pattern);
  }
});

test("Rust inventories and dependency checks use the packaged features", () => {
  const inventory = workflow.jobs.sbom.steps.find(({ run }) =>
    run?.includes("cargo cyclonedx"),
  );
  const deny = checks.jobs["dependency-checks"].steps.find(({ run }) =>
    run?.includes("cargo deny --locked"),
  );
  for (const feature of [
    "antiburn/distribution",
    "antiburn/analytics",
    "antiburn/cloud",
    "antiburn-cli/cloud",
  ]) {
    assert.ok(inventory.run.includes(feature), feature);
    assert.ok(deny.run.includes(feature), feature);
  }
  assert.match(inventory.run, /apps\/desktop\/src-tauri\/release-inventory/);
  assert.match(inventory.run, /apps\/cli\/release-inventory/);
});

test("only releases add Windows ARM64 to installer checks", () => {
  const installers = readWorkflow("installer-tests.yml");
  const validate = readWorkflow("ci.yml").jobs["installer-tests"];
  assert.equal(installers.on.workflow_call.inputs.windows_arm64.default, false);
  assert.equal(validate.with?.windows_arm64 ?? false, false);
  assert.equal(workflow.jobs["installer-tests"].with.windows_arm64, true);
  const { os } = installers.jobs.installers.strategy.matrix;
  const runners = os.match(
    /fromJSON\(inputs\.windows_arm64\s+&&\s+'([^']+)'\s+\|\|\s+'([^']+)'\)/,
  );
  assert.ok(runners, os);
  const standard = ["ubuntu-24.04", "windows-latest"];
  assert.deepEqual(JSON.parse(runners[1]), [...standard, "windows-11-arm"]);
  assert.deepEqual(JSON.parse(runners[2]), standard);
});

test("manual builds use the complete desktop matrix", () => {
  assert.equal(workflow.on.workflow_dispatch.inputs.version.required, true);
  assert.equal(matrix.strategy.matrix.include.length, 6);
  assert.deepEqual(
    matrix.strategy.matrix.include
      .map(({ target }) => target)
      .filter((target) => target.endsWith("-pc-windows-msvc"))
      .sort(),
    ["aarch64-pc-windows-msvc", "x86_64-pc-windows-msvc"],
  );
  for (const name of ["dependency-checks", "installer-tests"]) {
    assert.equal(workflow.jobs[name].needs, "verify");
  }
  assert.equal(workflow.jobs["dependency-checks"].with.advisories, true);
  for (const job of [workflow.jobs.verify, workflow.jobs.sbom, matrix]) {
    const preparation = job.steps.find(
      (step) => step.name === "Apply the manual build version",
    );
    assert.ok(preparation);
    assert.equal(preparation.if, "github.event_name == 'workflow_dispatch'");
    assert.equal(preparation.shell, "bash");
  }
});

test("only tag-triggered drafts have repository write access and GitHub Releases commands", () => {
  for (const [name, job] of Object.entries({
    ...workflow.jobs,
    packaging: matrix,
  })) {
    if (job.permissions?.contents === "write") {
      assert.equal(name, "draft");
      assert.equal(job.if, "github.event_name == 'push'");
    }
    for (const step of job.steps ?? []) {
      if (/gh release (?:create|edit|upload)/.test(step.run ?? "")) {
        assert.equal(name, "draft");
      }
    }
  }
  assert.equal(workflow.jobs.assemble.permissions.contents, "read");
  const upload = workflow.jobs.assemble.steps.find(
    (step) => step.name === "Upload the assembled assets",
  );
  assert.equal(upload.with.name, "release");
});

test("manual builds reject branch and tag refs other than main", () => {
  const guard = workflow.jobs.verify.steps.find(
    (step) => step.name === "Require main for manual builds",
  ).run;
  for (const ref of [
    "refs/heads/main",
    "refs/heads/feature",
    "refs/tags/antiburn-v0.9.0",
  ]) {
    const result = spawnSync("bash", ["-c", guard], {
      env: { ...process.env, EVENT: "workflow_dispatch", REF: ref },
    });
    assert.ifError(result.error);
    assert.equal(result.status, ref === "refs/heads/main" ? 0 : 1);
  }
});

test("tag builds retain the engine source release gate", () => {
  const checkout = engine.jobs.verify.steps.find(({ uses }) =>
    uses?.startsWith("actions/checkout@"),
  );
  assert.equal(checkout.with.ref, "${{ github.sha }}");
  assert.equal(checkout.with["fetch-depth"], 0);
  const gate = workflow.jobs.verify.steps.find(
    (step) => step.run === "node scripts/verify-app-engine-release.mjs",
  );
  assert.equal(gate.if, "github.event_name == 'push'");
  assert.ok(
    engine.jobs["trusted-main-ci"].steps.some(({ run }) =>
      run?.includes("wait-for-main-ci.mjs"),
    ),
  );
});

test("tag builds accept an older main commit and reject off-main commits", (t) => {
  const guard = workflow.jobs.verify.steps.find(({ run }) =>
    run?.includes("git merge-base"),
  );
  assert.equal(guard.if, "github.event_name == 'push'");
  const cwd = mkdtempSync(join(tmpdir(), "app-ancestry-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const git = (...args) =>
    execFileSync(
      "git",
      ["-c", "user.name=Test", "-c", "user.email=test@example.org", ...args],
      { cwd },
    );
  git("init", "-q");
  git("commit", "--allow-empty", "--no-gpg-sign", "-qm", "base");
  git("tag", "--no-sign", "lightweight");
  git("tag", "--no-sign", "-a", "annotated", "-m", "engine release");
  const annotation = engine.jobs.verify.steps.find(
    ({ id }) => id === "annotation",
  );
  const verifyTag = (tag) =>
    spawnSync("bash", ["-c", annotation.run], {
      cwd,
      env: { ...process.env, GITHUB_REF: `refs/tags/${tag}` },
    }).status;
  assert.equal(verifyTag("lightweight"), 1);
  assert.equal(verifyTag("annotated"), 0);
  git("commit", "--allow-empty", "--no-gpg-sign", "-qm", "advance main");
  assert.equal(verifyTag("annotated"), 1);
  git("update-ref", "refs/remotes/origin/main", "HEAD");
  git("checkout", "-q", "--detach", "HEAD^");
  assert.equal(spawnSync("bash", ["-c", guard.run], { cwd }).status, 0);
  git("commit", "--allow-empty", "--no-gpg-sign", "-qm", "off main");
  assert.equal(spawnSync("bash", ["-c", guard.run], { cwd }).status, 1);
});

test("engine releases skip only the desktop dependency checks", () => {
  const input = checks.on.workflow_call.inputs.desktop;
  assert.equal(input.type, "boolean");
  assert.equal(input.default, true);
  const steps = checks.jobs["dependency-checks"].steps;
  const fetch = steps.find((step) => step.name === "Fetch Rust dependencies");
  const notices = steps.find((step) => step.run === "pnpm notices:check");
  assert.equal(fetch.if, undefined);
  assert.equal(fetch.run.trim(), "cargo fetch --locked");
  assert.ok(steps.indexOf(fetch) < steps.indexOf(notices));
  assert.equal(notices.if, undefined);
  assert.equal(workflow.jobs["dependency-checks"].with.desktop, undefined);
  assert.deepEqual(engine.jobs["dependency-checks"].with, {
    advisories: true,
    desktop: false,
  });
});
