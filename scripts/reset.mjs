import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import { type } from "node:os";
import { dirname, isAbsolute, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import {
  checkInterrupt,
  contains,
  findLinuxMountOverlap,
  overlaps,
  walkTargets,
} from "./reset-storage.mjs";

const profiles = {
  dev: ["ai.antiburn.desktop.debug", "antiburn-debug"],
  release: ["ai.antiburn.desktop", "antiburn"],
};
const macosFolderServices = [
  "SystemPolicyDocumentsFolder",
  "SystemPolicyDesktopFolder",
  "SystemPolicyDownloadsFolder",
];
const folderServiceStopGraceMs = 500;
const missingBundleRecovery =
  "Open the matching bundled app once, then quit it before retrying.";
const macosTerminals = new Map([
  ["Apple_Terminal", { name: "Terminal", id: "com.apple.Terminal" }],
  ["iTerm.app", { name: "iTerm2", id: "com.googlecode.iterm2" }],
  ["WezTerm", { name: "WezTerm", id: "com.github.wez.wezterm" }],
]);
const xdgDefaults = {
  XDG_DATA_HOME: ".local/share",
  XDG_CONFIG_HOME: ".config",
  XDG_CACHE_HOME: ".cache",
  XDG_STATE_HOME: ".local/state",
};
const providerPathVariables = [
  "CODEX_HOME",
  "CLAUDE_CONFIG_DIR",
  "GEMINI_HOME",
  "OPENCODE_CONFIG_DIR",
  "OPENCODE_DATA_DIR",
  "PI_AGENT_DIR",
  "PI_CODING_AGENT_DIR",
  "PI_CONFIG_DIR",
];
const env = process.env;
const swiftScript = fileURLToPath(
  new URL("./reset-macos.swift", import.meta.url),
);

function stop(message) {
  throw new Error(message);
}

/** Capture the path values. On Linux, prove Node did not replace any bytes. */
function readPathEnvironment() {
  const names = ["HOME", ...Object.keys(xdgDefaults), ...providerPathVariables];
  const paths = Object.fromEntries(names.map((name) => [name, env[name]]));
  if (process.platform !== "linux") return paths;

  let original;
  try {
    original = fs.readFileSync("/proc/self/environ");
  } catch {
    stop(
      "Could not read the original Linux environment. Check /proc access before resetting.",
    );
  }
  const unverified = new Set(names.filter((name) => paths[name] !== undefined));
  for (let start = 0; start < original.length;) {
    const end = original.indexOf(0, start);
    if (end < 0) stop("Could not read a complete original Linux environment.");
    const entry = original.subarray(start, end);
    start = end + 1;
    const separator = entry.indexOf(0x3d);
    if (separator < 0) continue;
    const name = entry.toString("latin1", 0, separator);
    if (!Object.hasOwn(paths, name)) continue;
    const value = paths[name];
    if (
      value === undefined ||
      !entry.subarray(separator + 1).equals(Buffer.from(value))
    )
      stop(
        `Could not verify ${name} as valid UTF-8 in the original environment.`,
      );
    unverified.delete(name);
  }
  if (unverified.size) {
    const [name] = unverified;
    stop(
      `Could not verify ${name} in the original Linux environment. Export it before running reset.`,
    );
  }
  return paths;
}

function root(name, value) {
  const [prefix, ...parts] = value.split("/");
  const forbidden = new Set([
    "",
    ".",
    "..",
    ...Object.values(profiles).map(([id]) => id),
  ]);
  if (
    prefix ||
    !parts.length ||
    parts.some((part) => forbidden.has(part)) ||
    /[\x00-\x1f]/.test(value)
  ) {
    stop(
      `Set ${name} to an absolute directory outside Desktop profiles, without empty, . or .. components.`,
    );
  }
  return value;
}

function resolveHome(configured) {
  try {
    const info = fs.lstatSync(configured);
    if (info.isSymbolicLink())
      return stop("HOME itself must not be a symbolic link.");
    if (!info.isDirectory()) return stop("HOME must be an existing directory.");
    const bytes = fs.realpathSync.native(configured, { encoding: "buffer" });
    const resolved = bytes.toString("utf8");
    if (!Buffer.from(resolved).equals(bytes))
      stop("HOME resolves to a path that is not valid UTF-8.");
    return root("HOME", resolved);
  } catch (error) {
    if (!error.code) throw error;
    stop(
      `Could not inspect HOME (${error.code}). Check its path and permissions.`,
    );
  }
}

function macosTargets(home, id, logName) {
  const library = [
    ...["Application Support", "Caches", "Logs", "WebKit", "HTTPStorages"].map(
      (name) => [`${name}/${id}`, "directory"],
    ),
    [`Logs/${logName}`, "directory"],
    [`Saved Application State/${id}.savedState`, "directory"],
    [`Preferences/${id}.plist`, "file"],
    [`Cookies/${id}.binarycookies`, "cookie"],
    [`HTTPStorages/${id}.binarycookies`, "file"],
  ];
  return library.map(([name, kind]) => ({
    path: join(home, "Library", name),
    kind,
    label: `~/Library/${name}`,
  }));
}

function storageIdentity(info) {
  return info && `${info.dev}:${info.ino}`;
}

// A bind mount can expose the same directory under a different name.
function overlapsStorageIdentity(target, boundaries, visited) {
  for (let path = target; path !== "/"; path = dirname(path)) {
    const identity = storageIdentity(
      fs.lstatSync(path, { bigint: true, throwIfNoEntry: false }),
    );
    if (boundaries.has(identity) || (path === target && visited.has(identity)))
      return true;
  }
  return false;
}

// Record each component the provider path depends on, even when the final
// path is elsewhere or a link points to storage that does not exist yet.
function protectedPath(path, visitedPaths) {
  const pending = path.split("/").reverse();
  let resolved = "/";
  let links = 0;
  while (pending.length) {
    const part = pending.pop();
    if (!part) continue;
    const next = `${resolved === "/" ? "" : resolved}/${part}`;
    // Inspect "." and ".." before collapsing them so access errors still stop the reset.
    const info = fs.lstatSync(next, { bigint: true, throwIfNoEntry: false });
    if (part === ".") continue;
    if (part === "..") {
      resolved = dirname(resolved);
      continue;
    }
    visitedPaths.set(next, storageIdentity(info));
    if (info?.isSymbolicLink()) {
      if (++links > 40) stop("Too many symbolic links.");
      const bytes = fs.readlinkSync(next, { encoding: "buffer" });
      const link = bytes.toString("utf8");
      if (!Buffer.from(link).equals(bytes))
        stop("A protected path has a link target that is not valid UTF-8.");
      if (isAbsolute(link)) resolved = "/";
      pending.push(...link.split("/").reverse());
      continue;
    }
    if (info && pending.length && !info.isDirectory())
      stop("A protected path component is not a directory.");
    resolved = next;
  }
  return resolved;
}

function checkBoundaries(home, targets, xdg, other, macos, pathEnv) {
  const protectedPaths = [
    ...[
      ".amp",
      ".antiburn",
      ".claude",
      ".cline",
      ".codeium",
      ".codex",
      ".copilot",
      ".cursor",
      ".gemini",
      ".kiro",
      ".omp",
      ".opencode",
      ".pi",
    ].map((name) => join(home, name)),
    ...providerPathVariables.flatMap((name) =>
      pathEnv[name] ? [pathEnv[name]] : [],
    ),
  ];
  for (const [name, apps] of [
    ["XDG_CONFIG_HOME", ["antiburn", "opencode"]],
    ["XDG_DATA_HOME", ["amp", "devin", "opencode"]],
    ["XDG_STATE_HOME", ["opencode"]],
  ]) {
    const fallback = join(home, xdgDefaults[name]);
    // Keep ".." in an override until its symbolic links are resolved.
    for (const base of new Set([fallback, pathEnv[name] || fallback]))
      protectedPaths.push(...apps.map((app) => `${base}/${app}`));
  }
  const ideRoots = macos
    ? [join(home, "Library/Application Support")]
    : [join(home, ".config"), xdg.XDG_CONFIG_HOME];
  for (const base of ideRoots) {
    protectedPaths.push(
      ...[
        "Antigravity",
        "Claude",
        "Code",
        "Cursor",
        "Kiro",
        "Windsurf",
        "opencode",
      ].map((app) => join(base, app)),
    );
  }
  if (macos) {
    protectedPaths.push(
      ...macosTargets(home, ...other).map((target) => target.path),
    );
  } else {
    for (const [name, fallback] of Object.entries(xdgDefaults)) {
      for (const base of new Set([join(home, fallback), xdg[name]])) {
        protectedPaths.push(
          join(base, other[name === "XDG_STATE_HOME" ? 1 : 0]),
        );
        if (name === "XDG_CONFIG_HOME")
          protectedPaths.push(join(base, "autostart/antiburn.desktop"));
      }
    }
  }
  const comparable = (path) =>
    macos ? path.toLowerCase().normalize("NFD") : path;
  const cookieDirectory = join(home, "Library/Cookies");
  const otherCookie = join(cookieDirectory, `${other[0]}.binarycookies`);
  const boundaries = [];
  const visitedPaths = new Map();
  try {
    for (const path of protectedPaths) {
      const absolute = isAbsolute(path) ? path : `${process.cwd()}/${path}`;
      let boundary;
      try {
        boundary = protectedPath(absolute, visitedPaths);
      } catch (error) {
        // macOS can block both cookie lookups. Proceed only when the
        // parent is proved outside all selected directories.
        if (
          !macos ||
          absolute !== otherCookie ||
          !["EACCES", "EPERM"].includes(error.code) ||
          !fs.realpathSync
            .native(cookieDirectory, { encoding: "buffer" })
            .equals(Buffer.from(cookieDirectory))
        )
          throw error;
        boundary = absolute;
      }
      boundaries.push(comparable(boundary));
    }
  } catch {
    stop(
      "Could not resolve a protected storage path. Check provider paths before resetting.",
    );
  }
  const visited = Array.from(visitedPaths.keys(), comparable);
  const boundaryIdentities = new Set(
    boundaries.map((path) => visitedPaths.get(path)).filter(Boolean),
  );
  const visitedIdentities = new Set(
    Array.from(visitedPaths.values()).filter(Boolean),
  );
  let overlap = targets.find((target) => {
    const path = comparable(target.path);
    return (
      boundaries.some((boundary) => overlaps(path, boundary)) ||
      visited.some((component) => contains(path, component)) ||
      (!macos &&
        overlapsStorageIdentity(path, boundaryIdentities, visitedIdentities))
    );
  });
  if (!overlap && !macos && process.platform === "linux")
    overlap = findLinuxMountOverlap(targets, boundaries, visited);
  if (overlap)
    stop(
      `Cannot reset ${overlap.label}. It overlaps provider, shared, or other profile storage.`,
    );
}

function runTool(command, args) {
  const result = spawnSync(command, args, { encoding: "utf8" });
  if (result.error)
    stop(
      `Could not start ${command} (${result.error.code}). Check that it is installed and executable on PATH.`,
    );
  return result;
}

function unrelatedFuseWarnings(stderr, target) {
  const lines = stderr.trimEnd().split(/\r?\n/);
  for (let index = 0; index < lines.length; index += 2) {
    const warning =
      /^lsof: WARNING: can't stat\(\) (?:fuse\.gvfsd-fuse file system (\/run\/user\/\d+\/gvfs)|fuse\.portal file system (\/run\/user\/\d+\/doc))$/.exec(
        lines[index],
      );
    if (
      !warning ||
      overlaps(target, warning[1] ?? warning[2]) ||
      lines[index + 1]?.trim() !== "Output information may be incomplete."
    )
      return false;
  }
  return true;
}

function checkClosed(command, args, label, target, macos) {
  const result = runTool(command, args);
  // lsof can return one process and still exit 1 for other files.
  if (result.status === 0 || result.stdout) {
    const ids = new Set(
      [...result.stdout.matchAll(/^p?(\d+)$/gm)].map((match) => match[1]),
    );
    const processes = ids.size ? ` PIDs: ${[...ids].join(", ")}.` : "";
    if (!target)
      stop(
        `Quit both Antiburn Desktop profiles and stop any running antiburn CLI commands before resetting.${processes}`,
      );
    stop(
      `Close Antiburn and other Desktop storage readers before resetting. Storage: ${label}.${processes}`,
    );
  }
  const stderr =
    target && !macos && unrelatedFuseWarnings(result.stderr, target)
      ? ""
      : result.stderr.trim();
  if (result.status !== 1 || stderr) {
    const detail = stderr ? ` ${JSON.stringify(stderr)}.` : "";
    stop(
      `Could not check ${label} with ${command} (exit ${result.status ?? result.signal}).${detail} Check process and file access.`,
    );
  }
}

function checkAppClosed() {
  checkClosed("pgrep", ["-x", "antiburn"], "the antiburn process");
}

/** Use the shell's terminal hint only for an explicit user confirmation. */
function macosTerminal() {
  if (env.SSH_CONNECTION || env.SSH_TTY || env.TMUX || env.STY) return;
  const terminal = macosTerminals.get(env.TERM_PROGRAM);
  if (!terminal) return;
  if (env.__CFBundleIdentifier && env.__CFBundleIdentifier !== terminal.id) return;
  return terminal;
}

/** Reset three folder services for one app. Report a missing app separately. */
async function resetMacosFolderAccess(id, signal) {
  const failed = [];
  let unknownBundles = 0;
  for (const service of macosFolderServices) {
    await checkInterrupt(signal);
    checkAppClosed();
    const timeout = AbortSignal.timeout(10_000);
    const stopService = AbortSignal.any([signal, timeout]);
    const child = spawn("/usr/bin/tccutil", ["reset", service, id], {
      stdio: ["ignore", "ignore", "pipe"],
      signal: stopService,
    });
    let stderr = "";
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => {
      stderr += chunk.slice(0, 4096 - stderr.length);
    });
    const result = await new Promise((done) => {
      let error;
      let killTimer;
      const allowGracePeriod = () => {
        killTimer = setTimeout(() => {
          // A child can ignore SIGTERM. Check for exit before escalating.
          if (child.exitCode === null && child.signalCode === null)
            child.kill("SIGKILL");
        }, folderServiceStopGraceMs);
      };
      child.on("error", (failure) => {
        error = failure;
      });
      if (stopService.aborted) allowGracePeriod();
      else stopService.addEventListener("abort", allowGracePeriod, { once: true });
      // Wait for the command to stop even if cancellation emits an error first.
      child.once("close", (status, terminated) => {
        clearTimeout(killTimer);
        stopService.removeEventListener("abort", allowGracePeriod);
        done({ status, terminated, error });
      });
    });
    signal.throwIfAborted();
    if (result.status !== 0 || result.error) {
      if (
        !result.error &&
        !result.terminated &&
        /no such bundle identifier/i.test(stderr)
      )
        unknownBundles++;
      const reason = timeout.aborted
        ? "ETIMEDOUT"
        : (result.error?.code ?? result.terminated ?? `exit ${result.status}`);
      failed.push(`${service} (${reason})`);
    }
  }
  await checkInterrupt(signal);
  if (failed.length) {
    return {
      message: `Could not reset macOS folder access for ${id}: ${failed.join(", ")}.`,
      unknownBundle: unknownBundles === macosFolderServices.length,
    };
  }
  console.log(`Reset macOS Files and Folders permissions for ${id}.`);
}

function checkReaders(target, macos) {
  checkClosed(
    "lsof",
    ["-nP", "-Fp", target.kind === "directory" ? "+D" : "--", target.path],
    target.label,
    target.path,
    macos,
  );
}

function dbus(destination, path, method, ...args) {
  const result = runTool("gdbus", [
    "call",
    "--session",
    "--dest",
    destination,
    "--object-path",
    path,
    "--method",
    method,
    ...args,
  ]);
  return result.status === 0 ? result.stdout.trim() : "";
}

function linuxCredentialItems(owner, service) {
  const result = dbus(
    owner,
    "/org/freedesktop/secrets",
    "org.freedesktop.Secret.Service.SearchItems",
    `{'service': '${service}'}`,
  );
  const item = "'(?:/[A-Za-z0-9_]+)+'";
  const array = `(?:@ao \\[\\]|\\[objectpath (${item}(?:, ${item})*)\\])`;
  const reply = new RegExp(`^\\(${array}, ${array}\\)$`).exec(result);
  if (!reply)
    stop(
      "Could not check Desktop credentials. Check Secret Service access and retry.",
    );
  if (reply[2])
    stop("Unlock the Desktop keyring in your password manager and retry.");
  return reply[1]?.split(", ").map((path) => path.slice(1, -1)) ?? [];
}

function prepareLinuxCredentials(services) {
  const bus = ["org.freedesktop.DBus", "/org/freedesktop/DBus"];
  const name = "org.freedesktop.secrets";
  dbus(...bus, "org.freedesktop.DBus.StartServiceByName", name, "0");
  // Item paths belong to this connection. A replacement can reuse them.
  const owner = /^\('(:[A-Za-z0-9_.-]+)',\)$/.exec(
    dbus(...bus, "org.freedesktop.DBus.GetNameOwner", name),
  )?.[1];
  if (!owner)
    stop(
      "Could not check Desktop credentials. Check Secret Service access and retry.",
    );
  for (const service of services) linuxCredentialItems(owner, service);
  return owner;
}

async function clearLinuxCredentials(owner, services, signal) {
  const items = services.map((service) => [
    service,
    linuxCredentialItems(owner, service),
  ]);
  for (const [service, paths] of items) {
    for (const path of paths) {
      await checkInterrupt(signal);
      const reply = dbus(owner, path, "org.freedesktop.Secret.Item.Delete");
      if (!reply)
        stop(
          "Could not clear Desktop credentials. Check Secret Service access and retry.",
        );
      if (reply !== "(objectpath '/',)")
        stop(
          `Secret Service needs confirmation to delete a credential for ${service}. Remove the matching credential in your password manager and retry.`,
        );
    }
  }
  if (services.some((service) => linuxCredentialItems(owner, service).length))
    stop(
      "Some Desktop credentials remain. Check the Desktop keyring and retry.",
    );
}

function openKeychain(services, signal) {
  const child = spawn("swift", [swiftScript, ...services], {
    stdio: ["pipe", "pipe", "ignore"],
    signal,
  });
  // If Swift exits before reading a command, read its final reply or exit status.
  child.stdin.on("error", () => {});
  const exited = new Promise((done) => {
    let failure;
    child.once("error", (error) => {
      failure = error.code;
    });
    child.once("close", (status, terminated) =>
      done(failure ?? status ?? terminated),
    );
  });
  const lines = createInterface({ input: child.stdout, crlfDelay: Infinity })[
    Symbol.asyncIterator
  ]();
  return {
    async expect(expected, action) {
      const { value } = await lines.next();
      if (value === expected) return;
      if (value?.startsWith("error ")) stop(value.slice(6));
      if (value === undefined) {
        stop(
          `Could not ${action}. Swift helper exited with status ${await exited}. Run swiftc -typecheck scripts/reset-macos.swift to check Swift and the helper.`,
        );
      }
      stop(`Could not ${action}. The Swift helper gave an unexpected reply.`);
    },
    send(command) {
      child.stdin.write(`${command}\n`);
    },
    async close() {
      child.stdin.end();
      return exited;
    },
  };
}

async function confirmReset(confirmation, signal) {
  signal.throwIfAborted();
  const input = process.stdin;
  const expected = Buffer.from(`${confirmation}\n`);
  process.stdout.write(`Type "${confirmation}" to continue: `);
  if (input.readableEnded) return false;
  return new Promise((resolve, reject) => {
    let matched = 0;
    function stopReading() {
      input.off("data", read);
      input.off("end", cancel);
      input.off("error", fail);
      signal.removeEventListener("abort", cancel);
      // Keep the terminal flowing so input typed before the next prompt is discarded.
    }
    function cancel() {
      stopReading();
      resolve(false);
    }
    function fail(error) {
      stopReading();
      reject(error);
    }
    function read(chunk) {
      // Only a line feed ends the record. A quoted carriage return is literal input.
      const newline = chunk.indexOf(0x0a);
      const part = newline === -1 ? chunk : chunk.subarray(0, newline + 1);
      if (!part.equals(expected.subarray(matched, matched + part.length))) {
        cancel();
        return;
      }
      matched += part.length;
      if (matched === expected.length) {
        stopReading();
        resolve(true);
      }
    }
    input.on("data", read);
    input.once("end", cancel);
    input.once("error", fail);
    signal.addEventListener("abort", cancel, { once: true });
  });
}

async function reset(profile, signal) {
  const macos = type() === "Darwin";
  if (!macos && type() !== "Linux")
    stop("Desktop reset requires macOS or Linux.");
  const pathEnv = readPathEnvironment();
  const configured = root("HOME", pathEnv.HOME ?? "");
  const home = resolveHome(configured);
  const [id, logName] = profiles[profile];
  const other = profiles[profile === "dev" ? "release" : "dev"];
  const services = [id, `${id}.typesafe`];
  const xdg = {};
  if (!macos) {
    for (const [name, fallback] of Object.entries(xdgDefaults)) {
      const path = root(name, pathEnv[name] || join(home, fallback));
      xdg[name] = contains(configured, path)
        ? `${home}${path.slice(configured.length)}`
        : path;
    }
  }
  const layout = macos
    ? macosTargets(home, id, logName)
    : Object.entries(xdg).map(([name, path]) => ({
        path: join(path, name === "XDG_STATE_HOME" ? `${logName}/logs` : id),
        kind: "directory",
        label: `${profile} storage under ${name}`,
      }));
  const targets = layout.filter(
    (target, index) =>
      layout.findIndex(({ path }) => path === target.path) === index,
  );
  const [dataDirectory] = targets;
  const database = join(dataDirectory.path, `${logName}.sqlite3`);
  const databaseFiles = ["", "-wal", "-shm", "-journal"].map((suffix) => ({
    path: database + suffix,
    label: database + suffix,
    kind: "file",
  }));

  function checkProfileBoundaries() {
    if (resolveHome(configured) !== home)
      stop("HOME changed during the reset. Check its path and retry.");
    checkBoundaries(home, targets, xdg, other, macos, pathEnv);
  }

  async function preflight() {
    checkProfileBoundaries();
    const states = await walkTargets(
      [...targets, ...databaseFiles],
      false,
      signal,
    );
    const existing = targets.filter((_, index) => states[index] === "present");
    checkAppClosed();
    for (const target of existing) checkReaders(target, macos);
    return existing;
  }

  function storageStillExists(target) {
    stop(
      `Desktop storage still exists after removal: ${target.label}. Keep Desktop closed and stop any process that can recreate this storage.`,
    );
  }

  async function verifyRemoval() {
    const otherTargets = targets.slice(1);
    const states = await walkTargets(otherTargets, false, signal);
    // Desktop can reopen the database while the other checks or the data walk run.
    checkAppClosed();
    const [dataState] = await walkTargets([dataDirectory], false, signal);
    checkAppClosed();
    await checkInterrupt(signal);
    let remaining = otherTargets[states.indexOf("present")];
    // A process can recreate the database and exit during the last process check.
    if (
      !remaining &&
      (dataState === "present" ||
        fs.lstatSync(dataDirectory.path, { throwIfNoEntry: false }))
    )
      remaining = dataDirectory;
    if (remaining) storageStillExists(remaining);
    return states.includes("protected");
  }

  console.log(
    "Quit both Desktop profiles and stop any running antiburn CLI commands.",
  );
  console.log(
    `This permanently deletes the ${profile} Desktop data, logs, and credentials.`,
  );
  if (macos)
    console.log(`This also resets macOS Files and Folders permissions for ${id}.`);
  console.log(`Database: ${database}`);
  console.log(
    "Match its folder with Settings > About > Data folder in Desktop.",
  );
  if (!fs.lstatSync(database, { throwIfNoEntry: false })) {
    console.log(
      "The database is already absent. You can still reset the remaining profile data.",
    );
  }
  const confirmed = await confirmReset(`reset ${profile}`, signal);
  await checkInterrupt(signal);
  if (!confirmed) {
    console.log("Reset cancelled.");
    return;
  }

  let keychain;
  let started = false;
  let credentialsCleared = false;
  let preferencesStarted = false;
  const deleted = [];
  let removing;
  try {
    await preflight();
    let owner;
    if (macos) {
      keychain = openKeychain(services, signal);
      await keychain.expect("ready", "prepare the Desktop keychain");
    } else {
      owner = prepareLinuxCredentials(services);
    }
    // Unlocking can wait for the user. Check again before deleting anything.
    const existing = await preflight();
    await checkInterrupt(signal);
    started = true;
    if (keychain) {
      keychain.send("clear credentials");
      await keychain.expect("credentials cleared", "clear Desktop credentials");
    } else {
      await clearLinuxCredentials(owner, services, signal);
    }
    credentialsCleared = true;
    await checkInterrupt(signal);
    checkAppClosed();
    for (const target of existing) {
      // A reader can open this target after the second preflight.
      checkReaders(target, macos);
      await checkInterrupt(signal);
      // Credential cleanup and reader checks can give provider paths time to change.
      checkProfileBoundaries();
      removing = target.label;
      const [state] = await walkTargets([target], true, signal);
      if (state === "present") deleted.push(removing);
      removing = undefined;
    }
    if (keychain) {
      await checkInterrupt(signal);
      preferencesStarted = true;
      keychain.send("clear preferences");
      await keychain.expect("preferences cleared", "clear Desktop preferences");
      const status = await keychain.close();
      if (status !== 0)
        stop(
          `The macOS preferences cleanup did not finish. Swift helper exited with status ${status}.`,
        );
    }
    if (macos) {
      // Check that the profile stays closed and its storage remains absent.
      checkAppClosed();
      const states = await walkTargets(targets, false, signal, { shallow: true });
      const remaining = targets[states.indexOf("present")];
      if (remaining) storageStillExists(remaining);
      checkAppClosed();
      const failure = await resetMacosFolderAccess(id, signal);
      if (failure) {
        if (!failure.unknownBundle) stop(failure.message);
        const terminal = profile === "dev" ? macosTerminal() : undefined;
        if (!terminal) {
          stop(
            `${failure.message} macOS did not find this bundle ID. ${missingBundleRecovery}`,
          );
        }
        console.log(`${failure.message} macOS did not find the debug bundle.`);
        console.log(
          `Your shell reports ${terminal.name} (${terminal.id}). If macOS puts your Antiburn dev folder requests under this app, you can reset its Documents, Desktop, and Downloads access. This affects all commands that run in ${terminal.name}.`,
        );
        const confirmed = await confirmReset(`reset ${terminal.id}`, signal);
        await checkInterrupt(signal);
        if (!confirmed) {
          stop(`Skipped the folder access reset for ${terminal.name}. ${missingBundleRecovery}`);
        }
        const terminalFailure = await resetMacosFolderAccess(terminal.id, signal);
        if (terminalFailure) stop(terminalFailure.message);
      }
    }
    const protectedCookies = await verifyRemoval();
    if (protectedCookies) {
      console.error(
        `macOS denied access to ~/Library/Cookies/${id}.binarycookies. This legacy cookie may remain. Check that exact file from a terminal with access.`,
      );
      console.log(
        `Deleted the ${profile} Desktop credentials and all accessible profile data.`,
      );
    } else {
      console.log(`Deleted the ${profile} Desktop data and credentials.`);
    }
    console.log(
      `Verified that ${database} and its SQLite sidecars are absent.`,
    );
    console.log(`Start the ${profile} app to run onboarding again.`);
  } catch (error) {
    if (!started) throw error;
    console.error(signal.aborted ? "Reset interrupted." : error.message);
    console.error(
      `Reset incomplete. ${credentialsCleared ? "Selected Desktop credentials were cleared." : "Some selected Desktop credentials may have been removed."}`,
    );
    if (deleted.length) console.error(`Deleted: ${deleted.join(", ")}.`);
    if (removing)
      console.error(`Some files in ${removing} may already be gone.`);
    else if (!deleted.length) console.error("No Desktop files were removed.");
    if (keychain && !preferencesStarted)
      console.error("The macOS preferences cleanup did not run.");
    console.error(
      `Fix the reported problem, then rerun scripts/reset.sh ${profile}.`,
    );
    process.exitCode = 1;
  } finally {
    await keychain?.close();
  }
}

const [profile = "dev", ...extra] = process.argv.slice(2);
if (process.geteuid?.() === 0 || env.SUDO_UID) {
  console.error(
    "Reset stopped before deletion. Run scripts/reset.sh without sudo, from the OS login that runs Desktop.",
  );
  process.exitCode = 1;
} else if (extra.length || !Object.hasOwn(profiles, profile)) {
  console.error("Usage: scripts/reset.sh [dev|release]");
  process.exitCode = 2;
} else if (Number.parseInt(process.versions.node, 10) < 22) {
  console.error("Desktop reset requires Node.js 22 or later.");
  process.exitCode = 1;
} else if (!process.stdin.isTTY) {
  console.error("Run scripts/reset.sh in an interactive terminal.");
  process.exitCode = 1;
} else {
  const interrupt = new AbortController();
  const onInterrupt = () => interrupt.abort();
  process.on("SIGINT", onInterrupt);
  try {
    await reset(profile, interrupt.signal);
  } catch (error) {
    console.error(
      interrupt.signal.aborted ? "Reset interrupted." : error.message,
    );
    console.error(
      `Reset stopped before deletion. Fix the reported problem, then rerun scripts/reset.sh ${profile}.`,
    );
    process.exitCode = 1;
  } finally {
    process.stdin.destroy();
    process.off("SIGINT", onInterrupt);
  }
}
