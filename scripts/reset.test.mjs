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
import { dirname, join } from "node:path";
import test from "node:test";

const script = join(import.meta.dirname, "reset.sh");
const profiles = ["dev", "release"];

function seed(path) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, path);
  return path;
}

function profileFiles(home, os, profile, config) {
  const dev = profile === "dev";
  const id = dev ? "ai.antiburn.desktop.debug" : "ai.antiburn.desktop";
  const app = dev ? "antiburn-debug" : "antiburn";
  const database = `${app}.sqlite3`;
  if (os === "Linux") {
    return [
      join(home, ".local/share", id, database),
      join(config, id, "settings"),
      join(home, ".cache", id, "cache"),
      join(home, ".local/state", app, "logs/session.log"),
      ...(dev ? [] : [join(config, "autostart/antiburn.desktop")]),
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
  for (const name of ["python3", "cat"]) {
    const path = execFileSync("/bin/sh", ["-c", `command -v ${name}`], {
      encoding: "utf8",
    }).trim();
    symlinkSync(path, join(bin, name));
  }
  const commands = {
    pgrep: "exit 1",
    lsof: `for arg do
  if [ "$arg" = "$TEST_READER_DIR" ]; then echo p123; fi
done
exit 1`,
    swift: 'cat >/dev/null\nprintf "%s\\n" "$*" >> "$TEST_CREDENTIALS"',
    gdbus: `for query do :; done
service=\${query#*": '"}
service=\${service%"'}"}
if [ -f "$TMPDIR/$service.cleared" ]; then
  echo "(@ao [], @ao [])"
else
  echo "([objectpath '/example/item'], @ao [])"
fi`,
    "secret-tool": `[ "$1" = clear ] && [ "$2" = service ] || exit 2
printf '%s\\n' "$3" >> "$TEST_CREDENTIALS"
: > "$TMPDIR/$3.cleared"`,
  };
  for (const [name, body] of Object.entries(commands)) {
    writeFileSync(join(bin, name), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
  }
  // Select the profile layout; use the host kernel for all file operations.
  writeFileSync(
    join(bin, "sitecustomize.py"),
    'import os, platform\nplatform.system = lambda: os.environ["TEST_OS"]\n',
  );
  const files = Object.fromEntries(
    profiles.map((p) => [p, profileFiles(home, os, p, config).map(seed)]),
  );
  const providers = [
    ".claude/projects/example/session.jsonl",
    ".codex/sessions/example.jsonl",
    ".local/share/opencode/opencode.db",
  ].map((name) => seed(join(home, name)));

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
    for (const path of [...paths, ...providers]) {
      assert.equal(readFileSync(path, "utf8"), path);
    }
  }

  return { credentials, files, home, preserved, run };
}

for (const os of ["Linux", "Darwin"]) {
  for (const [label, args, profile] of [
    ["no argument", [], "dev"],
    ["dev", ["dev"], "dev"],
    ["release", ["release"], "release"],
  ]) {
    test(`${os}: ${label} clears only the ${profile} profile`, (t) => {
      const { credentials, files, preserved, run } = setup(t, os);
      const result = run(args);
      assert.equal(result.status, 0, result.output);
      for (const file of files[profile]) {
        assert.equal(existsSync(file), false, file);
      }
      preserved(files[profile === "dev" ? "release" : "dev"]);
      const log = readFileSync(credentials, "utf8");
      const ids = log.match(/ai\.antiburn\.desktop(?:\.[a-z]+)*/g) ?? [];
      const id = `ai.antiburn.desktop${profile === "dev" ? ".debug" : ""}`;
      assert.deepEqual(new Set(ids), new Set([id, `${id}.typesafe`]));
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
    assert.match(result.output, readerDir ? /storage readers/i : /symbolic link/i);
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
      join(root, cacheInsideProvider ? "ai.antiburn.desktop.debug" : "sessions", "example"),
    );
    const result = run(["dev"], "reset dev", { [variable]: root });
    assert.notEqual(result.status, 0, result.output);
    preserved([...files.dev, ...files.release, canary]);
    assert.equal(readFileSync(credentials, "utf8"), "");
  });
}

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
