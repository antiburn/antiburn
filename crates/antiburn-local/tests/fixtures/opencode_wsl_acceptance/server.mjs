// Synthetic service for the Windows-to-WSL bridge test.
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import {
  existsSync,
  mkdirSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { pathToFileURL } from "node:url";

export const safetyFlags = [
  "OPENCODE_DISABLE_AUTOUPDATE",
  "OPENCODE_DISABLE_MODELS_FETCH",
  "OPENCODE_DISABLE_DEFAULT_PLUGINS",
  "OPENCODE_SKIP_MIGRATIONS",
];

const shellQuote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

/** Use a fresh test home and a cutoff in Unix seconds. Refuse to replace an existing CLI. */
export function installCliTrap(home, cutoff) {
  const query =
    "WITH RECURSIVE ancestors(id, parent_id) AS (" +
    `SELECT id, parent_id FROM session WHERE time_updated >= ${cutoff * 1000} ` +
    "UNION SELECT parent.id, parent.parent_id FROM session parent " +
    "JOIN ancestors child ON child.parent_id = parent.id" +
    "), roots(id) AS (SELECT id FROM ancestors WHERE parent_id IS NULL), " +
    "cluster(id) AS (SELECT id FROM roots UNION ALL SELECT child.id FROM session child " +
    "JOIN cluster parent ON child.parent_id = parent.id) " +
    "SELECT session.id, session.parent_id, session.directory, session.title, " +
    "session.time_created, session.time_updated FROM session JOIN cluster USING (id)";
  const args = ["--pure", "db", query, "--format", "json"];
  const checks = [
    '[ "$#" -eq 5 ]',
    ...args.map((arg, index) => `[ "$${index + 1}" = ${shellQuote(arg)} ]`),
    ...safetyFlags.map((name) => `[ "\${${name}-}" = true ]`),
  ];
  const trap = join(home, ".opencode/bin/opencode");
  mkdirSync(dirname(trap), { recursive: true });
  writeFileSync(
    trap,
    `#!/bin/sh
set -eu
deny() {
  printf '%s\\n' "$@" >> "$HOME/unexpected-opencode-command"
  exit 97
}
${checks.map((check) => `${check} || deny "$@"`).join("\n")}
printf '%s\\n' ${shellQuote(JSON.stringify(args))} >> "$HOME/opencode-commands.jsonl"
printf '[]\\n'
`,
    { mode: 0o700, flag: "wx" },
  );
  return args;
}

/** Run on loopback with the isolated HOME until the runner writes a stop file. */
async function serve(home) {
  if (homedir() !== home)
    throw new Error("The service must use the isolated test HOME");
  const state = join(home, ".local/state/opencode");
  mkdirSync(state, { recursive: true });
  const registration = join(state, "service.json");
  if (existsSync(registration))
    throw new Error("The test must not replace a service registration");

  const password = randomBytes(32).toString("hex");
  const authorization = `Basic ${Buffer.from(`opencode:${password}`).toString("base64")}`;
  const updated = Math.floor(Date.now() / 1000);
  const stamp = updated * 1000;
  const info = {
    id: "ses_wsl_acceptance",
    projectID: "synthetic-project",
    location: { directory: "/work/synthetic-project" },
    title: "Synthetic WSL transfer",
    time: { created: stamp, updated: stamp },
    model: { id: "synthetic-model", providerID: "synthetic-provider" },
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    cost: 0,
  };
  const toolTime = { created: stamp, completed: stamp + 1 };
  const messages = [
    {
      id: "msg_user",
      type: "user",
      text: "synthetic pipe request: café 雪\nsecond line",
      time: { created: stamp },
    },
    {
      id: "msg_assistant",
      type: "assistant",
      agent: "build",
      model: info.model,
      time: toolTime,
      content: [
        {
          id: "call_read",
          type: "tool",
          name: "read",
          state: {
            status: "completed",
            input: { path: "synthetic.txt" },
            content: [{ type: "text", text: "x".repeat(256 * 1024 + 17) }],
          },
          time: toolTime,
        },
      ],
    },
  ];
  const responses = new Map([
    ["/api/info", { pid: process.pid, version: "2.0.32" }],
    ["/api/session?limit=100&order=desc", { data: [info], cursor: {} }],
    [
      "/api/experimental/session/ses_wsl_acceptance/export",
      { data: { info, messages } },
    ],
  ]);
  const requests = [];
  const server = createServer((request, reply) => {
    const authorized = request.headers.authorization === authorization;
    const status =
      request.method === "GET" && authorized && responses.has(request.url)
        ? 200
        : 403;
    const body = Buffer.from(
      JSON.stringify(status === 200 ? responses.get(request.url) : {}),
    );
    requests.push({
      method: request.method,
      path: request.url,
      authorized,
      status,
      bytes: body.length,
    });
    writeFileSync(join(home, "requests.json"), JSON.stringify(requests));
    reply.writeHead(status, {
      "Content-Length": body.length,
      Connection: "close",
    });
    reply.end(body);
  });
  server.setTimeout(2000, (socket) => socket.destroy());
  installCliTrap(home, updated - 60);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  let registered = false;
  try {
    writeFileSync(
      registration,
      JSON.stringify({
        id: "synthetic-wsl-acceptance",
        pid: process.pid,
        version: "2.0.32",
        url: `http://127.0.0.1:${server.address().port}`,
        password,
      }),
      { flag: "wx", mode: 0o600 },
    );
    registered = true;
    writeFileSync(join(home, "ready.tmp"), JSON.stringify({ updated }));
    renameSync(join(home, "ready.tmp"), join(home, "ready.json"));
    const deadline = performance.now() + 120_000;
    while (!existsSync(join(home, "stop"))) {
      if (performance.now() >= deadline)
        throw new Error("The isolated service reached its deadline");
      await delay(100);
    }
  } finally {
    if (registered) rmSync(registration, { force: true });
    server.close();
    server.closeAllConnections();
  }
}

// WSL reads the fixture from stdin to avoid depending on path mapping for code.
const entry = process.argv[1];
if (entry === "-" || (entry && import.meta.url === pathToFileURL(entry).href)) {
  await serve(process.argv[2]);
}
