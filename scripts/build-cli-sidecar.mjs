import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const sidecarTargetDir = join(root, "apps/cli/target-sidecar");
const defaultOutput = join(root, "apps/desktop/src-tauri/cli-payload");
export const targets = [
  "aarch64-apple-darwin",
  "x86_64-apple-darwin",
  "aarch64-pc-windows-msvc",
  "x86_64-pc-windows-msvc",
  "aarch64-unknown-linux-gnu",
  "x86_64-unknown-linux-gnu",
];

/** Match the Cargo profile to its artifact path. Both profiles stage the same payload name. */
export function artifactPaths(
  target,
  targetDir = sidecarTargetDir,
  { debug = false, output = defaultOutput } = {},
) {
  const windows = target.includes("windows");
  return {
    source: join(
      targetDir,
      target,
      debug ? "debug" : "release",
      windows ? "antiburn-cli.exe" : "antiburn-cli",
    ),
    destination: join(output, windows ? "antiburn-cli.exe" : "antiburn-cli"),
  };
}

export function validateArchitecture(bytes, target) {
  if (!targets.includes(target))
    throw new Error(`Unsupported CLI target: ${target}`);
  const arm = target.startsWith("aarch64");
  let valid = false;
  if (target.includes("apple")) {
    valid =
      bytes.readUInt32LE(0) === 0xfeedfacf &&
      bytes.readUInt32LE(4) === (arm ? 0x100000c : 0x1000007);
  } else if (target.includes("windows")) {
    const pe = bytes.readUInt32LE(0x3c);
    valid =
      bytes.toString("ascii", 0, 2) === "MZ" &&
      bytes.readUInt32LE(pe) === 0x4550 &&
      bytes.readUInt16LE(pe + 4) === (arm ? 0xaa64 : 0x8664);
  } else {
    valid =
      bytes.toString("hex", 0, 4) === "7f454c46" &&
      bytes[4] === 2 &&
      bytes[5] === 1 &&
      bytes.readUInt16LE(18) === (arm ? 183 : 62);
  }
  if (!valid) throw new Error(`CLI architecture does not match ${target}`);
}

/** Build and seal the payload for the requested Cargo profile and feature. */
export function build(
  target,
  { debug = false, cloud = false, output = defaultOutput } = {},
) {
  if (!targets.includes(target))
    throw new Error("Pass one supported --target triple");
  const buildDirectory = join(sidecarTargetDir, cloud ? "cloud" : "local");
  const paths = artifactPaths(target, buildDirectory, { debug, output });
  const manifest = join(root, "apps/cli/Cargo.toml");
  const env = {
    ...process.env,
    CARGO_TARGET_DIR: buildDirectory,
  };
  // Node does not pass Cargo's inherited jobserver file descriptors to this child.
  delete env.CARGO_MAKEFLAGS;
  if (target.includes("windows")) {
    if (env.CARGO_ENCODED_RUSTFLAGS)
      env.CARGO_ENCODED_RUSTFLAGS += "\x1f-C\x1ftarget-feature=+crt-static";
    else env.RUSTFLAGS = `${env.RUSTFLAGS || ""} -C target-feature=+crt-static`;
  }
  execFileSync(
    process.env.CARGO || "cargo",
    [
      "build",
      "--locked",
      ...(debug ? [] : ["--release"]),
      ...(cloud ? ["--features", "cloud"] : []),
      "--manifest-path",
      manifest,
      "--target",
      target,
      "--bin",
      "antiburn-cli",
    ],
    { stdio: "inherit", env },
  );
  mkdirSync(output, { recursive: true });
  copyFileSync(paths.source, paths.destination);
  auditDependencies(paths.destination, target, output, { cloud, debug });
  finalize(target, output, { cloud });
}

export function validateNativeDependencies(output, target) {
  let dependencies;
  if (target.includes("windows")) {
    dependencies = [...output.matchAll(/^\s+([a-z0-9_.-]+\.dll)\s*$/gim)].map(
      (m) => m[1].toLowerCase(),
    );
    const system =
      /^(?:kernel32|ntdll|userenv|ws2_32|bcrypt|bcryptprimitives|advapi32|crypt32|secur32|shell32|combase|ole32|oleaut32|user32|gdi32|msvcrt|normaliz|iphlpapi|ncrypt|rpcrt4|version|winmm|psapi|dbghelp|ucrtbase)\.dll$|^api-ms-win-[a-z0-9-]+\.dll$/;
    const rejected = dependencies.filter((name) => !system.test(name));
    if (rejected.length)
      throw new Error(
        `CLI has non-system Windows dependencies: ${rejected.join(", ")}`,
      );
  } else if (target.includes("apple")) {
    dependencies = output
      .split("\n")
      .slice(1)
      .map((line) => line.trim().split(" ")[0])
      .filter(Boolean);
    if (
      dependencies.some(
        (name) =>
          !name.startsWith("/usr/lib/") && !name.startsWith("/System/Library/"),
      )
    )
      throw new Error("CLI has an unbundled macOS dependency");
  } else {
    dependencies = [...output.matchAll(/\(NEEDED\).*\[([^\]]+)\]/g)].map(
      (m) => m[1],
    );
    if (
      dependencies.some(
        (name) =>
          !/^(?:libc|libm|libgcc_s|libpthread|libdl|librt|libresolv)\.so(?:\.\d+)*$|^ld-linux-[a-z0-9_-]+\.so(?:\.\d+)*$/.test(
            name,
          ),
      )
    )
      throw new Error("CLI has an unbundled Linux dependency");
  }
  if (!dependencies.length)
    throw new Error(
      "Native CLI dependency inspection produced no dependencies",
    );
  return dependencies;
}

function auditDependencies(binary, target, destination, { cloud, debug }) {
  let output;
  if (target.includes("windows")) {
    output = execFileSync(
      "powershell.exe",
      [
        "-NoProfile",
        "-File",
        join(root, "scripts/cli-native-dependencies.ps1"),
        "-Binary",
        binary,
      ],
      { encoding: "utf8" },
    );
  } else if (target.includes("apple")) {
    output = execFileSync("otool", ["-L", binary], { encoding: "utf8" });
  } else {
    output = execFileSync("readelf", ["-d", binary], { encoding: "utf8" });
  }
  writeFileSync(
    join(destination, "native-dependencies.json"),
    JSON.stringify(
      {
        target,
        cloud,
        profile: debug ? "debug" : "release",
        dependencies: validateNativeDependencies(output, target),
      },
      null,
      2,
    ) + "\n",
  );
}

/** Only release runners can execute the prepared payload. Local builds can cross-compile. */
export function finalize(
  target,
  directory = defaultOutput,
  { cloud = false, probe = false } = {},
) {
  if (!targets.includes(target))
    throw new Error("Pass one supported --target triple");
  const { destination: executablePath } = artifactPaths(
    target,
    sidecarTargetDir,
    { output: directory },
  );
  const bytes = readFileSync(executablePath);
  validateArchitecture(bytes, target);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  const auditPath = join(directory, "native-dependencies.json");
  const audit = JSON.parse(readFileSync(auditPath, "utf8"));
  if (audit.target !== target)
    throw new Error("CLI audit target does not match the payload");
  if (audit.cloud !== cloud)
    throw new Error("CLI audit does not match the requested Cloud feature");
  if (probe && cloud) {
    // Windows hides these commands from top-level help. Ask for one directly.
    execFileSync(executablePath, ["workspaces", "--help"], { timeout: 15000 });
  }
  writeFileSync(
    auditPath,
    JSON.stringify({ ...audit, sha256 }, null, 2) + "\n",
  );
  const version = /^version = "([^"]+)"/m.exec(
    readFileSync(join(root, "apps/cli/Cargo.toml"), "utf8"),
  )[1];
  writeFileSync(
    join(directory, "manifest.json"),
    JSON.stringify(
      {
        schema: 1,
        target,
        executable: executablePath.split(/[\\/]/).at(-1),
        version,
        sha256,
        delivery_protocols: ["delivery-v1"],
      },
      null,
      2,
    ) + "\n",
  );
}

if (
  process.argv[1] &&
  resolve(process.argv[1]) === fileURLToPath(import.meta.url)
) {
  const target = process.argv[process.argv.indexOf("--target") + 1];
  const outputIndex = process.argv.indexOf("--output");
  const output =
    outputIndex === -1 ? undefined : resolve(process.argv[outputIndex + 1]);
  const cloud = process.argv.includes("--cloud");
  if (process.argv.includes("--finalize"))
    finalize(target, output, { cloud, probe: true });
  else
    build(target, {
      debug: process.argv.includes("--debug"),
      cloud,
      output,
    });
}
