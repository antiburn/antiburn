import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

const SCRIPT = join(
  dirname(fileURLToPath(import.meta.url)),
  "verify-linux-appimage.mjs",
);
const TARGET = "x86_64-unknown-linux-gnu";
const CLI_BYTES = '#!/bin/sh\ntest "$*" = "workspaces --help"\n';
const LOCAL_CLI = "#!/bin/sh\nexit 2\n";
const MANIFEST = {
  schema: 1,
  target: TARGET,
  executable: "antiburn-cli",
  sha256: createHash("sha256").update(CLI_BYTES).digest("hex"),
};
const LOCAL_MANIFEST = JSON.stringify({
  ...MANIFEST,
  sha256: createHash("sha256").update(LOCAL_CLI).digest("hex"),
});

async function appImageFixture(
  t,
  {
    bundled = false,
    cli = CLI_BYTES,
    executable = true,
    extraFile = false,
    manifest = JSON.stringify(MANIFEST),
    sealed = manifest ?? JSON.stringify(MANIFEST),
  } = {},
) {
  const directory = await mkdtemp(join(tmpdir(), "antiburn-appimage-test-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const appImage = join(directory, "antiburn.AppImage");
  const expected = join(directory, "sealed-cli.json");
  await writeFile(expected, `${sealed}\n`);
  await writeFile(
    appImage,
    `#!/bin/sh
set -eu
test "\${1:-}" = --appimage-extract
mkdir -p squashfs-root/usr/lib
${bundled ? "printf bundled > squashfs-root/usr/lib/libwayland-client.so.0" : ":"}
cd squashfs-root/usr/lib
mkdir -p antiburn/cli-payload
cd antiburn/cli-payload
echo '{}' > native-dependencies.json
${extraFile ? "touch example.json" : ":"}
${
  manifest === null
    ? ":"
    : `cat > manifest.json <<'MANIFEST'
${manifest}
MANIFEST`
}
${
  cli === null
    ? ":"
    : `printf '%s' '${cli}' > antiburn-cli
chmod ${executable ? "755" : "644"} antiburn-cli`
}
`,
  );
  await chmod(appImage, 0o755);
  return [SCRIPT, appImage, TARGET, expected];
}

test("accepts an AppImage with a valid CLI that uses the host Wayland client", async (t) => {
  const subject = await appImageFixture(t);
  const output = execFileSync(process.execPath, subject, {
    encoding: "utf8",
  });

  assert.match(output, /uses the host Wayland client library/);
  assert.match(
    output,
    /CLI payload matches its manifest for x86_64-unknown-linux-gnu/,
  );
});

for (const [name, fixture, diagnostic] of [
  [
    "an extra CLI file",
    { extraFile: true },
    /Unexpected file in the packaged CLI payload/,
  ],
  [
    "a bundled Wayland client",
    { bundled: true },
    /bundles usr\/lib\/libwayland-client\.so\.0/,
  ],
  [
    "altered CLI bytes",
    { cli: "modified" },
    /antiburn\.AppImage: CLI SHA-256 mismatch: expected [0-9a-f]{64}, got [0-9a-f]{64}/,
  ],
  ["a missing CLI", { cli: null }, /ENOENT.*antiburn-cli/],
  ["a non-executable CLI", { executable: false }, /must be an executable file/],
  ["a missing manifest", { manifest: null }, /ENOENT.*manifest\.json/],
  ["a malformed manifest", { manifest: "{" }, /JSON|property name/],
  [
    "a replacement CLI and matching replacement manifest",
    {
      cli: LOCAL_CLI,
      manifest: LOCAL_MANIFEST,
      sealed: JSON.stringify(MANIFEST),
    },
    /differs from the sealed CLI manifest/,
  ],
  [
    "a sealed CLI without the Cloud command",
    { cli: LOCAL_CLI, manifest: LOCAL_MANIFEST },
    /Command failed: .*antiburn-cli workspaces --help/,
  ],
  [
    "a wrong target",
    {
      manifest: JSON.stringify({
        ...MANIFEST,
        target: "aarch64-unknown-linux-gnu",
      }),
    },
    /Invalid .*manifest\.json for x86_64/,
  ],
  [
    "an invalid hash",
    { manifest: JSON.stringify({ ...MANIFEST, sha256: "123" }) },
    /Invalid .*manifest\.json/,
  ],
]) {
  test(`rejects an AppImage with ${name}`, async (t) => {
    const subject = await appImageFixture(t, fixture);
    const result = spawnSync(process.execPath, subject, {
      encoding: "utf8",
    });

    assert.equal(result.status, 1);
    assert.match(result.stderr, diagnostic);
  });
}
