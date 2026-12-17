#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import {
  appendFileSync,
  readFileSync,
  realpathSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

// Compare the identity fields Cargo writes before each dependency list.
function identities(lock) {
  return lock
    .split("[[package]]")
    .slice(1)
    .map((block) =>
      block
        .split(/\r?\n/)
        .filter((line) => /^(name|version|source|checksum) = /.test(line))
        .join("\n"),
    );
}

/** Start with a fresh engine tree. Fetch the workspace lock before staging it. */
export function prepareEngineArchive(stage, workspaceLock) {
  appendFileSync(
    join(stage, "Cargo.toml"),
    `
[workspace]
resolver = "3"

[patch.crates-io]
libsqlite3-sys = { path = "vendor/libsqlite3-sys" }
`,
  );
  return normalizeReleaseLock(stage, workspaceLock, "Engine");
}

// Cargo removes unrelated members. Offline resolution alone can still select
// another cached version, so check each package against the reviewed lock.
function normalizeReleaseLock(stage, workspaceLock, product) {
  const lockPath = join(stage, "Cargo.lock");
  writeFileSync(lockPath, workspaceLock, { flag: "wx" });
  execFileSync("cargo", ["metadata", "--offline", "--format-version=1"], {
    cwd: stage,
    stdio: ["ignore", "ignore", "pipe"],
  });
  const lock = readFileSync(lockPath, "utf8");
  const reviewed = new Set(identities(workspaceLock));
  for (const identity of identities(lock)) {
    if (!reviewed.has(identity)) {
      throw new Error(
        `${product} dependency absent from workspace lock:\n${identity}`,
      );
    }
  }
  return lock;
}

if (
  process.argv[1] &&
  realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)
) {
  const [, , product, stage] = process.argv;
  const lock = readFileSync(new URL("../Cargo.lock", import.meta.url), "utf8");
  if (product === "engine") prepareEngineArchive(stage, lock);
  else if (product === "cli") normalizeReleaseLock(stage, lock, "CLI");
  else throw new Error("Expected engine or cli and a staging directory");
}
