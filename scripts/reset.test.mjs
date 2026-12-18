import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const script = join(import.meta.dirname, "reset.sh");
const macosTerminal = (() => {
  if (process.platform !== "darwin") return null;
  const directory = mkdtempSync(join(tmpdir(), "reset-terminal-"));
  process.once("exit", () =>
    rmSync(directory, { recursive: true, force: true }),
  );
  const executable = join(directory, "terminal");
  execFileSync("/usr/bin/swiftc", [
    join(import.meta.dirname, "reset-test-terminal.swift"),
    "-o",
    executable,
  ]);
  return executable;
})();
const profiles = ["dev", "release"];
const desktop = join(import.meta.dirname, "../apps/desktop/src-tauri");
const identifiers = Object.fromEntries(
  [
    ["dev", "tauri.debug.conf.json"],
    ["release", "tauri.conf.json"],
  ].map(([profile, config]) => [
    profile,
    JSON.parse(readFileSync(join(desktop, config), "utf8")).identifier,
  ]),
);
const logNames = { dev: "antiburn-debug", release: "antiburn" };

function folderAccessCommands(profile, id = identifiers[profile]) {
  return ["Documents", "Desktop", "Downloads"].map((folder) => [
    "reset",
    `SystemPolicy${folder}Folder`,
    id,
  ]);
}

test("reset fixtures match the Desktop storage names and CLI defaults", () => {
  const cliConfig = readFileSync(
    join(import.meta.dirname, "../apps/cli/src/config.rs"),
    "utf8",
  );
  const store = readFileSync(join(desktop, "src/store/mod.rs"), "utf8");
  const app = readFileSync(join(desktop, "src/lib.rs"), "utf8");
  assert.equal(
    cliConfig.match(/const DEFAULT_APP_IDENTIFIER: &str = "([^"]+)"/)?.[1],
    identifiers.release,
  );
  assert.equal(
    cliConfig.match(/const DEFAULT_DATABASE_FILENAME: &str = "([^"]+)"/)?.[1],
    `${logNames.release}.sqlite3`,
  );
  assert.deepEqual(
    store
      .match(/fn database_file\(\)[\s\S]*?\n}/)?.[0]
      .match(/"[^"]+\.sqlite3"/g),
    profiles.map((profile) => `"${logNames[profile]}.sqlite3"`),
  );
  assert.deepEqual(
    app.match(/let log_directory_name = [\s\S]*?};/)?.[0].match(/"[^"]+"/g),
    profiles.map((profile) => `"${logNames[profile]}"`),
  );
});

function seed(path) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, path);
  return path;
}

function profileFiles(home, os, profile, config) {
  const id = identifiers[profile];
  const app = logNames[profile];
  const database = `${app}.sqlite3`;
  if (os === "Linux") {
    return [
      join(home, ".local/share", id, database),
      join(config, id, "settings"),
      join(home, ".cache", id, "cache"),
      join(home, ".local/state", app, "logs/session.log"),
    ];
  }
  const library = join(home, "Library");
  return [
    join(library, "Application Support", id, database),
    ...["Caches", "Logs", "WebKit", "HTTPStorages"].map((dir) =>
      join(library, dir, id, "sample"),
    ),
    join(library, "Logs", app, "session.log"),
    join(library, "Saved Application State", `${id}.savedState`, "state"),
    join(library, "Preferences", `${id}.plist`),
    join(library, "Cookies", `${id}.binarycookies`),
    join(library, "HTTPStorages", `${id}.binarycookies`),
  ];
}

const resetCommands = ["dirname", "ln", "mv", "readlink"].map((name) => ({
  name,
  path: execFileSync("/bin/sh", ["-c", `command -v ${name}`], {
    encoding: "utf8",
  }).trim(),
}));

function setup(t, os) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "antiburn reset-")));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const home = join(root, "test home");
  const config = join(home, "xdg config");
  const bin = join(root, "bin");
  mkdirSync(bin);
  const credentials = join(root, "credentials.log");
  writeFileSync(credentials, "");
  const tccLog = join(root, "tccutil.log");
  writeFileSync(tccLog, "");
  // Only these real programs can run. Host credential and database tools stay off PATH.
  symlinkSync(process.execPath, join(bin, "node"));
  for (const { name, path } of resetCommands) {
    symlinkSync(path, join(bin, name));
  }
  const commands = {
    "direct-reset": `exec node -- "$TEST_RESET_MODULE" "$@"`,
    pgrep: `if [ -n "$TEST_RESTORE_ON_FINAL_PROCESS_CHECK" ] &&
   [ -f "$TMPDIR/final-data-walk" ] &&
   [ -d "$TEST_RESTORE_ON_FINAL_PROCESS_CHECK" ]; then
  mv "$TEST_RESTORE_ON_FINAL_PROCESS_CHECK" "$TEST_DATA_DIRECTORY" || exit 2
fi
if [ -n "$TEST_INTERRUPT_AFTER_CREDENTIALS" ] && [ -s "$TEST_CREDENTIALS" ]; then
  kill -INT "$PPID" || exit 2
fi
if [ -n "$TEST_ANTIBURN_RUNNING" ] ||
   { [ -n "$TEST_ANTIBURN_AFTER_CREDENTIALS" ] && [ -s "$TEST_CREDENTIALS" ]; } ||
   { [ -n "$TEST_ANTIBURN_AFTER_PREFERENCES" ] && [ -f "$TMPDIR/preferences-cleared" ]; } ||
   { [ -n "$TEST_ANTIBURN_DURING_FINAL_WALK" ] && [ -f "$TMPDIR/final-data-walk" ]; }; then
  echo 123
  exit 0
fi
exit 1`,
    lsof: `for arg do
  if [ "$arg" = "$TEST_READER_DIR" ]; then echo p123; fi
  if [ "$arg" = "$TEST_LATE_READER_DIR" ] && [ -f "$TMPDIR/keyring-prepared" ]; then echo p123; fi
  if [ "$arg" = "$TEST_READER_DURING_REMOVAL" ] && [ ! -e "$TEST_FIRST_FILE" ]; then echo p123; fi
  if [ -n "$TEST_PROVIDER_LINK_DURING_REMOVAL" ] &&
     [ "$arg" = "$TEST_LINK_TARGET" ] && [ ! -e "$TEST_FIRST_FILE" ]; then
    ln -s "$TEST_LINK_TARGET" "$TEST_PROVIDER_LINK_DURING_REMOVAL" || exit 2
  fi
 done
if [ -n "$TEST_LSOF_WARNING" ]; then printf '%s\\n' "$TEST_LSOF_WARNING" >&2; fi
exit 1`,
    swift: `if [ "$1" = "-" ]; then
  if [ -n "$TEST_INTERRUPT_STORAGE_HELPER" ] && [ -s "$TEST_CREDENTIALS" ]; then
    exec node "$TEST_INTERRUPT_STORAGE_HELPER"
  fi
  if [ -n "$TEST_RESTORE_DURING_VERIFY" ] &&
     [ -f "$TMPDIR/preferences-cleared" ] &&
     [ -d "$TEST_RESTORE_DURING_VERIFY" ]; then
    mv "$TEST_RESTORE_DURING_VERIFY" "$TEST_DATA_DIRECTORY" || exit 2
  fi
  if [ "$#" -eq 4 ] && [ "$4" = "$TEST_DATA_DIRECTORY" ] &&
     [ -f "$TMPDIR/preferences-cleared" ]; then
    printf 'walk\\n' >> "$TMPDIR/final-data-walk"
  fi
  PATH=/usr/bin:/bin exec /usr/bin/xcrun swift "$@"
fi
shift
if [ -n "$TEST_SWIFT_STARTUP_EXIT" ]; then exit "$TEST_SWIFT_STARTUP_EXIT"; fi
if [ -n "$TEST_KEYCHAIN_ERROR" ]; then printf 'error %s\\n' "$TEST_KEYCHAIN_ERROR"; exit 1; fi
if [ -n "$TEST_PREPARE_LINK" ]; then ln -s "$TEST_LINK_TARGET" "$TEST_PREPARE_LINK" || exit 2; fi
: > "$TMPDIR/keyring-prepared"
printf 'ready\\n'
IFS= read -r step || exit 0
[ "$step" = 'clear credentials' ] || exit 2
if [ -n "$TEST_KEYCHAIN_DELETE_ERROR" ]; then printf 'error %s\\n' "$TEST_KEYCHAIN_DELETE_ERROR"; exit 1; fi
printf '%s\\n' "$@" >> "$TEST_CREDENTIALS"
printf 'credentials cleared\\n'
IFS= read -r step || exit 0
[ "$step" = 'clear preferences' ] || exit 2
if [ -n "$TEST_RESTORE_DATA" ]; then mv "$TEST_RESTORE_DATA" "$TEST_DATA_DIRECTORY" || exit 2; fi
: > "$TMPDIR/preferences-cleared"
printf 'preferences cleared\\n'
if [ -n "$TEST_RESTORE_ON_SWIFT_EXIT" ]; then
  IFS= read -r unused || mv "$TEST_RESTORE_ON_SWIFT_EXIT" "$TEST_DATA_DIRECTORY" || exit 2
fi`,
    gdbus: `exec node "$TMPDIR/gdbus.mjs" "$@"`,
  };
  for (const [name, body] of Object.entries(commands)) {
    writeFileSync(join(bin, name), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
  }
  // Keep the host kernel's file and mount checks. Select only the profile layout.
  writeFileSync(
    join(root, "layout.mjs"),
    `import os from "node:os";
import fs from "node:fs";
import childProcess from "node:child_process";
import {PassThrough} from "node:stream";
import {syncBuiltinESMExports} from "node:module";
import {basename, dirname, join} from "node:path";
os.type = () => process.env.TEST_OS;
const spawn = childProcess.spawn;
childProcess.spawn = (command, args, options) => {
  if (basename(command) !== "tccutil") return spawn(command, args, options);
  const child = spawn(process.execPath, [join(process.env.TMPDIR, "tccutil.mjs"), command, ...args], options);
  if (process.env.TEST_IGNORE_TCC_SIGTERM)
    child.once("close", (_, signal) => fs.writeFileSync(join(process.env.TMPDIR, "tcc-exit"), signal ?? "exited"));
  return child;
};
// Never let a regression in how the command is started run the real tccutil.
const spawnSync = childProcess.spawnSync;
childProcess.spawnSync = (command, args, options) => {
  if (basename(command) === "tccutil") throw new Error("Use the async test tccutil");
  return spawnSync(command, args, options);
};
const open = fs.openSync;
fs.openSync = (path, ...args) => {
  const env = process.env;
  const restore = env.TEST_RESTORE_DURING_VERIFY;
  if (restore && String(path).endsWith("/Caches") &&
      fs.existsSync(join(env.TMPDIR, "preferences-cleared")) && fs.existsSync(restore)) {
    fs.renameSync(restore, env.TEST_DATA_DIRECTORY);
  }
  const finalData = env.TEST_DATA_DIRECTORY;
  if (finalData && basename(String(path)) === basename(finalData) &&
      fs.statSync(env.TEST_TCC_LOG).size > 0 &&
      fs.realpathSync.native(dirname(String(path))) === dirname(finalData)) {
    fs.appendFileSync(join(env.TMPDIR, "final-data-walk"), "walk\\n");
  }
  return open(path, ...args);
};
const interruptDirectory = process.env.TEST_INTERRUPT_IN_DIRECTORY;
if (interruptDirectory) {
  const unlink = fs.unlinkSync;
  fs.unlinkSync = (path) => {
    unlink(path);
    if (fs.realpathSync.native(dirname(String(path))) === interruptDirectory) {
      fs.unlinkSync = unlink;
      process.kill(process.pid, "SIGINT");
    }
  };
}
const env = process.env;
if (env.TEST_SECOND_CONFIRMATION && process.stdin.isTTY) {
  // Linux script can send EOF before the second prompt. Keep the test input open.
  const terminal = process.stdin;
  const input = new PassThrough();
  input.isTTY = terminal.isTTY;
  terminal.pipe(input, { end: false });
  input.once("close", () => terminal.destroy());
  Object.defineProperty(process, "stdin", { value: input });
  const write = process.stdout.write.bind(process.stdout);
  process.stdout.write = (message, ...args) => {
    const written = write(message, ...args);
    if (message === 'Type "reset com.github.wez.wezterm" to continue: ')
      queueMicrotask(() => input.end(env.TEST_SECOND_CONFIRMATION + "\\n"));
    return written;
  };
}
if (env.TEST_NODE_VERSION)
  Object.defineProperty(process.versions, "node", { value: env.TEST_NODE_VERSION });
if (env.TEST_UNDECODABLE_HOME) {
  const realpath = fs.realpathSync.native;
  fs.realpathSync.native = (path, options) => {
    if (path !== env.HOME) return realpath(path, options);
    const bytes = Buffer.concat([Buffer.from(path), Buffer.from([0xff])]);
    return options?.encoding === "buffer" ? bytes : bytes.toString("utf8");
  };
}
if (env.TEST_XDG_DEVICE) {
  const lstat = fs.lstatSync;
  fs.lstatSync = (path, options) => {
    const info = lstat(path, options);
    if (path === env.XDG_DATA_HOME && options?.bigint && info) {
      const provider = lstat(join(env.HOME, ".codex"), options);
      info.ino = provider.ino;
      info.dev = env.TEST_XDG_DEVICE === "same" ? provider.dev : provider.dev + 1n;
    }
    return info;
  };
}
if (env.TEST_MOUNTINFO) {
  const ids = JSON.parse(env.TEST_MOUNT_IDS);
  const read = fs.readFileSync;
  fs.readFileSync = (path, options) => {
    if (path === "/proc/self/mountinfo")
      return Buffer.from(env.TEST_MOUNTINFO).toString(options);
    const fd = /^\\/proc\\/self\\/fdinfo\\/(\\d+)$/.exec(String(path))?.[1];
    if (!fd) return read(path, options);
    const location = fs.readlinkSync("/proc/self/fd/" + fd);
    const [, id] = ids.find(([point]) =>
      location === point || location.startsWith(point === "/" ? "/" : point + "/")
    );
    return "mnt_id:\\t" + id + "\\n";
  };
}
if (env.TEST_MOVED_STORAGE_DIRECTORY) {
  const readlink = fs.readlinkSync;
  fs.readlinkSync = (path, options) => {
    const location = readlink(path, options);
    if (String(path).startsWith("/proc/self/fd/") &&
        Buffer.isBuffer(location) &&
        location.equals(Buffer.from(env.TEST_MOVED_STORAGE_DIRECTORY))) {
      return Buffer.from(join(env.TMPDIR, "moved directory"));
    }
    return location;
  };
}
if (env.TEST_STORAGE_HELPER_PID) {
  const report = console.error;
  console.error = (message, ...args) => {
    if (String(message).startsWith("Reset incomplete.")) {
      const pid = Number(fs.readFileSync(env.TEST_STORAGE_HELPER_PID, "utf8"));
      let state = "running";
      try {
        process.kill(pid, 0);
      } catch (error) {
        if (error.code !== "ESRCH") throw error;
        state = "exited";
      }
      fs.writeFileSync(env.TEST_STORAGE_HELPER_PID + ".state", state);
    }
    report(message, ...args);
  };
}
syncBuiltinESMExports();
`,
  );
  writeFileSync(
    join(root, "tccutil.mjs"),
    `import fs from "node:fs";
import {join} from "node:path";
import {setTimeout} from "node:timers/promises";
const [command, ...args] = process.argv.slice(2);
const [, service, bundle] = args;
const env = process.env;
fs.appendFileSync(env.TEST_TCC_LOG, JSON.stringify(args) + "\\n");
if (service === "SystemPolicyDownloadsFolder" && env.TEST_RESTORE_DURING_TCC_RESET)
  fs.renameSync(env.TEST_RESTORE_DURING_TCC_RESET, env.TEST_DATA_DIRECTORY);
if (service === env.TEST_INTERRUPT_TCC_SERVICE) {
  process.on("SIGTERM", async () => {
    if (env.TEST_IGNORE_TCC_SIGTERM) return;
    await setTimeout(25);
    fs.writeFileSync(join(env.TMPDIR, "tcc-interrupted"), "stopped");
    process.exit(0);
  });
  process.kill(process.ppid, "SIGINT");
  await setTimeout(5000);
}
if (service === env.TEST_TCC_TIMEOUT) await setTimeout(12000);
const failedService = service === env.TEST_TCC_FAILURE;
const unknownBundle = !failedService && bundle === env.TEST_TCC_UNKNOWN_BUNDLE;
if (unknownBundle) console.error("No such bundle identifier");
process.exitCode = command !== "/usr/bin/tccutil" || failedService || unknownBundle ? 1 : 0;
`,
  );
  writeFileSync(
    join(root, "gdbus.mjs"),
    `import fs from "node:fs";
import {join} from "node:path";
const env = process.env;
const args = process.argv.slice(2);
const [destination, path, method, parameter] = [args[3], args[5], args[7], args[8]];
if (method === "org.freedesktop.DBus.StartServiceByName") console.log("(uint32 1,)");
else if (method === "org.freedesktop.DBus.GetNameOwner") console.log("(':1.42',)");
else if (destination !== ":1.42") process.exitCode = 2;
else if (method === "org.freedesktop.Secret.Service.SearchItems") {
  const service = parameter.slice("{'service': '".length, -2);
  fs.writeFileSync(join(env.TMPDIR, "keyring-prepared"), "");
  const paths = ["current", "legacy"]
    .filter((account) => fs.existsSync(join(env.TMPDIR, service + "." + account)))
    .map((account) => "'/example/" + service.replaceAll(".", "_") + "/" + account + "'");
  const items = paths.length ? "[objectpath " + paths.join(", ") + "]" : "@ao []";
  console.log(service === env.TEST_LOCKED_SERVICE ? "(@ao [], " + items + ")" : "(" + items + ", @ao [])");
} else if (method === "org.freedesktop.Secret.Item.Delete") {
  const [, , key, account] = path.split("/");
  const service = key.replaceAll("_", ".");
  if (service === env.TEST_DELETE_PROMPT) console.log("(objectpath '/example/prompt',)");
  else {
    fs.unlinkSync(join(env.TMPDIR, service + "." + account));
    fs.appendFileSync(env.TEST_CREDENTIALS, service + "\\n");
    console.log("(objectpath '/',)");
  }
} else process.exitCode = 2;
`,
  );
  const files = Object.fromEntries(
    profiles.map((p) => [p, profileFiles(home, os, p, config).map(seed)]),
  );
  const protectedFiles = [
    ".claude/projects/example/session.jsonl",
    ".codex/sessions/example.jsonl",
    ".local/share/opencode/opencode.db",
  ].map((name) => seed(join(home, name)));
  if (os === "Linux") {
    protectedFiles.push(seed(join(config, "autostart/antiburn.desktop")));
  }
  function credentialFiles(profile) {
    const id = identifiers[profile];
    return [id, `${id}.typesafe`].flatMap((service) =>
      ["current", "legacy"].map((account) =>
        join(root, `${service}.${account}`),
      ),
    );
  }
  if (os === "Linux") {
    for (const path of profiles.flatMap(credentialFiles)) {
      seed(path);
    }
    protectedFiles.push(seed(join(root, `${identifiers.dev}.other.current`)));
  }

  function run(
    args,
    answer = `reset ${args[0] ?? "dev"}`,
    env = {},
    entry = script,
  ) {
    // Use a pseudo-terminal so the real reset checks its interactive entry.
    const command = ["/bin/bash", entry, ...args];
    const quote = (word) => "'" + word.replaceAll("'", "'\\''") + "'";
    const terminal = macosTerminal
      ? [answer, entry, ...args]
      : ["-qec", command.map(quote).join(" "), "/dev/null"];
    const result = spawnSync(macosTerminal ?? "/usr/bin/script", terminal, {
      input: macosTerminal ? undefined : `${answer}\n`,
      cwd: root,
      env: {
        HOME: home,
        XDG_CONFIG_HOME: config,
        PATH: bin,
        NODE_OPTIONS: `--import=${pathToFileURL(join(root, "layout.mjs")).href}`,
        TMPDIR: root,
        TEST_OS: os,
        TEST_RESET_MODULE: join(import.meta.dirname, "reset.mjs"),
        TEST_CREDENTIALS: credentials,
        TEST_TCC_LOG: tccLog,
        ...env,
      },
      encoding: "utf8",
      timeout: 45_000,
    });
    assert.ifError(result.error);
    assert.equal(result.signal, null);
    return {
      status: result.status,
      output: (result.stdout + result.stderr).replaceAll("\r\n", "\n"),
    };
  }

  function preserved(paths) {
    for (const path of [...paths, ...protectedFiles]) {
      assert.equal(readFileSync(path, "utf8"), path);
    }
  }

  return {
    bin,
    credentialFiles,
    credentials,
    files,
    home,
    preferences: join(root, "preferences-cleared"),
    preserved,
    run,
    folderAccessCalls: () =>
      readFileSync(tccLog, "utf8")
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line)),
  };
}

test("sudo stops the launcher and direct reset before confirmation", (t) => {
  const { bin, credentials, files, home, preserved, run } = setup(t, "Darwin");
  const sudo = { SUDO_UID: "501" };
  for (const result of [
    run(["dev"], "reset dev", sudo),
    run(["dev"], "reset dev", { ...sudo, PATH: home }),
    run(["dev"], "reset dev", sudo, join(bin, "direct-reset")),
  ]) {
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, /Reset stopped before deletion.*without sudo/);
    assert.doesNotMatch(result.output, /Node\.js|to continue/);
  }
  assert.equal(readFileSync(credentials, "utf8"), "");
  preserved([...files.dev, ...files.release]);
});

test("the launcher follows relative and absolute symbolic links", (t) => {
  const { bin, files, home, preserved, run } = setup(t, "Linux");
  const link = join(bin, "reset link");
  symlinkSync(script, join(home, "reset script"));
  symlinkSync(`../${basename(home)}/reset script`, link);
  const result = run(["release"], "reset release", {}, link);
  assert.equal(result.status, 0, result.output);
  assert.equal(files.release.some(existsSync), false);
  preserved(files.dev);
});

test("the launcher resolves the physical parent of a relative link", (t) => {
  const { files, home, preserved, run } = setup(t, "Linux");
  const checkout = join(dirname(home), "checkout");
  const launcherDirectory = join(checkout, "launchers");
  mkdirSync(launcherDirectory, { recursive: true });
  symlinkSync(dirname(script), join(checkout, "scripts"));
  symlinkSync("../scripts/reset.sh", join(launcherDirectory, "reset"));
  const alias = join(home, "launcher alias");
  symlinkSync(launcherDirectory, alias);
  const result = run(["release"], "reset release", {}, join(alias, "reset"));
  assert.equal(result.status, 0, result.output);
  assert.equal(files.release.some(existsSync), false);
  preserved(files.dev);
});

test("the launcher stops if link lookups start to cycle", (t) => {
  const { bin, credentials, files, preserved, run } = setup(t, "Linux");
  const first = join(bin, "first link");
  const second = join(bin, "second link");
  symlinkSync(script, first);
  symlinkSync(script, second);
  // Bash can open the script. The mock models retargeting during its link lookups.
  const readlink = join(bin, "readlink");
  rmSync(readlink);
  writeFileSync(
    readlink,
    `#!/bin/sh
if [ "$2" = "$TEST_FIRST_LAUNCHER" ]; then
  printf '%s\\n' "$TEST_SECOND_LAUNCHER"
else
  printf '%s\\n' "$TEST_FIRST_LAUNCHER"
fi
`,
    { mode: 0o755 },
  );
  const result = run(
    ["dev"],
    "no",
    {
      TEST_FIRST_LAUNCHER: first,
      TEST_SECOND_LAUNCHER: second,
    },
    first,
  );
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Too many symbolic links/);
  assert.doesNotMatch(result.output, /to continue/);
  assert.equal(readFileSync(credentials, "utf8"), "");
  preserved([...files.dev, ...files.release]);
});

test("the launcher reports a missing Node.js installation", (t) => {
  const { credentials, files, home, preserved, run } = setup(t, "Linux");
  const result = run(["dev"], "reset dev", { PATH: home });
  assert.equal(result.status, 127, result.output);
  assert.match(result.output, /requires Node\.js 22 or later on PATH/);
  assert.doesNotMatch(result.output, /to continue/);
  preserved([...files.dev, ...files.release]);
  assert.equal(readFileSync(credentials, "utf8"), "");
});

for (const version of ["18.20.8", "20.19.0"]) {
  test(`the launcher and direct reset reject Node.js ${version}`, (t) => {
    const { bin, credentials, files, preserved, run } = setup(t, "Linux");
    for (const entry of [script, join(bin, "direct-reset")]) {
      const result = run(["dev"], "no", { TEST_NODE_VERSION: version }, entry);
      assert.equal(result.status, 1, result.output);
      assert.match(result.output, /requires Node\.js 22 or later/);
      assert.doesNotMatch(result.output, /to continue/);
    }
    assert.equal(readFileSync(credentials, "utf8"), "");
    preserved([...files.dev, ...files.release]);
  });
}

test("Linux reports when gdbus is unavailable before deletion", (t) => {
  const { bin, credentialFiles, files, preserved, run } = setup(t, "Linux");
  rmSync(join(bin, "gdbus"));
  const result = run(["dev"]);
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Could not start gdbus \(ENOENT\).*on PATH/);
  assert.match(result.output, /Reset stopped before deletion/);
  preserved([...files.dev, ...files.release, ...credentialFiles("dev")]);
});

for (const os of ["Linux", "Darwin"]) {
  for (const [label, args, profile] of [
    ["no argument", [], "dev"],
    ["dev", ["dev"], "dev"],
    ["release", ["release"], "release"],
  ]) {
    test(`${os}: ${label} clears only the ${profile} profile`, (t) => {
      const {
        credentialFiles,
        credentials,
        files,
        preferences,
        preserved,
        run,
        folderAccessCalls,
      } = setup(t, os);
      const other = profile === "dev" ? "release" : "dev";
      const result = run(args);
      assert.equal(result.status, 0, result.output);
      for (const file of files[profile]) {
        assert.equal(existsSync(file), false, file);
      }
      preserved(files[other]);
      const cleared = readFileSync(credentials, "utf8").trim().split("\n");
      const id = identifiers[profile];
      if (os === "Linux") {
        assert.deepEqual(cleared, [id, id, `${id}.typesafe`, `${id}.typesafe`]);
        assert.equal(credentialFiles(profile).some(existsSync), false);
        preserved(credentialFiles(other));
        assert.deepEqual(folderAccessCalls(), []);
      } else {
        assert.deepEqual(cleared, [id, `${id}.typesafe`]);
        assert.equal(existsSync(preferences), true);
        assert.deepEqual(folderAccessCalls(), folderAccessCommands(profile));
      }
    });
  }
}

for (const [label, args, answer, status] of [
  ["unknown profile", ["other"], "reset other", 2],
  ["extra argument", ["dev", "release"], "reset dev", 2],
  ["declined release", ["release"], "no", 0],
  ["wrong profile confirmation", ["release"], "reset dev", 0],
]) {
  test(`${label} preserves both profiles and credentials`, (t) => {
    const { credentials, files, preserved, run } = setup(t, "Linux");
    const result = run(args, answer);
    assert.equal(result.status, status, result.output);
    preserved([...files.dev, ...files.release]);
    assert.equal(readFileSync(credentials, "utf8"), "");
  });
}

for (const [label, answer] of [
  ["a quoted carriage return", "reset dev\x16\roops"],
  ["EOF before the line feed", "reset dev\x04\x04"],
]) {
  test(`${label} cancels confirmation`, (t) => {
    const { credentialFiles, files, preserved, run } = setup(t, "Linux");
    const result = run(["dev"], answer);
    assert.equal(result.status, 0, result.output);
    assert.match(result.output, /Reset cancelled/);
    preserved([...files.dev, ...files.release, ...credentialFiles("dev")]);
  });
}

for (const protection of ["symbolic link", "open reader"]) {
  test(`${protection} stops the reset before deletion`, (t) => {
    const { credentials, files, home, preserved, run } = setup(t, "Linux");
    const cache = dirname(files.dev[2]);
    if (protection === "symbolic link") {
      const destination = join(home, "outside selected profile");
      renameSync(cache, destination);
      symlinkSync(destination, cache);
    }
    const readerDir = protection === "open reader" ? cache : "";
    const result = run(["dev"], "reset dev", { TEST_READER_DIR: readerDir });
    assert.notEqual(result.status, 0, result.output);
    assert.match(
      result.output,
      readerDir ? /storage readers/i : /symbolic link/i,
    );
    preserved([...files.dev, ...files.release]);
    assert.equal(readFileSync(credentials, "utf8"), "");
  });
}

for (const variable of ["XDG_CACHE_HOME", "CODEX_HOME"]) {
  test(`${variable} overlap with provider data stops before credential deletion`, (t) => {
    const { credentials, files, home, preserved, run } = setup(t, "Linux");
    const cacheInsideProvider = variable === "XDG_CACHE_HOME";
    const root = cacheInsideProvider
      ? join(home, ".codex/sessions/nested-cache")
      : join(dirname(files.dev[0]), "codex-home");
    const canary = seed(
      join(
        root,
        cacheInsideProvider ? "ai.antiburn.desktop.debug" : "sessions",
        "example",
      ),
    );
    const result = run(["dev"], "reset dev", { [variable]: root });
    assert.notEqual(result.status, 0, result.output);
    preserved([...files.dev, ...files.release, canary]);
    assert.equal(readFileSync(credentials, "utf8"), "");
  });
}

test("Linux protects provider data reached through a link followed by '..'", (t) => {
  const { credentials, files, home, preserved, run } = setup(t, "Linux");
  const provider = join(dirname(files.dev[0]), "provider");
  const canary = seed(join(provider, "session", "history"));
  const aliases = join(home, "provider aliases");
  mkdirSync(aliases);
  const link = join(aliases, "session");
  symlinkSync(dirname(canary), link);
  const result = run(["dev"], "reset dev", { CODEX_HOME: `${link}/..` });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /overlaps provider/);
  assert.equal(readFileSync(credentials, "utf8"), "");
  preserved([...files.dev, ...files.release, canary]);
});

test("Linux reset accepts a provider path with '..' outside the selected profile", (t) => {
  const { files, home, preserved, run } = setup(t, "Linux");
  const canary = seed(join(home, ".codex", "sessions", "history"));
  const link = join(home, "provider session");
  symlinkSync(dirname(canary), link);
  const result = run(["dev"], "reset dev", { CODEX_HOME: `${link}/..` });
  assert.equal(result.status, 0, result.output);
  assert.equal(files.dev.some(existsSync), false);
  preserved([...files.release, canary]);
});

test("Linux protects a provider link inside the selected profile", (t) => {
  const { credentials, files, home, preserved, run } = setup(t, "Linux");
  const canary = seed(join(home, ".codex", "sessions", "history"));
  const link = join(dirname(files.dev[0]), "provider session");
  symlinkSync(dirname(canary), link);
  const result = run(["dev"], "reset dev", { CODEX_HOME: `${link}/..` });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /overlaps provider/);
  assert.equal(readFileSync(credentials, "utf8"), "");
  preserved([...files.dev, ...files.release, canary]);
  assert.equal(readFileSync(join(link, "history"), "utf8"), canary);
});

for (const workspaceType of ["directory", "symbolic link"]) {
  test(`Linux keeps a provider link reached after '..' through a workspace ${workspaceType}`, (t) => {
    const { credentials, files, home, preserved, run } = setup(t, "Linux");
    const workspace = join(home, "workspace");
    const profileDirectory = dirname(files.dev[0]);
    const canary = seed(join(home, "provider data", "history"));
    symlinkSync(dirname(canary), join(profileDirectory, "provider"));
    let dataRoot = ".local/share";
    if (workspaceType === "directory") {
      mkdirSync(workspace);
    } else {
      const aliases = join(home, "provider aliases");
      const project = join(aliases, "project");
      mkdirSync(project, { recursive: true });
      symlinkSync(project, workspace);
      dataRoot = "data";
      symlinkSync(dirname(profileDirectory), join(aliases, dataRoot));
    }
    const provider = `${workspace}/../${dataRoot}/${identifiers.dev}/provider`;
    assert.equal(readFileSync(`${provider}/history`, "utf8"), canary);
    const result = run(["dev"], "reset dev", { CODEX_HOME: provider });
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, /overlaps provider/);
    assert.equal(readFileSync(`${provider}/history`, "utf8"), canary);
    assert.equal(readFileSync(credentials, "utf8"), "");
    preserved([...files.dev, ...files.release, canary]);
  });
}

test("macOS protects XDG provider data reached through a link followed by '..'", (t) => {
  const { credentials, files, home, preserved, run } = setup(t, "Darwin");
  const provider = join(dirname(files.dev[0]), "provider data");
  const canary = seed(join(provider, "amp", "history"));
  const link = join(home, "provider data link");
  symlinkSync(dirname(canary), link);
  const result = run(["dev"], "reset dev", { XDG_DATA_HOME: `${link}/..` });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /overlaps provider/);
  assert.equal(readFileSync(credentials, "utf8"), "");
  preserved([...files.dev, ...files.release, canary]);
});

for (const [description, device] of [
  ["rejects an XDG root that aliases protected storage", "same"],
  ["allows matching inode numbers on different devices", "different"],
]) {
  test(`Linux ${description}`, (t) => {
    const { credentials, files, home, preserved, run } = setup(t, "Linux");
    const xdg = join(home, "separate data");
    const database = seed(join(xdg, identifiers.dev, basename(files.dev[0])));
    // Model matching directory identities without bind mounts.
    const result = run(["dev"], "reset dev", {
      XDG_DATA_HOME: xdg,
      TEST_XDG_DEVICE: device,
    });
    if (device === "same") {
      assert.equal(result.status, 1, result.output);
      assert.match(result.output, /overlaps provider/);
      assert.equal(readFileSync(credentials, "utf8"), "");
      preserved([...files.dev, ...files.release, database]);
    } else {
      assert.equal(result.status, 0, result.output);
      assert.equal(existsSync(database), false);
      preserved([files.dev[0], ...files.release]);
    }
  });
}

function mockLinuxMounts(entries) {
  const rows = [["101", "0:1", "/", "/"], ...entries];
  const escape = (path) =>
    path.replace(
      /[ \t\n\\]/g,
      (char) => `\\${char.charCodeAt(0).toString(8).padStart(3, "0")}`,
    );
  return {
    TEST_MOUNTINFO: rows
      .map(
        ([id, device, root, point]) =>
          `${id} 101 ${device} ${escape(root)} ${escape(point)} rw - tmpfs none rw`,
      )
      .join("\n"),
    TEST_MOUNT_IDS: JSON.stringify(
      rows.reverse().map(([id, , , point]) => [point, id]),
    ),
  };
}

const linuxMountTest = {
  skip: process.platform !== "linux" && "requires Linux file descriptors",
};

for (const name of ["an existing target", "missing paths"]) {
  test(
    `Linux rejects a protected subdirectory bind alias with ${name}`,
    linuxMountTest,
    (t) => {
      const { credentials, files, home, preserved, run } = setup(t, "Linux");
      const xdg = join(home, "xdg \\040 view");
      const provider = join(home, "provider \t\n café");
      const source = join(provider, "saved sessions");
      const history = seed(join(source, "history"));
      mkdirSync(xdg);
      const database = join(xdg, identifiers.dev, basename(files.dev[0]));
      const existing = name === "an existing target";
      if (existing) seed(database);
      const result = run(["dev"], "reset dev", {
        CODEX_HOME: existing
          ? provider
          : join(source, identifiers.dev, "future"),
        XDG_DATA_HOME: xdg,
        ...mockLinuxMounts([["102", "0:1", source, xdg]]),
      });
      assert.equal(result.status, 1, result.output);
      assert.match(result.output, /overlaps provider/);
      assert.equal(readFileSync(credentials, "utf8"), "");
      preserved([
        ...files.dev,
        ...files.release,
        history,
        ...(existing ? [database] : []),
      ]);
    },
  );
}

test(
  "Linux protects a provider link reached through a bind alias of reset storage",
  linuxMountTest,
  (t) => {
    const { credentials, files, home, preserved, run } = setup(t, "Linux");
    const source = join(dirname(files.dev[0]), "provider links");
    const alias = join(home, "provider alias");
    const history = seed(join(home, "provider data", "history"));
    for (const directory of [source, alias]) {
      mkdirSync(directory);
      symlinkSync(dirname(history), join(directory, "provider"));
    }
    const result = run(["dev"], "reset dev", {
      CODEX_HOME: join(alias, "provider"),
      ...mockLinuxMounts([["102", "0:1", source, alias]]),
    });
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, /overlaps provider/);
    assert.equal(readFileSync(credentials, "utf8"), "");
    assert.equal(
      readFileSync(join(source, "provider", "history"), "utf8"),
      history,
    );
    preserved([...files.dev, ...files.release, history]);
  },
);

test(
  "Linux detects an alias of a mount inside a protected directory",
  linuxMountTest,
  (t) => {
    const { credentials, files, home, preserved, run } = setup(t, "Linux");
    const xdg = join(home, "xdg mount");
    const database = seed(join(xdg, identifiers.dev, basename(files.dev[0])));
    const result = run(["dev"], "reset dev", {
      XDG_DATA_HOME: xdg,
      ...mockLinuxMounts([
        ["102", "0:2", "/provider", join(home, ".codex/sessions")],
        ["103", "0:2", "/provider/archive", xdg],
      ]),
    });
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, /overlaps provider/);
    assert.equal(readFileSync(credentials, "utf8"), "");
    preserved([...files.dev, ...files.release, database]);
  },
);

for (const lookup of ["missing", "behind a file", "on the covering mount"]) {
  test(
    `Linux ignores a covered nested mount whose path is ${lookup}`,
    linuxMountTest,
    (t) => {
      const { files, home, preserved, run } = setup(t, "Linux");
      const xdg = join(home, "xdg mount");
      const database = seed(join(xdg, identifiers.dev, basename(files.dev[0])));
      const coveringPoint = join(home, ".codex/sessions");
      const hiddenPoint = join(coveringPoint, "nested", "mount");
      const kept = [];
      if (lookup === "behind a file") kept.push(seed(dirname(hiddenPoint)));
      if (lookup === "on the covering mount")
        kept.push(seed(join(hiddenPoint, "history")));

      const result = run(["dev"], "reset dev", {
        XDG_DATA_HOME: xdg,
        ...mockLinuxMounts([
          ["102", "0:2", `/storage/${identifiers.dev}`, hiddenPoint],
          ["103", "0:3", "/storage", coveringPoint],
          ["104", "0:2", "/storage", xdg],
        ]),
      });
      assert.equal(result.status, 0, result.output);
      assert.equal(existsSync(database), false);
      preserved([files.dev[0], ...files.release, ...kept]);
    },
  );
}

test(
  "Linux uses the effective mount and allows unrelated filesystems",
  linuxMountTest,
  (t) => {
    const { files, home, preserved, run } = setup(t, "Linux");
    const xdg = join(home, "xdg mount");
    const database = seed(join(xdg, identifiers.dev, basename(files.dev[0])));
    const provider = join(home, ".codex/sessions");
    const result = run(["dev"], "reset dev", {
      XDG_DATA_HOME: xdg,
      ...mockLinuxMounts([
        ["102", "0:1", provider, xdg],
        ["103", "0:2", provider, xdg],
      ]),
    });
    assert.equal(result.status, 0, result.output);
    assert.equal(existsSync(database), false);
    preserved([files.dev[0], ...files.release]);
  },
);

for (const location of [
  "selected storage",
  "a protected root",
  "a nested mount",
]) {
  test(
    `Linux stops before deletion if the effective mount ID for ${location} is unknown`,
    linuxMountTest,
    (t) => {
      const { credentials, files, home, preserved, run } = setup(t, "Linux");
      const xdg = join(home, "xdg mount");
      const database = seed(join(xdg, identifiers.dev, basename(files.dev[0])));
      const provider = join(home, ".codex");
      const nested = join(provider, "sessions");
      const point = {
        "selected storage": xdg,
        "a protected root": provider,
        "a nested mount": nested,
      }[location];
      const mounts = mockLinuxMounts([
        ["102", "0:2", "/storage", xdg],
        ["103", "0:2", "/archive", nested],
      ]);
      const result = run(["dev"], "reset dev", {
        XDG_DATA_HOME: xdg,
        ...mounts,
        TEST_MOUNT_IDS: JSON.stringify([
          [point, "104"],
          ...JSON.parse(mounts.TEST_MOUNT_IDS),
        ]),
      });
      assert.equal(result.status, 1, result.output);
      assert.match(result.output, /Could not verify Linux mounts/);
      assert.equal(readFileSync(credentials, "utf8"), "");
      preserved([...files.dev, ...files.release, database]);
    },
  );
}

for (const variable of ["XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"]) {
  test(`${variable} under the debug logs protects the release profile`, (t) => {
    const { credentials, files, preserved, run } = setup(t, "Linux");
    const logs = dirname(files.dev[3]);
    const other = seed(join(logs, identifiers.release, "release data"));
    const result = run(["dev"], "reset dev", { [variable]: logs });
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, /overlaps.*other profile storage/);
    preserved([...files.dev, ...files.release, other]);
    assert.equal(readFileSync(credentials, "utf8"), "");
  });
}

test("debug reset leaves a bare cargo run database under the release identity", (t) => {
  const { files, preserved, run } = setup(t, "Linux");
  const database = seed(
    join(dirname(files.release[0]), `${logNames.dev}.sqlite3`),
  );
  const result = run(["dev"]);
  assert.equal(result.status, 0, result.output);
  preserved([...files.release, database]);
});

test("macOS debug reset verifies the onboarding database and sidecars are gone", (t) => {
  const { files, home, preserved, run } = setup(t, "Darwin");
  const database = files.dev[0];
  const sidecars = ["-wal", "-shm", "-journal"].map((suffix) =>
    seed(database + suffix),
  );
  const result = run(["dev"], "reset dev", {
    TEST_DATA_DIRECTORY: dirname(database),
  });
  assert.equal(result.status, 0, result.output);
  assert.ok(result.output.includes(`Verified that ${database}`), result.output);
  assert.match(result.output, /Start the dev app to run onboarding again/);
  assert.equal([database, ...sidecars].some(existsSync), false);
  assert.equal(
    readFileSync(join(dirname(home), "final-data-walk"), "utf8"),
    "walk\n",
  );
  preserved(files.release);
});

test(
  "macOS native helper reads all directory entries before removing them",
  {
    skip: process.platform !== "darwin" && "requires the macOS storage helper",
  },
  (t) => {
    const fixture = realpathSync(
      mkdtempSync(join(tmpdir(), "reset directory-")),
    );
    t.after(() => rmSync(fixture, { recursive: true, force: true }));
    const target = join(fixture, "selected");
    for (const name of ["first", "second"]) seed(join(target, name));
    const helper = readFileSync(
      new URL("./reset-macos-storage.swift", import.meta.url),
      "utf8",
    );
    // Model a directory stream that skips entries after removal changes its order.
    const result = execFileSync(
      "/usr/bin/swift",
      ["-", "storage", "directory", target],
      {
        encoding: "utf8",
        timeout: 15_000,
        input: `${helper}
private func readdir(_ stream: UnsafeMutablePointer<DIR>) -> UnsafeMutablePointer<dirent>? {
  let directory = CommandLine.arguments[3]
  if access(directory + "/first", F_OK) != 0 || access(directory + "/second", F_OK) != 0 {
    errno = 0
    return nil
  }
  return Darwin.readdir(stream)
}
walkTargets(remove: true)
`,
      },
    );
    assert.equal(result.trim(), "present");
    assert.equal(existsSync(target), false);
  },
);

test(
  "macOS native helper verifies the open directory before unlink and rmdir",
  {
    skip: process.platform !== "darwin" && "requires the macOS storage helper",
  },
  (t) => {
    const fixture = realpathSync(
      mkdtempSync(join(tmpdir(), "reset location-")),
    );
    t.after(() => rmSync(fixture, { recursive: true, force: true }));
    const selected = join(fixture, "selected");
    const file = seed(join(selected, "nested é", "file"));
    const empty = join(fixture, "empty");
    mkdirSync(empty);
    const helper = readFileSync(
      new URL("./reset-macos-storage.swift", import.meta.url),
      "utf8",
    );
    // Mock location and identity changes. Record removal calls without deleting.
    const source = `${helper}
let mode = CommandLine.arguments[1]

private func fcntl(_ fd: Int32, _ command: Int32, _ path: UnsafeMutablePointer<CChar>) -> Int32 {
  let result = Darwin.fcntl(fd, command, UnsafeMutableRawPointer(path))
  if result == 0 && mode == "moved" { path[1] = 0 }
  return result
}

private func fstatat(
  _ fd: Int32, _ name: UnsafePointer<CChar>, _ info: UnsafeMutablePointer<stat>, _ flags: Int32
) -> Int32 {
  let result = Darwin.fstatat(fd, name, info, flags)
  if result == 0 && mode == "replaced" { info.pointee.st_ino ^= 1 }
  return result
}

private func unlinkat(_ fd: Int32, _ name: UnsafePointer<CChar>, _ flags: Int32) -> Int32 {
  print(flags == AT_REMOVEDIR ? "rmdir" : "unlink")
  return 0
}

walkTargets(remove: true)
`;
    for (const [mode, target, expected] of [
      ["unchanged", selected, "unlink\nrmdir\nrmdir\npresent"],
      ["moved", selected, "changed"],
      ["moved", empty, "changed"],
      ["replaced", empty, "changed"],
    ]) {
      const result = execFileSync(
        "/usr/bin/swift",
        ["-", mode, "directory", target],
        { encoding: "utf8", timeout: 15_000, input: source },
      );
      assert.equal(result.trim(), expected, mode);
    }
    assert.equal(readFileSync(file, "utf8"), file);
    assert.equal(existsSync(empty), true);
  },
);

for (const [when, variable] of [
  ["during preferences cleanup", "TEST_RESTORE_DATA"],
  ["when the Swift helper exits", "TEST_RESTORE_ON_SWIFT_EXIT"],
  ["during cache verification", "TEST_RESTORE_DURING_VERIFY"],
  ["during the final process check", "TEST_RESTORE_ON_FINAL_PROCESS_CHECK"],
  ["during the permission reset", "TEST_RESTORE_DURING_TCC_RESET"],
]) {
  test(`macOS debug reset fails if the onboarding database returns ${when}`, (t) => {
    const { files, home, preserved, run } = setup(t, "Darwin");
    const database = files.dev[0];
    const replacement = join(dirname(home), "replacement debug data");
    seed(join(replacement, basename(database)));
    const result = run(["dev"], "reset dev", {
      [variable]: replacement,
      TEST_DATA_DIRECTORY: dirname(database),
    });
    assert.equal(result.status, 1, result.output);
    assert.match(
      result.output,
      /still exists.*Application Support\/ai\.antiburn\.desktop\.debug/,
    );
    assert.match(result.output, /Reset incomplete/);
    assert.doesNotMatch(result.output, /Verified that|Start the dev app/);
    assert.equal(existsSync(database), true);
    preserved(files.release);
  });
}

test("macOS reset can clean up a profile whose database is already absent", (t) => {
  const { files, preserved, run, folderAccessCalls } = setup(t, "Darwin");
  const database = files.dev[0];
  const sidecar = seed(`${database}-wal`);
  rmSync(database);
  const result = run(["dev"], "reset dev", { TERM_PROGRAM: "WezTerm" });
  assert.equal(result.status, 0, result.output);
  assert.match(result.output, /database is already absent/);
  assert.match(
    result.output,
    /Verified that .* and its SQLite sidecars are absent/,
  );
  assert.equal([sidecar, ...files.dev].some(existsSync), false);
  assert.deepEqual(folderAccessCalls(), folderAccessCommands("dev"));
  preserved(files.release);
});

test("macOS reset leaves folder permissions alone on cancellation or while Desktop is open", (t) => {
  const { files, preserved, run, folderAccessCalls } = setup(t, "Darwin");
  assert.equal(run(["release"], "no").status, 0);
  assert.equal(
    run(["release"], "reset release", { TEST_ANTIBURN_RUNNING: "1" }).status,
    1,
  );
  assert.deepEqual(folderAccessCalls(), []);
  preserved([...files.dev, ...files.release]);
});

test("macOS reset reports a failed folder service and can retry without the database", (t) => {
  const { files, preserved, run, folderAccessCalls } = setup(t, "Darwin");
  const expected = folderAccessCommands("release");
  const failed = run(["release"], "reset release", {
    TEST_TCC_FAILURE: "SystemPolicyDesktopFolder",
  });
  assert.equal(failed.status, 1, failed.output);
  assert.match(
    failed.output,
    /Could not reset macOS folder access for ai\.antiburn\.desktop: SystemPolicyDesktopFolder/,
  );
  assert.match(failed.output, /rerun scripts\/reset.sh release/);
  assert.doesNotMatch(failed.output, /Start the release app/);
  assert.deepEqual(folderAccessCalls(), expected);
  assert.equal(files.release.some(existsSync), false);
  const retried = run(["release"]);
  assert.equal(retried.status, 0, retried.output);
  assert.match(retried.output, /database is already absent/);
  assert.deepEqual(folderAccessCalls(), [...expected, ...expected]);
  preserved(files.dev);
});

test("macOS reset explains how to retry for an unregistered bundle", (t) => {
  const { files, preserved, run } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", {
    TEST_TCC_UNKNOWN_BUNDLE: identifiers.dev,
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Open the matching bundled app once/);
  assert.doesNotMatch(result.output, /Start the dev app/);
  preserved(files.release);
});

const weztermID = "com.github.wez.wezterm";
const weztermMissingDebug = {
  TERM_PROGRAM: "WezTerm",
  __CFBundleIdentifier: weztermID,
  TEST_TCC_UNKNOWN_BUNDLE: identifiers.dev,
};

test("macOS dev reset can reset the detected terminal after a second confirmation", (t) => {
  const { files, preserved, run, folderAccessCalls } = setup(t, "Darwin");
  const result = run(
    ["dev"],
    "reset dev\n",
    { ...weztermMissingDebug, TEST_SECOND_CONFIRMATION: `reset ${weztermID}` },
  );
  assert.equal(result.status, 0, result.output);
  assert.match(result.output, /affects all commands that run in WezTerm/);
  assert.match(
    result.output,
    /Reset macOS Files and Folders permissions for com\.github\.wez\.wezterm/,
  );
  assert.deepEqual(folderAccessCalls(), [
    ...folderAccessCommands("dev"),
    ...folderAccessCommands("dev", weztermID),
  ]);
  assert.equal(files.dev.some(existsSync), false);
  preserved(files.release);
});

test("macOS dev reset ignores an early terminal confirmation when the user declines", (t) => {
  const { run, folderAccessCalls } = setup(t, "Darwin");
  const result = run(["dev"], `reset dev\nreset ${weztermID}`, {
    ...weztermMissingDebug,
    TEST_SECOND_CONFIRMATION: "no",
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Skipped the folder access reset for WezTerm/);
  assert.match(result.output, /Open the matching bundled app once/);
  assert.deepEqual(folderAccessCalls(), folderAccessCommands("dev"));
});

test("macOS reset waits for an interrupted folder service and stops before the next service", (t) => {
  const { files, home, preserved, run, folderAccessCalls } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", {
    TEST_INTERRUPT_TCC_SERVICE: "SystemPolicyDocumentsFolder",
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Reset interrupted\./);
  assert.match(result.output, /Reset incomplete/);
  assert.equal(readFileSync(join(dirname(home), "tcc-interrupted"), "utf8"), "stopped");
  assert.deepEqual(folderAccessCalls(), folderAccessCommands("dev").slice(0, 1));
  assert.equal(files.dev.some(existsSync), false);
  preserved(files.release);
});

test("macOS reset kills an interrupted folder service that ignores SIGTERM", (t) => {
  const { home, run, folderAccessCalls } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", {
    TEST_INTERRUPT_TCC_SERVICE: "SystemPolicyDocumentsFolder",
    TEST_IGNORE_TCC_SIGTERM: "1",
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Reset interrupted\./);
  assert.equal(readFileSync(join(dirname(home), "tcc-exit"), "utf8"), "SIGKILL");
  assert.deepEqual(folderAccessCalls(), folderAccessCommands("dev").slice(0, 1));
});

for (const [label, profile, env] of [
  ["release", "release", { TEST_TCC_UNKNOWN_BUNDLE: identifiers.release }],
  [
    "conflicting terminal hints",
    "dev",
    { __CFBundleIdentifier: "com.apple.Terminal" },
  ],
  ["SSH", "dev", { SSH_CONNECTION: "remote" }],
  ["tmux", "dev", { TMUX: "active" }],
  [
    "mixed missing-bundle and folder service failures",
    "dev",
    { TEST_TCC_FAILURE: "SystemPolicyDesktopFolder" },
  ],
  [
    "a folder service timeout with a missing-bundle message",
    "dev",
    { TEST_TCC_TIMEOUT: "SystemPolicyDesktopFolder" },
  ],
]) {
  test(`macOS reset does not offer a terminal reset for ${label}`, (t) => {
    const { run, folderAccessCalls } = setup(t, "Darwin");
    const result = run([profile], `reset ${profile}`, {
      ...weztermMissingDebug,
      ...env,
    });
    assert.equal(result.status, 1, result.output);
    assert.doesNotMatch(result.output, /affects all commands/);
    if (env.TEST_TCC_TIMEOUT) assert.match(result.output, /ETIMEDOUT/);
    assert.deepEqual(folderAccessCalls(), folderAccessCommands(profile));
  });
}

test("macOS protects a release data directory that links into debug storage", (t) => {
  const { credentials, files, home, preserved, run } = setup(t, "Darwin");
  const release = dirname(files.release[0]);
  const dev = dirname(files.dev[0]);
  const outside = join(home, "original release data");
  renameSync(release, outside);
  symlinkSync(dev, release);
  const database = seed(join(dev, basename(files.release[0])));
  const result = run(["dev"]);
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /overlaps.*other profile storage/);
  preserved([...files.dev, ...files.release.slice(1), database]);
  assert.equal(readFileSync(credentials, "utf8"), "");
});

test("Linux resolves a linked HOME ancestor and its XDG prefix", (t) => {
  const { files, home, preserved, run } = setup(t, "Linux");
  const alias = join(dirname(home), "linked homes");
  symlinkSync(dirname(home), alias);
  const linkedHome = join(alias, basename(home));
  const result = run(["dev"], "reset dev", {
    HOME: linkedHome,
    XDG_CONFIG_HOME: join(linkedHome, "xdg config"),
  });
  assert.equal(result.status, 0, result.output);
  assert.ok(
    result.output.includes(`Database: ${files.dev[0]}\n`),
    result.output,
  );
  assert.match(result.output, /Settings > About > Data folder/);
  const confirmation = 'Type "reset dev" to continue:';
  assert.equal(result.output.split(confirmation).length, 2, result.output);
  assert.ok(
    result.output.indexOf(`Database: ${files.dev[0]}`) <
      result.output.indexOf(confirmation),
    result.output,
  );
  assert.equal(files.dev.some(existsSync), false);
  preserved(files.release);
});

test("a HOME path that cannot round-trip through UTF-8 stops before confirmation", (t) => {
  const { credentials, files, preserved, run } = setup(t, "Linux");
  const result = run(["dev"], "no", { TEST_UNDECODABLE_HOME: "1" });
  assert.equal(result.status, 1, result.output);
  assert.match(
    result.output,
    /HOME resolves to a path that is not valid UTF-8/,
  );
  assert.doesNotMatch(result.output, /Database:|to continue:/);
  assert.equal(readFileSync(credentials, "utf8"), "");
  preserved([...files.dev, ...files.release]);
});

test(
  "Linux validates original reset and provider path bytes before confirmation",
  { skip: process.platform !== "linux" && "requires the Linux environment" },
  (t) => {
    const { bin, credentials, files, home, preserved, run } = setup(t, "Linux");
    const wrapper = join(bin, "path byte fixture");
    const direct = join(bin, "direct-reset");
    // Set one raw byte before exec. Node's spawn environment only accepts strings.
    writeFileSync(
      wrapper,
      `export "$TEST_PATH_NAME=$HOME/unused path"$'\\xff'
exec /bin/bash "$TEST_RESET_ENTRY" "$@"
`,
    );
    for (const [name, entry] of [
      ["HOME", script],
      ["XDG_CONFIG_HOME", script],
      ["XDG_CONFIG_HOME", direct],
      ["CODEX_HOME", direct],
    ]) {
      const result = run(
        ["dev"],
        "no",
        { TEST_PATH_NAME: name, TEST_RESET_ENTRY: entry },
        wrapper,
      );
      assert.equal(result.status, 1, result.output);
      assert.match(result.output, new RegExp(`${name} as valid UTF-8`));
      assert.doesNotMatch(result.output, /unused path|Database:|to continue:/);
    }

    const xdg = join(home, "valid \uFFFD path");
    const result = run(
      ["dev"],
      "no",
      {
        XDG_DATA_HOME: xdg,
        TEST_PATH_NAME: "TEST_UNUSED_PATH",
        TEST_RESET_ENTRY: script,
      },
      wrapper,
    );
    assert.equal(result.status, 0, result.output);
    assert.ok(
      result.output.includes(join(xdg, identifiers.dev)),
      result.output,
    );
    assert.match(result.output, /Reset cancelled/);
    assert.equal(readFileSync(credentials, "utf8"), "");
    assert.equal(existsSync(join(dirname(home), "keyring-prepared")), false);
    preserved([...files.dev, ...files.release]);
  },
);

test(
  "Linux reset works through a search-only directory",
  {
    skip:
      (process.platform !== "linux" && "requires the Linux storage walker") ||
      (process.getuid?.() === 0 && "root bypasses directory permissions"),
  },
  (t) => {
    const { files, home, preserved, run } = setup(t, "Linux");
    const parent = join(home, ".local");
    chmodSync(parent, 0o100);
    let result;
    try {
      result = run(["dev"]);
    } finally {
      chmodSync(parent, 0o700);
    }
    assert.equal(result.status, 0, result.output);
    assert.equal(files.dev.some(existsSync), false);
    preserved(files.release);
  },
);

for (const variable of ["HOME", "XDG_DATA_HOME"]) {
  test(`an invalid ${variable} reports that the reset stopped before deletion`, (t) => {
    const { credentials, files, preserved, run } = setup(t, "Linux");
    const result = run(["dev"], "reset dev", { [variable]: "relative" });
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, new RegExp(`Set ${variable} to an absolute`));
    assert.match(result.output, /Reset stopped before deletion/);
    assert.doesNotMatch(result.output, /to continue:/);
    preserved([...files.dev, ...files.release]);
    assert.equal(readFileSync(credentials, "utf8"), "");
  });
}

test("a symbolic link at HOME itself stops the reset", (t) => {
  const { credentials, files, home, preserved, run } = setup(t, "Linux");
  const alias = join(dirname(home), "linked home");
  symlinkSync(home, alias);
  const result = run(["dev"], "reset dev", { HOME: alias });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /HOME itself must not be a symbolic link/);
  assert.match(result.output, /Reset stopped before deletion/);
  preserved([...files.dev, ...files.release]);
  assert.equal(readFileSync(credentials, "utf8"), "");
});

const fuseWarnings = [
  "lsof: WARNING: can't stat() fuse.gvfsd-fuse file system /run/user/1000/gvfs",
  "      Output information may be incomplete.",
  "lsof: WARNING: can't stat() fuse.portal file system /run/user/1000/doc",
  "      Output information may be incomplete.",
].join("\n");

test("Linux ignores only unrelated lsof desktop mount warnings", (t) => {
  const { files, preserved, run } = setup(t, "Linux");
  const result = run(["dev"], "reset dev", { TEST_LSOF_WARNING: fuseWarnings });
  assert.equal(result.status, 0, result.output);
  assert.equal(files.dev.some(existsSync), false);
  preserved(files.release);
});

test("an lsof access error still stops the reset alongside mount warnings", (t) => {
  const { credentials, files, preserved, run } = setup(t, "Linux");
  const result = run(["dev"], "reset dev", {
    TEST_LSOF_WARNING: `${fuseWarnings}\nlsof: can't open ${dirname(files.dev[0])}`,
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Could not check .* with lsof/);
  assert.ok(
    result.output.includes(`lsof: can't open ${dirname(files.dev[0])}`),
    result.output,
  );
  preserved([...files.dev, ...files.release]);
  assert.equal(readFileSync(credentials, "utf8"), "");
});

test("a running antiburn process stops reset even without an open file", (t) => {
  const { credentials, files, preserved, run } = setup(t, "Linux");
  const result = run(["dev"], "reset dev", { TEST_ANTIBURN_RUNNING: "1" });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Quit both Antiburn Desktop profiles.*CLI/);
  assert.match(result.output, /PIDs: 123/);
  preserved([...files.dev, ...files.release]);
  assert.equal(readFileSync(credentials, "utf8"), "");
});

for (const [reason, env, expected] of [
  [
    "Swift startup fails",
    { TEST_SWIFT_STARTUP_EXIT: "78" },
    /Swift helper exited with status 78/,
  ],
  [
    "Keychain unlock fails",
    {
      TEST_KEYCHAIN_ERROR:
        "Could not unlock the default user keychain (OSStatus -128). Unlock it in Keychain Access and retry.",
    },
    /Could not unlock the default user keychain \(OSStatus -128\).*Keychain Access/,
  ],
]) {
  test(`macOS reports why reset stopped when ${reason}`, (t) => {
    const { credentials, files, preserved, run } = setup(t, "Darwin");
    const result = run(["dev"], "reset dev", env);
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, expected);
    assert.match(result.output, /Reset stopped before deletion/);
    assert.doesNotMatch(result.output, /Start the dev app/);
    preserved([...files.dev, ...files.release]);
    assert.equal(readFileSync(credentials, "utf8"), "");
  });
}

test("macOS reports the service and status if Keychain deletion fails", (t) => {
  const { files, preferences, preserved, run } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", {
    TEST_KEYCHAIN_DELETE_ERROR:
      "Could not clear credentials for ai.antiburn.desktop.debug.typesafe (OSStatus -25308). Check Keychain access.",
  });
  assert.equal(result.status, 1, result.output);
  assert.match(
    result.output,
    /Could not clear credentials for ai\.antiburn\.desktop\.debug\.typesafe \(OSStatus -25308\)/,
  );
  assert.match(result.output, /Reset incomplete/);
  assert.match(result.output, /No Desktop files were removed/);
  assert.doesNotMatch(result.output, /Start the dev app/);
  assert.equal(existsSync(preferences), false);
  preserved([...files.dev, ...files.release]);
});

test("an antiburn process that starts during credential deletion stops file removal", (t) => {
  const { files, preferences, preserved, run } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", {
    TEST_ANTIBURN_AFTER_CREDENTIALS: "1",
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Quit both Antiburn Desktop profiles.*PIDs: 123/);
  assert.match(result.output, /Selected Desktop credentials were cleared/);
  assert.match(result.output, /No Desktop files were removed/);
  assert.equal(existsSync(preferences), false);
  preserved([...files.dev, ...files.release]);
});

test("an interrupt after credential deletion reports partial progress and keeps all files", (t) => {
  const { files, preferences, preserved, run } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", {
    TEST_INTERRUPT_AFTER_CREDENTIALS: "1",
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Reset interrupted\./);
  assert.match(
    result.output,
    /Reset incomplete\. Selected Desktop credentials were cleared\./,
  );
  assert.match(result.output, /No Desktop files were removed/);
  assert.equal(existsSync(preferences), false);
  preserved([...files.dev, ...files.release]);
});

test(
  "macOS native helper stops before reset reports an interrupt",
  {
    skip: process.platform !== "darwin" && "requires the macOS storage helper",
  },
  (t) => {
    const { files, home, preferences, preserved, run } = setup(t, "Darwin");
    const removed = seed(join(dirname(files.dev[0]), "one removed file"));
    const helper = join(dirname(home), "interrupt-storage.mjs");
    const pidFile = join(dirname(home), "storage-helper.pid");
    writeFileSync(
      helper,
      `import { unlinkSync, writeFileSync } from "node:fs";
const deadline = setTimeout(() => {
  writeFileSync("/dev/tty", "Storage helper did not receive SIGINT.\\n");
  process.exitCode = 2;
}, 5000);
process.once("SIGINT", () => {
  clearTimeout(deadline);
  writeFileSync("/dev/tty", "Storage helper received SIGINT.\\n");
  // Keep the helper alive while it finishes cleanup.
  setTimeout(() => { process.exitCode = 130; }, 100);
});
writeFileSync(process.env.TEST_STORAGE_HELPER_PID, String(process.pid));
unlinkSync(process.env.TEST_STORAGE_FIRST_FILE);
process.kill(process.ppid, "SIGINT");
`,
    );
    const result = run(["dev"], "reset dev", {
      TEST_INTERRUPT_STORAGE_HELPER: helper,
      TEST_STORAGE_FIRST_FILE: removed,
      TEST_STORAGE_HELPER_PID: pidFile,
    });
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, /Storage helper received SIGINT\./);
    assert.match(
      result.output,
      /Reset incomplete\. Selected Desktop credentials were cleared\./,
    );
    assert.equal(
      readFileSync(`${pidFile}.state`, "utf8"),
      "exited",
      result.output,
    );
    assert.match(result.output, /Reset interrupted\./);
    assert.match(
      result.output,
      /Some files in ~\/Library\/Application Support\/.* may already be gone\./,
    );
    assert.doesNotMatch(result.output, /Start the dev app/);
    assert.equal(existsSync(removed), false);
    assert.equal(existsSync(preferences), false);
    preserved([...files.dev, ...files.release]);
  },
);

test(
  "Linux stops before deleting children when an opened directory has moved",
  { skip: process.platform !== "linux" && "requires the Linux storage walker" },
  (t) => {
    const { files, preserved, run } = setup(t, "Linux");
    const directory = join(dirname(files.dev[0]), "sessions");
    const source = seed(join(directory, "example.jsonl"));
    // Change only the reported descriptor location. No directory moves.
    const result = run(["dev"], "reset dev", {
      TEST_MOVED_STORAGE_DIRECTORY: directory,
    });
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, /A Desktop storage entry moved or changed/);
    assert.match(result.output, /Reset incomplete/);
    preserved([source, ...files.dev.slice(1), ...files.release]);
  },
);

test(
  "Linux interrupts removal inside a target without deleting the remaining files",
  { skip: process.platform !== "linux" && "requires the Linux storage walker" },
  (t) => {
    const { credentialFiles, files, preserved, run } = setup(t, "Linux");
    const directory = join(dirname(files.dev[0]), "sessions");
    const sessions = ["first", "second"].map((name) =>
      seed(join(directory, name)),
    );
    const result = run(["dev"], "reset dev", {
      TEST_INTERRUPT_IN_DIRECTORY: directory,
    });

    assert.equal(result.status, 1, result.output);
    assert.match(result.output, /Reset interrupted\./);
    assert.match(
      result.output,
      /Reset incomplete\. Selected Desktop credentials were cleared\./,
    );
    assert.match(
      result.output,
      /Some files in dev storage under XDG_DATA_HOME may already be gone\./,
    );
    assert.doesNotMatch(result.output, /Start the dev app/);
    const remaining = sessions.filter(existsSync);
    assert.equal(remaining.length, 1);
    preserved([
      ...remaining,
      ...files.dev.slice(1),
      ...files.release,
      ...credentialFiles("release"),
    ]);
  },
);

test("a final process check detects Desktop starting after preferences cleanup", (t) => {
  const { files, preferences, preserved, run } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", {
    TEST_ANTIBURN_AFTER_PREFERENCES: "1",
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Quit both Antiburn Desktop profiles.*PIDs: 123/);
  assert.match(result.output, /Reset incomplete/);
  assert.doesNotMatch(result.output, /Start the dev app/);
  assert.equal(existsSync(preferences), true);
  preserved(files.release);
});

test("a final process check detects Desktop starting during the database walk", (t) => {
  const { files, preserved, run } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", {
    TEST_ANTIBURN_DURING_FINAL_WALK: "1",
    TEST_DATA_DIRECTORY: dirname(files.dev[0]),
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Quit both Antiburn Desktop profiles.*PIDs: 123/);
  assert.match(result.output, /Reset incomplete/);
  assert.doesNotMatch(result.output, /Verified that|Start the dev app/);
  assert.equal(files.dev.some(existsSync), false);
  preserved(files.release);
});

for (const os of ["Darwin", "Linux"]) {
  test(`${os}: a reader that appears during keyring preparation prevents both deletions`, (t) => {
    const { credentials, files, preferences, preserved, run } = setup(t, os);
    const result = run(["dev"], "reset dev", {
      TEST_LATE_READER_DIR: dirname(files.dev[0]),
    });
    assert.equal(result.status, 1, result.output);
    assert.match(result.output, /storage readers/);
    assert.doesNotMatch(result.output, /Reset incomplete/);
    preserved([...files.dev, ...files.release]);
    assert.equal(readFileSync(credentials, "utf8"), "");
    assert.equal(existsSync(preferences), false);
  });
}

test("the check after Keychain unlock finds a new linked target", (t) => {
  const { credentials, files, home, preserved, run } = setup(t, "Darwin");
  const caches = dirname(files.dev[1]);
  const outside = join(home, "outside selected profile");
  renameSync(caches, outside);
  const result = run(["dev"], "reset dev", {
    TEST_PREPARE_LINK: caches,
    TEST_LINK_TARGET: outside,
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /symbolic link/);
  preserved([...files.dev, ...files.release]);
  assert.equal(readFileSync(credentials, "utf8"), "");
});

test("a locked Linux credential stops before clearing either service", (t) => {
  const { credentialFiles, credentials, files, preserved, run } = setup(
    t,
    "Linux",
  );
  const result = run(["dev"], "reset dev", {
    TEST_LOCKED_SERVICE: `${identifiers.dev}.typesafe`,
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Unlock the Desktop keyring/);
  preserved([...files.dev, ...files.release, ...credentialFiles("dev")]);
  assert.equal(readFileSync(credentials, "utf8"), "");
});

test("Linux does not invoke a credential deletion prompt", (t) => {
  const { credentials, files, preserved, run } = setup(t, "Linux");
  const id = identifiers.dev;
  const result = run(["dev"], "reset dev", {
    TEST_DELETE_PROMPT: `${id}.typesafe`,
  });
  assert.equal(result.status, 1, result.output);
  assert.match(
    result.output,
    /Secret Service needs confirmation to delete a credential for .*\.typesafe/,
  );
  assert.match(
    result.output,
    /Some selected Desktop credentials may have been removed/,
  );
  assert.match(result.output, /No Desktop files were removed/);
  assert.match(result.output, /rerun scripts\/reset.sh dev/);
  preserved([...files.dev, ...files.release]);
  assert.equal(readFileSync(credentials, "utf8"), `${id}\n${id}\n`);
});

test("a reader that opens a later target stops removal and reports progress", (t) => {
  const { files, preferences, preserved, run } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", {
    TEST_FIRST_FILE: files.dev[0],
    TEST_READER_DURING_REMOVAL: dirname(files.dev[1]),
  });
  assert.equal(result.status, 1, result.output);
  assert.match(
    result.output,
    /Close Antiburn and other Desktop storage readers.*Storage: ~\/Library\/Caches\/.*PIDs: 123/,
  );
  assert.match(
    result.output,
    /Reset incomplete\. Selected Desktop credentials were cleared\./,
  );
  assert.match(
    result.output,
    /Deleted: ~\/Library\/Application Support\/ai\.antiburn\.desktop\.debug\./,
  );
  assert.match(result.output, /The macOS preferences cleanup did not run\./);
  assert.match(
    result.output,
    /Fix the reported problem, then rerun scripts\/reset\.sh dev\./,
  );
  assert.doesNotMatch(result.output, /Start the dev app/);
  assert.equal(existsSync(files.dev[0]), false);
  assert.equal(existsSync(preferences), false);
  preserved([...files.dev.slice(1), ...files.release]);
});

test("a provider path redirected during removal protects the later target", (t) => {
  const { files, home, preserved, run } = setup(t, "Linux");
  const config = dirname(files.dev[1]);
  const source = seed(join(config, "sessions", "example.jsonl"));
  const link = join(home, "provider config");
  const result = run(["dev"], "reset dev", {
    CODEX_HOME: link,
    TEST_FIRST_FILE: files.dev[0],
    TEST_LINK_TARGET: config,
    TEST_PROVIDER_LINK_DURING_REMOVAL: link,
  });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /overlaps provider/);
  assert.match(
    result.output,
    /Reset incomplete\. Selected Desktop credentials were cleared\./,
  );
  assert.match(result.output, /Deleted: dev storage under XDG_DATA_HOME\./);
  assert.equal(existsSync(files.dev[0]), false);
  preserved([...files.dev.slice(1), ...files.release, source]);
});

test(
  "a failed unlink reports cleared credentials, deleted targets and the incomplete target",
  { skip: process.getuid?.() === 0 && "root bypasses directory permissions" },
  (t) => {
    const { files, preferences, preserved, run } = setup(t, "Darwin");
    const cache = dirname(files.dev[1]);
    chmodSync(cache, 0o500);
    let result;
    try {
      result = run(["dev"]);
    } finally {
      chmodSync(cache, 0o700);
    }
    assert.equal(result.status, 1, result.output);
    assert.match(
      result.output,
      /Could not remove ~\/Library\/Caches\/.* \(EACCES\)/,
    );
    assert.match(
      result.output,
      /Reset incomplete\. Selected Desktop credentials were cleared\./,
    );
    assert.match(result.output, /Deleted: ~\/Library\/Application Support\//);
    assert.match(
      result.output,
      /Some files in ~\/Library\/Caches\/.* may already be gone\./,
    );
    assert.match(result.output, /The macOS preferences cleanup did not run\./);
    assert.match(
      result.output,
      /Fix the reported problem, then rerun scripts\/reset\.sh dev\./,
    );
    assert.equal(existsSync(files.dev[0]), false);
    assert.equal(existsSync(preferences), false);
    preserved([...files.dev.slice(1), ...files.release]);
  },
);

test(
  "macOS reports protected Cookies and resets the other selected files",
  { skip: process.getuid?.() === 0 && "root bypasses directory permissions" },
  (t) => {
    const { files, home, preserved, run } = setup(t, "Darwin");
    const cookies = join(home, "Library/Cookies");
    chmodSync(cookies, 0o000);
    let result;
    try {
      result = run(["dev"]);
    } finally {
      chmodSync(cookies, 0o700);
    }
    assert.equal(result.status, 0, result.output);
    assert.match(result.output, /cookie.*remain/i);
    assert.match(
      result.output,
      /Deleted the dev Desktop credentials and all accessible profile data\./,
    );
    for (const path of files.dev) {
      assert.equal(existsSync(path), dirname(path) === cookies, path);
    }
    preserved(files.release);
  },
);
