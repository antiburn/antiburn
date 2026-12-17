#!/usr/bin/env node
import { appendFileSync, readdirSync } from "node:fs";
import { execFileSync } from "node:child_process";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { isDeepStrictEqual } from "node:util";

const APP_RELEASE_FILES = [
  "CHANGELOG.md",
  "apps/desktop/package.json",
  "Cargo.lock",
  "apps/desktop/src-tauri/Cargo.toml",
  "apps/desktop/src-tauri/tauri.conf.json",
];

const CONSUMER_LOCK = "crates/antiburn-local/tests/sqlite-compat/Cargo.lock";
const ENGINE_RELEASE_FILES = [
  CONSUMER_LOCK,
  "Cargo.lock",
  "crates/antiburn-local/CHANGELOG.md",
  "crates/antiburn-local/Cargo.toml",
];

function sameFiles(actual, expected) {
  return (
    actual.length === expected.length &&
    expected.every((file) => actual.includes(file))
  );
}

function jsonWithVersionPlaceholder(contents) {
  const value = JSON.parse(contents);
  const version = value.version;
  if (typeof version !== "string") return null;
  value.version = "<version>";
  return { version, value };
}

function cargoTomlWithVersionPlaceholder(contents) {
  let inPackage = false;
  let version = null;
  const lines = contents.split(/(\r?\n)/);
  for (let index = 0; index < lines.length; index += 2) {
    const line = lines[index];
    const trimmed = line.trim();
    if (trimmed.startsWith("[")) {
      inPackage = trimmed === "[package]";
      continue;
    }
    if (!inPackage) continue;
    const match = /^(\s*version\s*=\s*")([^"]+)(".*)$/.exec(line);
    if (!match) continue;
    version = match[2];
    lines[index] = `${match[1]}<version>${match[3]}`;
    break;
  }
  return version === null ? null : { version, value: lines.join("") };
}

/** Replace one package version for comparison; return null when it is absent. */
function cargoLockWithVersionPlaceholder(contents, packageName) {
  const blocks = contents.split("[[package]]");
  for (let index = 1; index < blocks.length; index += 1) {
    const name = /^\s*name\s*=\s*"([^"]+)"/m.exec(blocks[index]);
    if (!name || name[1] !== packageName) continue;
    let version = null;
    blocks[index] = blocks[index].replace(
      /^(\s*version\s*=\s*")([^"]+)(".*)$/m,
      (_whole, prefix, found, suffix) => {
        version = found;
        return `${prefix}<version>${suffix}`;
      },
    );
    return version === null
      ? null
      : { version, value: blocks.join("[[package]]") };
  }
  return null;
}

function changedOnlyVersion(before, after, normalizer) {
  const oldValue = normalizer(before);
  const newValue = normalizer(after);
  return (
    oldValue !== null &&
    newValue !== null &&
    oldValue.version !== newValue.version &&
    isDeepStrictEqual(oldValue.value, newValue.value)
  );
}

/** A release may only change the product's own version in the workspace lock. */
function changedProductVersion(readAtRef, manifest, packageName) {
  return (
    changedOnlyVersion(
      readAtRef("base", manifest),
      readAtRef("head", manifest),
      cargoTomlWithVersionPlaceholder,
    ) &&
    changedOnlyVersion(
      readAtRef("base", "Cargo.lock"),
      readAtRef("head", "Cargo.lock"),
      (contents) => cargoLockWithVersionPlaceholder(contents, packageName),
    )
  );
}

/** Only the product version may change in the app manifests and lock. */
function isPureAppReleaseChange(files, readAtRef) {
  if (!sameFiles(files, APP_RELEASE_FILES)) return false;
  return (
    changedOnlyVersion(
      readAtRef("base", "apps/desktop/package.json"),
      readAtRef("head", "apps/desktop/package.json"),
      jsonWithVersionPlaceholder,
    ) &&
    changedOnlyVersion(
      readAtRef("base", "apps/desktop/src-tauri/tauri.conf.json"),
      readAtRef("head", "apps/desktop/src-tauri/tauri.conf.json"),
      jsonWithVersionPlaceholder,
    ) &&
    changedProductVersion(
      readAtRef,
      "apps/desktop/src-tauri/Cargo.toml",
      "antiburn",
    )
  );
}

/** Keep dependency updates out of the engine version check. */
function isPureEngineReleaseChange(files, readAtRef) {
  if (!sameFiles(files, ENGINE_RELEASE_FILES)) return false;
  return (
    changedProductVersion(
      readAtRef,
      "crates/antiburn-local/Cargo.toml",
      "antiburn-local",
    ) &&
    changedOnlyVersion(
      readAtRef("base", CONSUMER_LOCK),
      readAtRef("head", CONSUMER_LOCK),
      (contents) => cargoLockWithVersionPlaceholder(contents, "antiburn-local"),
    )
  );
}

/** Files that Rust reads outside the member tree. A trailing slash matches a directory. */
const CROSS_WORKSPACE_INPUTS = {
  ".agents/skills/antiburn-checks/SKILL.md": ["antiburn-checks"],
  ".antiburn/checks/fast-mode-value.yml": ["antiburn-checks", "antiburn"],
  ".antiburn/checks/ignored-instructions.yml": ["antiburn-checks", "antiburn"],
  ".antiburn/checks/over-exploring.yml": ["antiburn-checks", "antiburn"],
  ".antiburn/checks/scope-creep.yml": ["antiburn-checks", "antiburn"],
  ".antiburn/checks/skill-opportunities.yml": ["antiburn-checks"],
  "apps/cli/skills/antiburn/SKILL.md": ["antiburn"],
  "apps/desktop/interface-scale.json": ["antiburn"],
  "apps/desktop/src/assets/antiburn-mark.svg": ["antiburn"],
  "apps/desktop/src/onboarding/cloud-loopback.css": ["antiburn"],
  "apps/desktop/src/views/main-window/burn-checks/tests/fixtures/installed-check-report.json":
    ["antiburn"],
  "apps/desktop/src/views/SettingsView.tsx": ["antiburn"],
  "apps/desktop/src/views/settings/PrivacyPane.tsx": ["antiburn"],
  "docs/analytics.md": ["antiburn"],
  "docs/burn-check/tests/expression-parity.json": ["antiburn-checks"],
  "docs/check-coverage.md": ["antiburn-local", "antiburn"],
  "docs/cloud/capture-metadata.md": ["antiburn-cloud-capture"],
  "docs/cloud/capture-metadata.schema.json": ["antiburn-cloud-capture"],
  "docs/privacy-policy.md": ["antiburn"],
  "docs/session-coverage.md": ["antiburn-local"],
  "docs/support.md": ["antiburn-local", "antiburn"],
  "fixtures/cloud/capture-v1/": ["antiburn-cloud-capture"],
  "fixtures/cloud/cursor/": ["antiburn-cloud-capture"],
  "fixtures/cloud/opencode/": ["antiburn-cloud-capture"],
  "fixtures/cloud/session-title/": ["antiburn-cloud-capture"],
  "fixtures/cloud/six-routes/": [
    "antiburn-cloud-capture",
    "antiburn-cloud-sync",
    "antiburn",
  ],
  "fixtures/cloud/six-routes/opencode/opencode.sql": [
    "antiburn-cloud-capture",
    "antiburn-local",
    "antiburn",
  ],
  "fixtures/pricing/mixed-model.json": ["antiburn-local"],
  "fixtures/pricing/rates.json": ["antiburn-local"],
  "plugins/antiburn-live/hooks/catalog.ts": ["antiburn-local"],
};

/**
 * Root files that the desktop application ships. The frontend imports each
 * file with `?raw` (apps/desktop/src/lib/legalNotices.ts), and
 * apps/desktop/src-tauri/tauri.conf.json bundles each file as a resource. A
 * change runs the frontend and the shell. `licenses` also runs the license
 * checks, because they compare the file with the generated notices.
 */
const BUNDLED_ROOT_FILES = {
  LICENSE: { licenses: false },
  NOTICE: { licenses: false },
  THIRD_PARTY_NOTICES: { licenses: true },
};

function crossWorkspaceReaders(file) {
  return Object.entries(CROSS_WORKSPACE_INPUTS).flatMap(([input, readers]) =>
    file === input || (input.endsWith("/") && file.startsWith(input))
      ? readers
      : [],
  );
}

const DESKTOP = "apps/desktop/src-tauri/";
const ENGINE = "crates/antiburn-local/";
const RESET_INPUTS = new Set([
  "apps/cli/src/config.rs",
  `${DESKTOP}src/store/mod.rs`,
  `${DESKTOP}src/lib.rs`,
  `${DESKTOP}tauri.conf.json`,
  `${DESKTOP}tauri.debug.conf.json`,
]);
const INSTALLER_FILES = new Set([
  "install.sh",
  "install.ps1",
  "scripts/install-sh.test.mjs",
  "scripts/install-ps1.test.ps1",
  "scripts/setup-windows-signing.ps1",
  "scripts/windows-signing.ps1",
  "scripts/windows-signing.test.ps1",
]);
const PLUGIN_INPUTS = [
  "plugins/",
  "packages/antiburn-plugin-core/",
  "integrations/antiburn/",
  ".claude-plugin/",
  "scripts/assemble-",
  "scripts/artifact-files.",
  "scripts/audit-antiburn-core-plugin.",
  "scripts/check-claude-",
];
const PLATFORMS = {
  linux: "ubuntu-24.04",
  "linux-arm64": "ubuntu-24.04-arm",
  windows: "windows-latest",
  "windows-arm64": "windows-11-arm",
  macos: "macos-latest",
};

/** Resolve dependency paths, not dependency names. Cargo can rename a dependency. */
export function membersFromMetadata({
  workspace_root,
  workspace_members,
  packages,
}) {
  const members = packages
    .filter((pkg) => workspace_members.includes(pkg.id))
    .map((pkg) => ({
      ...pkg,
      directory: path
        .relative(workspace_root, path.dirname(pkg.manifest_path))
        .split(path.sep)
        .join("/"),
      consumers: new Set(),
    }))
    .sort((a, b) => b.directory.length - a.directory.length);
  const byPath = new Map(
    members.map((pkg) => [path.dirname(pkg.manifest_path), pkg]),
  );
  for (const pkg of members) {
    for (const dep of pkg.dependencies) {
      if (!dep.path) continue;
      const input = byPath.get(dep.path);
      if (!input) throw new Error(`Unknown path dependency of ${pkg.name}`);
      input.consumers.add(pkg.name);
    }
  }
  return new Map(members.map((pkg) => [pkg.name, pkg]));
}

/** Use the checked-out source tree. No dependency download is required. */
export function readMembers() {
  return membersFromMetadata(
    JSON.parse(
      execFileSync(
        "cargo",
        ["metadata", "--no-deps", "--format-version", "1"],
        { encoding: "utf8" },
      ),
    ),
  );
}

/** The longest directory wins because Desktop contains other members. */
export function ownerOf(file, members) {
  return [...members.values()].find((pkg) =>
    file.startsWith(`${pkg.directory}/`),
  );
}

/** Include every path edge, even when it is optional or specific to another host. */
export function withConsumers(names, members) {
  const selected = new Set(names);
  for (const name of selected) {
    for (const consumer of members.get(name).consumers) selected.add(consumer);
  }
  return selected;
}

function isLegalFile(name) {
  return (
    /^(licen[cs]e|copying|copyright|notice|third_party_notices)([-._]|$)/i.test(
      name,
    ) || name.toLowerCase().endsWith(".spdx")
  );
}

/** Shared test support and fixtures can be inputs to other packages. */
function localTest(relative) {
  return (
    !/(^|\/)(fixtures|support|common)\//.test(relative) &&
    /(^|\/)(tests\/|tests\.rs$|[^/]+_tests\.rs$)/.test(relative)
  );
}

function releaseScript(file) {
  return /^scripts\/(build-cli-sidecar|cli-native-dependencies|dependabot-|manual-release-|prepare-|third-party-notices|update-homebrew-|verify-|wait-for-main-ci|windows-signing)/.test(
    file,
  );
}

/** Keep installer, plugin, reset and classifier tests with their dedicated steps. */
function scriptTests(route) {
  if (!route.scripts && !route.release_scripts) return [];
  return readdirSync(new URL(".", import.meta.url))
    .filter(
      (name) =>
        name.endsWith(".test.mjs") &&
        !/^(artifact-files|assemble-claude-mod|classify-ci-changes|install-sh|reset)\.test\.mjs$/.test(
          name,
        ),
    )
    .map((name) => `scripts/${name}`)
    .filter((file) =>
      releaseScript(file) ? route.release_scripts : route.scripts,
    )
    .sort();
}

function fullRoute() {
  return {
    full: true,
    reset: true,
    release_scripts: true,
    frontend: true,
    scripts: true,
    validator: true,
    licenses: true,
    advisories: true,
    installers: true,
    plugin: true,
    layout: true,
    sqlite: true,
    tray: true,
    wsl: true,
  };
}

/** Select member tests directly. Only shared inputs propagate to consumers. */
export function routeChanges(files, members) {
  const route = { packages: new Set() };
  const shared = new Set();
  for (const file of files) {
    const name = path.posix.basename(file);
    if (RESET_INPUTS.has(file)) route.reset = true;
    const readers = crossWorkspaceReaders(file);
    for (const reader of readers) shared.add(reader);
    if (file.startsWith("fixtures/cloud/")) route.native = true;
    const definition = /^\.antiburn\/checks\/[^/]+\.ya?ml$/.test(file);
    if (file.startsWith("docs/burn-check/") || definition)
      route.validator = true;
    if (
      file.startsWith("docs/") ||
      file.startsWith(".github/ISSUE_TEMPLATE/") ||
      file === ".github/PULL_REQUEST_TEMPLATE.md" ||
      /^[^/]+\.md$/.test(file)
    )
      continue;
    if (
      file.startsWith(".github/") ||
      file === "scripts/classify-ci-changes.mjs" ||
      file === "Cargo.lock" ||
      file === "Cargo.toml"
    )
      return fullRoute();
    if (
      (isLegalFile(name) && !Object.hasOwn(BUNDLED_ROOT_FILES, file)) ||
      [
        "Cargo.toml",
        "Cargo.lock",
        "deny.toml",
        "about.toml",
        "about.hbs",
      ].includes(name)
    )
      route.licenses = true;
    if (name === "Cargo.lock") route.advisories = true;
    if (Object.hasOwn(BUNDLED_ROOT_FILES, file)) {
      shared.add("antiburn");
      route.frontend = true;
      if (BUNDLED_ROOT_FILES[file].licenses) route.licenses = true;
      if (file === "LICENSE") route.plugin = true;
    } else if (
      ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"].includes(
        file,
      ) ||
      file.startsWith("patches/")
    ) {
      route.frontend = true;
      route.scripts = true;
      route.release_scripts = route.reset = true;
      route.licenses = true;
      route.plugin = true;
      route.layout = true;
    } else if (PLUGIN_INPUTS.some((input) => file.startsWith(input))) {
      route.plugin = true;
      if (
        /^(plugins\/antiburn-live\/hooks\/(usage[\w-]*|brand)\.ts|scripts\/check-claude-usage-)/.test(
          file,
        )
      )
        route.layout = true;
    } else if (INSTALLER_FILES.has(file)) {
      route.installers = true;
    } else if (
      file === "scripts/run-opencode-wsl-acceptance.ps1" ||
      file === "scripts/opencode-wsl-acceptance.test.mjs" ||
      file.startsWith(`${ENGINE}tests/fixtures/opencode_wsl_acceptance/`)
    ) {
      route.scripts = route.wsl = true;
      route.packages.add("antiburn-local");
    } else if (/^scripts\/reset[.-]/.test(file)) {
      route.reset = true;
    } else if (file.startsWith("scripts/")) {
      if (releaseScript(file)) route.release_scripts = true;
      else route.scripts = true;
      if (file === "scripts/build-cli-sidecar.mjs") route.frontend = true;
      if (file === "scripts/third-party-notices.mjs") route.licenses = true;
      if (
        [
          "scripts/build-tool-catalog.mjs",
          "scripts/generate-pricing.mjs",
        ].includes(file)
      )
        shared.add("antiburn-local");
      if (
        [
          "scripts/build-cli-sidecar.mjs",
          "scripts/cli-native-dependencies.ps1",
          "scripts/verify-packaged-cli.mjs",
        ].includes(file)
      ) {
        route.native = true;
        shared.add("antiburn-cli");
        shared.add("antiburn");
      }
    } else if (file.startsWith(`${DESKTOP}vendor/tray-icon/`)) {
      route.native = true;
      route.tray = true;
      shared.add("antiburn");
    } else if (file.startsWith(`${ENGINE}vendor/libsqlite3-sys/`)) {
      route.native = true;
      route.sqlite = true;
      for (const pkg of members.values()) {
        if (
          pkg.dependencies.some((dep) =>
            ["rusqlite", "libsqlite3-sys", "sqlx"].includes(dep.name),
          )
        )
          shared.add(pkg.name);
      }
    } else if (file.startsWith(`${ENGINE}tests/sqlite-compat/`)) {
      route.sqlite = true;
      route.packages.add("antiburn-local");
    } else if (name === "Cargo.toml" || name === "Cargo.lock") {
      // The new graph cannot describe a removed member or a deleted edge.
      return fullRoute();
    } else if (file.startsWith("apps/desktop/") && !file.startsWith(DESKTOP)) {
      route.frontend = true;
      if (file === "apps/desktop/package.json")
        route.licenses = route.plugin = route.layout = true;
    } else {
      const owner = ownerOf(file, members);
      if (!owner) {
        if (readers.length || definition) continue;
        return fullRoute();
      }
      const relative = file.slice(owner.directory.length + 1);
      if (/^(vendor|crates)\//.test(relative)) return fullRoute();
      if (owner.name === "antiburn" && relative.includes("tray"))
        route.native = route.tray = true;
      if (localTest(relative)) {
        route.packages.add(owner.name);
        // A parent module can gate a test by platform regardless of its filename.
        if (owner.name !== "antiburn-checks") route.native = true;
        if (relative.includes("wsl")) route.wsl = true;
      } else {
        route.native = true;
        // Desktop tests read native source, capabilities and bundled assets.
        if (file.startsWith(DESKTOP)) route.frontend = true;
        if (owner.name === "antiburn-local") route.wsl = route.sqlite = true;
        shared.add(owner.name);
      }
    }
  }
  const withDependents = withConsumers(shared, members);
  for (const pkg of withDependents) route.packages.add(pkg);
  if (withDependents.has("antiburn-cli")) route.broker = true;
  return route;
}

/** Each host gets a single Cargo selection for Clippy, Nextest and rustdoc. */
function rustPlatforms(route, members) {
  if (!route.full && !route.packages.size) return [];
  const platforms = route.full ? Object.keys(PLATFORMS) : ["linux"];
  if (!route.full) {
    if (route.native || route.wsl || route.sqlite) platforms.push("windows");
    if (
      route.native &&
      (route.packages.has("antiburn") ||
        route.packages.has("antiburn-cli") ||
        route.packages.has("antiburn-cloud-sync") ||
        route.packages.has("antiburn-cloud-capture"))
    )
      platforms.push("windows-arm64");
    if (route.native || route.sqlite) platforms.push("macos");
  }
  return platforms.map((name) => {
    const windows = name.startsWith("windows");
    const packages = new Set(route.full ? members?.keys() : route.packages);
    if (windows && route.broker) packages.add("antiburn");
    // If Cargo cannot read the graph, still request the full product configuration.
    const features = members
      ? []
      : [
          "antiburn/cloud",
          "antiburn/analytics",
          "antiburn-cli/cloud",
          "antiburn-cloud-capture/cloud",
          "antiburn-cloud-sync/cloud",
        ];
    for (const pkg of packages) {
      if (Object.hasOwn(members.get(pkg).features, "cloud"))
        features.push(`${pkg}/cloud`);
    }
    if (packages.has("antiburn")) features.push("antiburn/analytics");
    const args = route.full
      ? ["--workspace"]
      : [...packages].sort().flatMap((pkg) => ["-p", pkg]);
    if (features.length) args.push("--features", features.sort().join(","));
    return {
      name,
      os: PLATFORMS[name],
      args: args.join(" "),
      desktop:
        route.full ||
        [...packages].some((pkg) =>
          members.get(pkg).directory.startsWith("apps/desktop/"),
        ),
      broker: windows && (route.full || packages.has("antiburn")),
      wsl: name === "windows" && Boolean(route.wsl),
    };
  });
}

/** Only a version-only diff may bypass the broad manifest and lockfile rules. */
export function planOutputs(files, members, readAtRef) {
  const app = files && isPureAppReleaseChange(files, readAtRef);
  const engine = files && isPureEngineReleaseChange(files, readAtRef);
  let route;
  if (!files) route = fullRoute();
  else if (app)
    route = { packages: new Set(["antiburn", "antiburn-cli"]), native: true };
  else if (engine)
    route = {
      packages: withConsumers(["antiburn-local"], members),
      native: true,
      sqlite: true,
      wsl: true,
    };
  else route = routeChanges(files, members);
  const platforms = rustPlatforms(route, members);
  const outputs = {
    rust_platforms: JSON.stringify(platforms),
    release_app: String(Boolean(app)),
    release_engine: String(Boolean(engine)),
    run_backend: String(platforms.length > 0),
    script_tests: JSON.stringify(scriptTests(route)),
    reset_macos_only: String(
      Boolean(route.reset) && !platforms.some((row) => row.name === "macos"),
    ),
  };
  for (const key of [
    "frontend",
    "reset",
    "validator",
    "installers",
    "licenses",
    "advisories",
    "plugin",
    "layout",
    "sqlite",
    "tray",
  ])
    outputs[`run_${key}`] = String(Boolean(route[key]));
  return outputs;
}

function git(...args) {
  return execFileSync("git", args, {
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
}

/** Treat moves as a deletion and an addition. Preserve whitespace in file names. */
export function listChangedFiles(base, head, runGit = git) {
  return runGit("diff", "--name-only", "--no-renames", "-z", base, head, "--")
    .split("\0")
    .filter(Boolean);
}

/** A missing or unreadable comparison must not skip validation. */
export function classify(base, head, members, runGit = git) {
  if (members && base && head && !/^0+$/.test(base) && !/^0+$/.test(head)) {
    try {
      const files = listChangedFiles(base, head, runGit);
      return planOutputs(files, members, (ref, file) =>
        runGit("show", `${ref === "base" ? base : head}:${file}`),
      );
    } catch (error) {
      console.warn(`Could not classify the diff: ${error.message}`);
    }
  }
  console.log("Select all checks.");
  return planOutputs(null, members);
}

if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(process.argv[1]).href
) {
  let members;
  try {
    members = readMembers();
  } catch (error) {
    console.warn("Cannot read the Cargo workspace:", error.message);
  }
  const outputs = classify(process.argv[2], process.argv[3], members);
  const lines = Object.entries(outputs)
    .map(([key, value]) => `${key}=${value}\n`)
    .join("");
  console.log(lines);
  if (process.env.GITHUB_OUTPUT)
    appendFileSync(process.env.GITHUB_OUTPUT, lines);
}
