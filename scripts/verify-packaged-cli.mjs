import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { lstat, readFile, readdir } from "node:fs/promises";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { targets } from "./build-cli-sidecar.mjs";

/** Check the installed files against the manifest saved before bundling. */
export async function verifyPackagedCli(payload, target, sealedManifest) {
  if (!targets.includes(target) || !payload || !sealedManifest) {
    throw new Error(
      "Expected a CLI payload directory, target and sealed manifest",
    );
  }
  const windows = target.includes("windows");
  const name = windows ? "antiburn-cli.exe" : "antiburn-cli";
  const allowed = new Set([name, "manifest.json", "native-dependencies.json"]);
  for (const file of await readdir(payload, { withFileTypes: true })) {
    if (!file.isFile() || !allowed.has(file.name)) {
      throw new Error("Unexpected file in the packaged CLI payload");
    }
  }
  const manifestPath = join(payload, "manifest.json");
  const bytes = await readFile(manifestPath);
  if (!bytes.equals(await readFile(sealedManifest))) {
    throw new Error(`${manifestPath} differs from the sealed CLI manifest`);
  }
  const manifest = JSON.parse(bytes.toString("utf8"));
  if (
    manifest?.schema !== 1 ||
    manifest.target !== target ||
    manifest.executable !== name ||
    !/^[0-9a-f]{64}$/.test(manifest.sha256)
  ) {
    throw new Error(`Invalid ${manifestPath} for ${target}`);
  }
  const executable = resolve(payload, name);
  const metadata = await lstat(executable);
  if (!metadata.isFile() || (!windows && (metadata.mode & 0o111) === 0)) {
    throw new Error(`${executable} must be an executable file`);
  }
  const actual = createHash("sha256")
    .update(await readFile(executable))
    .digest("hex");
  if (actual !== manifest.sha256) {
    throw new Error(
      `CLI SHA-256 mismatch: expected ${manifest.sha256}, got ${actual}`,
    );
  }
  // Help checks the Cloud command without reading a profile or signing in.
  execFileSync(executable, ["workspaces", "--help"], { timeout: 15000 });
}

if (
  process.argv[1] &&
  resolve(process.argv[1]) === fileURLToPath(import.meta.url)
) {
  await verifyPackagedCli(...process.argv.slice(2));
}
