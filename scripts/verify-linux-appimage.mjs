#!/usr/bin/env node

import { spawnSync } from "node:child_process";
import { mkdtemp, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import process from "node:process";
import { verifyPackagedCli } from "./verify-packaged-cli.mjs";

const HOST_LIBRARY = "usr/lib/libwayland-client.so.0";
const CLI_PAYLOAD = "usr/lib/antiburn/cli-payload";

async function exists(path) {
  try {
    await stat(path);
    return true;
  } catch (error) {
    if (error?.code === "ENOENT") return false;
    throw error;
  }
}

async function main() {
  const [input, target, sealedManifest] = process.argv.slice(2);
  if (
    !input ||
    !sealedManifest ||
    !/^(x86_64|aarch64)-unknown-linux-gnu$/.test(target)
  ) {
    throw new Error(
      "Usage: verify-linux-appimage.mjs <AppImage> <Linux target> <sealed manifest>",
    );
  }

  const appImage = resolve(input);
  const artifact = basename(appImage);
  await stat(appImage);
  const work = await mkdtemp(join(tmpdir(), "antiburn-appimage-check-"));
  try {
    const result = spawnSync(appImage, ["--appimage-extract"], {
      cwd: work,
      env: { ...process.env, APPIMAGE_EXTRACT_AND_RUN: "1" },
      stdio: "ignore",
    });
    if (result.error) throw result.error;
    if (result.status !== 0) {
      throw new Error(
        `${artifact} extraction failed with status ${result.status ?? "unknown"}`,
      );
    }
    const appDir = join(work, "squashfs-root");
    if (await exists(join(appDir, HOST_LIBRARY))) {
      throw new Error(`${artifact} bundles ${HOST_LIBRARY}`);
    }
    try {
      await verifyPackagedCli(
        join(appDir, CLI_PAYLOAD),
        target,
        sealedManifest,
      );
    } catch (error) {
      throw new Error(`${artifact}: ${error.message}`);
    }
    console.log(`${artifact} uses the host Wayland client library`);
    console.log(`${artifact} CLI payload matches its manifest for ${target}`);
  } finally {
    await rm(work, { recursive: true, force: true });
  }
}

main().catch((error) => {
  console.error(error instanceof Error ? error.message : String(error));
  process.exitCode = 1;
});
