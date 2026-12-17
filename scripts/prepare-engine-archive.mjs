#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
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
  const lockPath = join(stage, "Cargo.lock");
  writeFileSync(lockPath, workspaceLock, { flag: "wx" });
  appendFileSync(
    join(stage, "Cargo.toml"),
    `
[workspace]
resolver = "3"

[patch.crates-io]
libsqlite3-sys = { path = "vendor/libsqlite3-sys" }
`,
  );
  execFileSync("cargo", ["metadata", "--offline", "--format-version=1"], {
    cwd: stage,
    stdio: ["ignore", "ignore", "pipe"],
  });
  const engineLock = readFileSync(lockPath, "utf8");
  const reviewed = new Set(identities(workspaceLock));
  for (const identity of identities(engineLock)) {
    if (!reviewed.has(identity)) {
      throw new Error(
        `Engine dependency absent from workspace lock:\n${identity}`,
      );
    }
  }
  return engineLock;
}

if (
  process.argv[1] &&
  resolve(process.argv[1]) === fileURLToPath(import.meta.url)
) {
  prepareEngineArchive(
    process.argv[2],
    readFileSync(new URL("../Cargo.lock", import.meta.url), "utf8"),
  );
}
