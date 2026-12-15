import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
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

test("both release branches and the CI build include Cloud", () => {
  const steps = workflow.jobs.build.steps;
  const ci = readWorkflow("ci.yml").jobs["warm-release-cache"].steps;
  for (const [commands, count] of [
    [steps, 2],
    [ci, 1],
  ]) {
    const builds = commands.flatMap(
      ({ run }) =>
        run
          ?.replaceAll("\\\n", " ")
          .split("\n")
          .filter((line) => line.includes("tauri build")) ?? [],
    );
    assert.equal(builds.length, count);
    for (const build of builds) {
      assert.match(build, /--features distribution,analytics,cloud --target /);
    }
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

test("Windows release signing requires the Desktop and CLI checks from CI", () => {
  const ci = readWorkflow("ci.yml").jobs;
  const gate = workflow.jobs["windows-cloud"];
  assert.ok(workflow.jobs.build.needs.includes("windows-cloud"));
  assert.equal(gate.needs, "verify");
  assert.equal(gate.environment, undefined);
  assert.deepEqual(gate.permissions ?? workflow.permissions, {
    contents: "read",
  });
  assert.deepEqual(gate.strategy.matrix.os, [
    "windows-latest",
    "windows-11-arm",
  ]);
  assert.equal(gate["runs-on"], "${{ matrix.os }}");

  for (const [command, condition] of [
    [
      "onboarding_finishes_while_the_session_database_is_locked",
      "matrix.part.name == 'shell'",
    ],
    [
      "reviewed_desktop_folder_reaches_provider_receipts",
      "matrix.part.name == 'shell'",
    ],
    [
      "bash scripts/test-windows-device-reads.sh",
      "runner.os == 'Windows' && matrix.part.name == 'shell'",
    ],
  ]) {
    const check = gate.steps.find((step) => step.run?.includes(command));
    assert.equal(check.if, undefined);
    if (check["working-directory"]) {
      assert.equal(check["working-directory"], "apps/desktop/src-tauri");
      assert.match(check.run, /^cargo nextest run --locked --features cloud /);
      assert.ok(check.run.includes("--no-tests=fail"));
    }
    const regular = ci["desktop-backend"].steps.find(
      (step) => step.run === check.run,
    );
    assert.deepEqual(regular, { ...check, if: condition });
  }
});

test("the device read test uses the Cloud CLI built in this job", () => {
  const result = spawnSync(
    "bash",
    [
      "-c",
      `cargo() { echo "\${ANTIBURN_TEST_CLI:-} $*"; }
       source scripts/test-windows-device-reads.sh`,
    ],
    {
      cwd: new URL("../", import.meta.url),
      encoding: "utf8",
      env: { ...process.env, CARGO_TARGET_DIR: "D:/test build" },
    },
  );
  assert.equal(result.status, 0, result.stderr);
  const [build, run] = result.stdout.trim().split("\n");
  assert.match(build, /^build .*apps\/cli\/Cargo.toml .*--features cloud/);
  assert.ok(run.startsWith("D:/test build/debug/antiburn.exe nextest run "));
  assert.match(run, /apps\/desktop\/src-tauri\/Cargo.toml .*--features cloud/);
  assert.match(run, /--no-tests=fail --run-ignored only/);
  assert.match(
    run,
    /test\(=cloud::.*::cli_search_uses_only_the_requested_child_and_fails_closed_on_bad_echo\)/,
  );
});

test("every installer and updater checks the CLI against the pre-bundle seal", () => {
  const steps = workflow.jobs.build.steps;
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
  const checks = readWorkflow("dependency-checks.yml").jobs[
    "dependency-checks"
  ];
  for (const [path, features] of [
    ["apps/desktop/src-tauri", "distribution,analytics,cloud"],
    ["apps/cli", "cloud"],
  ]) {
    const inventory = workflow.jobs.sbom.steps.find(({ run }) =>
      run?.includes(`--manifest-path ${path}/Cargo.toml`),
    );
    assert.ok(inventory.run.includes(`--features ${features} `));
    const deny = checks.steps
      .flatMap(({ run }) => run?.split("\n") ?? [])
      .find((line) => line.includes(`deny ${path} `));
    assert.ok(deny.endsWith(`--features ${features}`));
  }
});

test("manual builds use the complete desktop matrix", () => {
  assert.equal(workflow.on.workflow_dispatch.inputs.version.required, true);
  assert.equal(workflow.jobs.build.strategy.matrix.include.length, 6);
  assert.deepEqual(workflow.jobs.assemble.needs, [
    "verify",
    "sbom",
    "build",
    "dependency-checks",
    "installer-tests",
  ]);
  for (const name of ["dependency-checks", "installer-tests"]) {
    assert.equal(workflow.jobs[name].needs, "verify");
  }
  assert.equal(workflow.jobs["dependency-checks"].with.advisories, true);
  for (const job of [
    workflow.jobs.verify,
    workflow.jobs.sbom,
    workflow.jobs["windows-cloud"],
    workflow.jobs.build,
  ]) {
    const preparation = job.steps.find(
      (step) => step.name === "Apply the manual build version",
    );
    assert.ok(preparation);
    assert.equal(preparation.if, "github.event_name == 'workflow_dispatch'");
    assert.equal(preparation.shell, "bash");
  }
});

test("only tag-triggered drafts have repository write access and GitHub Releases commands", () => {
  for (const [name, job] of Object.entries(workflow.jobs)) {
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
  const gate = workflow.jobs.verify.steps.find(
    (step) => step.run === "node scripts/verify-app-engine-release.mjs",
  );
  assert.equal(gate.if, "github.event_name == 'push'");
  assert.ok(workflow.jobs.build.needs.includes("trusted-main-ci"));
});

test("engine releases skip only the desktop dependency checks", () => {
  const checks = readWorkflow("dependency-checks.yml");
  const input = checks.on.workflow_call.inputs.desktop;
  assert.equal(input.type, "boolean");
  assert.equal(input.default, true);
  const steps = checks.jobs["dependency-checks"].steps;
  const fetch = steps.find(
    (step) => step.name === "Fetch desktop dependencies for notices",
  );
  const notices = steps.find((step) => step.run === "pnpm notices:check");
  assert.equal(fetch.if, "${{ !inputs.desktop }}");
  for (const path of ["apps/desktop/src-tauri", "apps/cli"]) {
    assert.ok(
      fetch.run.includes(
        `cargo fetch --locked --manifest-path ${path}/Cargo.toml`,
      ),
    );
  }
  assert.ok(steps.indexOf(fetch) < steps.indexOf(notices));
  for (const step of steps) {
    if (step === fetch) continue;
    const desktop = step["working-directory"] === "apps/desktop/src-tauri";
    assert.equal(
      /inputs\.desktop/.test(step.if ?? ""),
      desktop,
      `${step.name} desktop condition`,
    );
  }
  assert.equal(notices.if, undefined);
  assert.equal(workflow.jobs["dependency-checks"].with.desktop, undefined);
  const engine = readWorkflow("release-engine.yml");
  assert.deepEqual(engine.jobs["dependency-checks"].with, {
    advisories: true,
    desktop: false,
  });
});

test("CI validates Burn Check definitions when their docs change", () => {
  const ci = readWorkflow("ci.yml");
  const classify = ci.jobs.classify.outputs;
  assert.equal(
    classify.run_validator,
    "${{ steps.changes.outputs.run_validator }}",
  );

  const job = ci.jobs["burn-check-validator"];
  assert.equal(job.needs, "classify");
  assert.equal(job.if, "needs.classify.outputs.run_validator == 'true'");
  assert.ok(
    job.steps.some((step) => step.run === "npm ci --prefix docs/burn-check"),
  );
  assert.ok(
    job.steps.some((step) => step.run === "npm test --prefix docs/burn-check"),
  );
  assert.ok(
    job.steps.some(
      (step) => step.run === "npm run validate --prefix docs/burn-check",
    ),
  );

  const gate = ci.jobs["ci-required"];
  assert.ok(gate.needs.includes("burn-check-validator"));
  assert.equal(
    gate.env.VALIDATOR_RESULT,
    "${{ needs.burn-check-validator.result }}",
  );
  assert.equal(
    gate.env.VALIDATOR_SELECTED,
    "${{ needs.classify.outputs.run_validator }}",
  );
  assert.match(gate.steps[0].run, /require_if_selected burn-check-validator/);
});
