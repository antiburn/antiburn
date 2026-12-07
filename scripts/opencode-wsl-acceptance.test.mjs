import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { parse } from "yaml";
import {
  installCliTrap,
  safetyFlags,
} from "../crates/antiburn-local/tests/fixtures/opencode_wsl_acceptance/server.mjs";

import {
  planOutputs,
  resolveStage,
  routeChanges,
} from "./classify-ci-changes.mjs";

const workflow = parse(
  readFileSync(new URL("../.github/workflows/ci.yml", import.meta.url), "utf8"),
);
const script = readFileSync(
  new URL("./run-opencode-wsl-acceptance.ps1", import.meta.url),
  "utf8",
);

test("the synthetic CLI permits only the exact read-only V1 metadata probe", (t) => {
  const home = mkdtempSync(join(tmpdir(), "opencode-wsl-"));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  const args = installCliTrap(home, 1_800_000_000);
  const trap = join(home, ".opencode/bin/opencode");
  const accepted = join(home, "opencode-commands.jsonl");
  const rejected = join(home, "unexpected-opencode-command");
  const original = readFileSync(trap, "utf8");
  const env = {
    ...process.env,
    HOME: home,
    ...Object.fromEntries(safetyFlags.map((name) => [name, "true"])),
  };
  function run(command, environment) {
    const result = spawnSync(trap, command, {
      env: environment,
      encoding: "utf8",
      timeout: 5000,
    });
    assert.ifError(result.error);
    assert.equal(readFileSync(trap, "utf8"), original);
    return result;
  }
  function deny(command, environment) {
    rmSync(rejected, { force: true });
    const result = run(command, environment);
    assert.equal(result.status, 97, result.stderr);
    assert.equal(result.stdout, "");
    assert.ok(existsSync(rejected));
    assert.ok(!existsSync(accepted));
  }
  for (const command of [
    [],
    ["--pure", "service", "start"],
    ["--pure", "api", "get", "/api/info"],
    ["--pure", "run", "synthetic request"],
    ["--pure", "upgrade"],
    ["--pure", "install"],
    ["--pure", "export", "ses_unexpected"],
    ["--pure", "db", "DELETE FROM session", "--format", "json"],
    ["--pure", "db", `${args[2]}; DELETE FROM session`, "--format", "json"],
    args.slice(1),
    [...args, "--unexpected"],
  ])
    deny(command, env);
  for (const name of safetyFlags) {
    const missing = { ...env };
    delete missing[name];
    deny(args, missing);
    deny(args, { ...env, [name]: "false" });
  }
  rmSync(rejected);
  const result = run(args, env);
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), []);
  assert.deepEqual(JSON.parse(readFileSync(accepted, "utf8")), args);
  assert.ok(!existsSync(rejected));
});

test("manual dispatch selects native platforms and the WSL engine workspace", () => {
  const output = planOutputs({
    stage: resolveStage({ eventName: "workflow_dispatch" }),
    changes: routeChanges([]),
  });
  assert.deepEqual(
    JSON.parse(output.rust_platforms).map((platform) => platform.name),
    ["linux", "linux-arm64", "windows", "windows-arm64", "macos"],
  );
  assert.ok(output.engine_workspaces.split(",").includes("engine"));
  assert.equal(output.run_engine, "true");
});

test("selected Windows x64 engine jobs must run real WSL acceptance", () => {
  const step = workflow.jobs.engine.steps.find(
    (step) => step.run === "./scripts/run-opencode-wsl-acceptance.ps1",
  );
  assert.ok(step);
  assert.equal(
    step.if,
    "matrix.name == 'windows' && contains(format(',{0},', needs.classify.outputs.engine_workspaces), ',engine,')",
  );
  assert.equal(step.shell, "pwsh");
  assert.equal(step["timeout-minutes"], 15);
  assert.notEqual(step["continue-on-error"], true);
  assert.ok(workflow.jobs["ci-required"].needs.includes("engine"));
});

test("WSL provisioning and contract changes select their real engine acceptance", () => {
  for (const file of [
    "scripts/run-opencode-wsl-acceptance.ps1",
    "scripts/opencode-wsl-acceptance.test.mjs",
    "crates/antiburn-local/tests/fixtures/opencode_wsl_acceptance/server.mjs",
  ]) {
    const changes = routeChanges([file]);
    const output = planOutputs({ stage: "ready", changes });
    assert.ok(changes.workspaces.includes("engine"));
    assert.equal(output.run_engine, "true");
    assert.equal(output.run_ci_scripts, "true");
    assert.ok(
      JSON.parse(output.rust_platforms).some(
        (platform) => platform.name === "windows",
      ),
    );
  }
});

test("WSL setup bootstraps CA certificates before installing tools over HTTPS", () => {
  const match = script.match(/\$setup = @'\r?\n([\s\S]*?)\r?\n'@/);
  assert.ok(match);
  const setup = match[1].replaceAll("\r\n", "\n");
  const stages = setup.split(
    "apt-get install --yes --no-install-recommends ca-certificates=20240203\n",
  );
  assert.equal(stages.length, 2);
  const [bootstrap, tools] = stages;
  assert.match(
    bootstrap,
    /cat > \/etc\/apt\/sources\.list <<'SOURCES'\ndeb http:\/\/archive\.ubuntu\.com\/ubuntu noble main\nSOURCES/,
  );
  assert.match(
    bootstrap,
    /apt-get -o Acquire::Retries=2 -o APT::Update::Error-Mode=any update/,
  );
  assert.match(tools, /^cat > \/etc\/apt\/sources\.list <<'SOURCES'\n/);
  assert.deepEqual(
    tools.split("\n").filter((line) => line.startsWith("deb ")),
    [
      "deb https://archive.ubuntu.com/ubuntu noble main universe",
      "deb https://archive.ubuntu.com/ubuntu noble-updates main universe",
      "deb https://security.ubuntu.com/ubuntu noble-security main universe",
    ],
  );
  assert.match(
    tools,
    /SOURCES\napt-get -o Acquire::Retries=2 -o APT::Update::Error-Mode=any update\napt-get -o Acquire::Retries=2 install --yes --no-install-recommends curl nodejs/,
  );
  assert.doesNotMatch(
    setup,
    /--allow-unauthenticated|--allow-insecure-repositories|trusted=yes|check-valid-until=no|Verify-(?:Peer|Host).*false|AllowInsecureRepositories.*true|--insecure/,
  );
});

test("WSL setup runs only the named ignored test and removes its own distro", () => {
  assert.match(script, /RUNNER_ENVIRONMENT -ne 'github-hosted'/);
  assert.match(script, /'AntiburnAcceptance-' \+ \[guid\]::NewGuid\(\)/);
  assert.match(script, /wsl\.exe --import \$name .* --version 2/);
  assert.match(
    script,
    /--test opencode_wsl_acceptance --run-ignored ignored-only/,
  );
  assert.match(
    script,
    /test\(production_bridge_reads_registered_wsl_service_without_starting_opencode\)/,
  );
  assert.match(script, /finally \{[\s\S]*wsl\.exe --unregister \$name/);
  assert.match(script, /wsl\.exe --terminate \$name/);
  assert.match(script, /wsl\.exe --distribution \$name --exec id -un/);
  assert.match(script, /\$defaultUser -ne 'antiburn'/);
  assert.doesNotMatch(script, /--shutdown|--set-default|--run-ignored all/);
});
