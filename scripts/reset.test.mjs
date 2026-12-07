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

const script = join(import.meta.dirname, "reset.sh");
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

function seedCompletedOnboarding(database) {
  mkdirSync(dirname(database), { recursive: true });
  writeFileSync(database, "");
  execFileSync("python3", [
    "-c",
    `import sqlite3, sys
from contextlib import closing
with closing(sqlite3.connect(sys.argv[1])) as store, store:
    store.execute("CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
    store.execute("INSERT INTO setting VALUES (?, ?)", ("internal:desktopOnboardingState", '"completed"'))`,
    database,
  ]);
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

function setup(t, os) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "antiburn-reset-")));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const home = join(root, "test home");
  const config = join(home, "xdg config");
  const bin = join(root, "bin");
  mkdirSync(bin);
  const credentials = join(root, "credentials.log");
  writeFileSync(credentials, "");
  // Only these real programs can run. Host credential and database tools stay off PATH.
  for (const name of ["python3", "ln", "mv"]) {
    const path = execFileSync("/bin/sh", ["-c", `command -v ${name}`], {
      encoding: "utf8",
    }).trim();
    symlinkSync(path, join(bin, name));
  }
  const commands = {
    pgrep: `if [ -n "$TEST_ANTIBURN_RUNNING" ] ||
  { [ -n "$TEST_ANTIBURN_AFTER_CREDENTIALS" ] && [ -s "$TEST_CREDENTIALS" ]; } ||
  { [ -n "$TEST_ANTIBURN_AFTER_PREFERENCES" ] && [ -f "$TMPDIR/preferences-cleared" ]; }; then
  echo 123
  exit 0
fi
exit 1`,
    lsof: `for arg do
  if [ "$arg" = "$TEST_READER_DIR" ]; then echo p123; fi
  if [ "$arg" = "$TEST_LATE_READER_DIR" ] && [ -f "$TMPDIR/keyring-prepared" ]; then echo p123; fi
  if [ "$arg" = "$TEST_READER_DURING_REMOVAL" ] && [ ! -e "$TEST_FIRST_FILE" ]; then echo p123; fi
 done
if [ -n "$TEST_LSOF_WARNING" ]; then printf '%s\\n' "$TEST_LSOF_WARNING" >&2; fi
exit 1`,
    swift: `shift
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
    gdbus: `exec python3 - "$@" <<'PY'
import os, sys
from pathlib import Path

root = Path(os.environ["TMPDIR"])
destination, path, method = sys.argv[4], sys.argv[6], sys.argv[8]
if method == "org.freedesktop.DBus.StartServiceByName":
    print("(uint32 1,)")
elif method == "org.freedesktop.DBus.GetNameOwner":
    print("(':1.42',)")
elif destination != ":1.42":
    sys.exit(2)
elif method == "org.freedesktop.Secret.Service.SearchItems":
    service = sys.argv[9][len("{'service': '"):-len("'}")]
    (root / "keyring-prepared").touch()
    paths = [f"'/example/{service.replace('.', '_')}/{account}'"
             for account in ("current", "legacy") if (root / f"{service}.{account}").exists()]
    items = "[objectpath " + ", ".join(paths) + "]" if paths else "@ao []"
    if os.environ.get("TEST_LOCKED_SERVICE") == service:
        print(f"(@ao [], {items})")
    else:
        print(f"({items}, @ao [])")
elif method == "org.freedesktop.Secret.Item.Delete":
    _, _, key, account = path.split("/")
    service = key.replace("_", ".")
    if os.environ.get("TEST_DELETE_PROMPT") == service:
        print("(objectpath '/example/prompt',)")
    else:
        (root / f"{service}.{account}").unlink()
        with open(os.environ["TEST_CREDENTIALS"], "a") as log:
            print(service, file=log)
        print("(objectpath '/',)")
else:
    sys.exit(2)
PY`,
  };
  for (const [name, body] of Object.entries(commands)) {
    writeFileSync(join(bin, name), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
  }
  // Select the profile layout; use the host kernel for all file operations.
  writeFileSync(
    join(bin, "sitecustomize.py"),
    `import os, platform, sys
platform.system = lambda: os.environ["TEST_OS"]

replacement = os.environ.get("TEST_RESTORE_DURING_VERIFY")
if replacement:
    def restore_during_cache_check(event, args):
        # Open the caches parent to check the selected profile's cache directory.
        if (event == "open" and args[0] == "Caches"
                and os.path.isfile(os.path.join(os.environ["TMPDIR"], "preferences-cleared"))
                and os.path.isdir(replacement)):
            os.rename(replacement, os.environ["TEST_DATA_DIRECTORY"])

    sys.addaudithook(restore_during_cache_check)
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

  function run(args, answer = `reset ${args[0] ?? "dev"}`, env = {}) {
    // Give Bash terminal input without attaching it to the developer's terminal.
    const terminal = `import os, pty, subprocess, sys
master, slave = pty.openpty()
os.write(master, (sys.argv[1] + "\\n").encode())
result = subprocess.run(["/bin/bash", *sys.argv[2:]], stdin=slave)
sys.exit(result.returncode)`;
    const command = ["-c", terminal, answer, script, ...args];
    const result = spawnSync(join(bin, "python3"), command, {
      cwd: root,
      env: {
        HOME: home,
        XDG_CONFIG_HOME: config,
        PATH: bin,
        PYTHONPATH: bin,
        TMPDIR: root,
        TEST_OS: os,
        TEST_CREDENTIALS: credentials,
        ...env,
      },
      encoding: "utf8",
      timeout: 15_000,
    });
    assert.ifError(result.error);
    assert.equal(result.signal, null);
    return { status: result.status, output: result.stdout + result.stderr };
  }

  function preserved(paths) {
    for (const path of [...paths, ...protectedFiles]) {
      assert.equal(readFileSync(path, "utf8"), path);
    }
  }

  return {
    credentialFiles,
    credentials,
    files,
    home,
    preferences: join(root, "preferences-cleared"),
    preserved,
    run,
  };
}

test("a sudo invocation stops before confirmation or deletion", (t) => {
  const { credentials, files, preserved, run } = setup(t, "Darwin");
  const result = run(["dev"], "reset dev", { SUDO_UID: "501" });
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, /Reset stopped before deletion.*without sudo/);
  assert.doesNotMatch(result.output, /to continue/);
  assert.equal(readFileSync(credentials, "utf8"), "");
  preserved([...files.dev, ...files.release]);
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
      } else {
        assert.deepEqual(cleared, [id, `${id}.typesafe`]);
        assert.equal(existsSync(preferences), true);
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
  const { files, preserved, run } = setup(t, "Darwin");
  const database = files.dev[0];
  seedCompletedOnboarding(database);
  const sidecars = ["-wal", "-shm", "-journal"].map((suffix) =>
    seed(database + suffix),
  );
  const result = run(["dev"]);
  assert.equal(result.status, 0, result.output);
  assert.ok(result.output.includes(`Verified that ${database}`), result.output);
  assert.match(result.output, /Start the dev app to run onboarding again/);
  assert.equal([database, ...sidecars].some(existsSync), false);
  preserved(files.release);
});

for (const [when, variable] of [
  ["during preferences cleanup", "TEST_RESTORE_DATA"],
  ["when the Swift helper exits", "TEST_RESTORE_ON_SWIFT_EXIT"],
  ["during cache verification", "TEST_RESTORE_DURING_VERIFY"],
]) {
  test(`macOS debug reset fails if the onboarding database returns ${when}`, (t) => {
    const { files, home, preserved, run } = setup(t, "Darwin");
    const database = files.dev[0];
    const replacement = join(dirname(home), "replacement debug data");
    seedCompletedOnboarding(join(replacement, basename(database)));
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
    assert.doesNotMatch(result.output, /Start the dev app/);
    assert.equal(existsSync(database), true);
    preserved(files.release);
  });
}

test("macOS reset can clean up a profile whose database is already absent", (t) => {
  const { files, preserved, run } = setup(t, "Darwin");
  const database = files.dev[0];
  const sidecar = seed(`${database}-wal`);
  rmSync(database);
  const result = run(["dev"]);
  assert.equal(result.status, 0, result.output);
  assert.match(result.output, /database is already absent/);
  assert.match(
    result.output,
    /Verified that .* and its SQLite sidecars are absent/,
  );
  assert.equal([sidecar, ...files.dev].some(existsSync), false);
  preserved(files.release);
});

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
    for (const path of files.dev) {
      assert.equal(existsSync(path), dirname(path) === cookies, path);
    }
    preserved(files.release);
  },
);
