import { spawn, spawnSync } from "node:child_process"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { readFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join, sep } from "node:path"
import { parseEnv } from "node:util"
import { fileURLToPath } from "node:url"
import { prepareCliDev } from "./cli-dev.mjs"

const envPath = fileURLToPath(new URL("../.env", import.meta.url))
let localEnv = {}

try {
  localEnv = parseEnv(await readFile(envPath, "utf8"))
} catch (error) {
  if (error?.code !== "ENOENT") throw error
}

const isWindows = process.platform === "win32"
const command = isWindows ? "tauri.cmd" : "tauri"
const inputArgs = process.argv.slice(2)
const separator = inputArgs.indexOf("--")
const tauriArgs = separator < 0 ? inputArgs : inputArgs.slice(0, separator)
const runnerArgs = separator < 0 ? [] : inputArgs.slice(separator + 1)
const appSeparator = runnerArgs.indexOf("--")
const cargoArgs = appSeparator < 0 ? runnerArgs : runnerArgs.slice(0, appSeparator)
// Select the non-default Rust feature only for debug development commands.
// Repeated --features options preserve the caller's other Cargo features.
// Cargo short value options such as -F consume the rest of their flag cluster.
const cloudDev =
  (tauriArgs[0] === "dev" ||
    (tauriArgs[0] === "build" &&
      (tauriArgs.includes("--debug") || tauriArgs.includes("-d")))) &&
  !tauriArgs.includes("--release") &&
  !cargoArgs.some(
    (argument) =>
      /^-[vqh]*r/.test(argument) ||
      argument === "--release" ||
      argument === "--profile" ||
      argument.startsWith("--profile="),
  )
if (cloudDev) inputArgs.splice(1, 0, "--features", "cloud")
let cliStage
let cliPayload
const preparedArgs = prepareCliDev(inputArgs, {
  createConfig() {
    cliStage = mkdtempSync(join(tmpdir(), "antiburn-cli-build-"))
    process.on("exit", () => rmSync(cliStage, { recursive: true, force: true }))
    cliPayload = join(cliStage, "payload")
    mkdirSync(cliPayload)
    const config = join(cliStage, "tauri.conf.json")
    writeFileSync(
      config,
      JSON.stringify({ bundle: { resources: { [`${cliPayload}${sep}`]: "cli-payload/" } } }),
    )
    return config
  },
})
// Node refuses to spawn a `.cmd` file directly since 20.x, so Windows goes
// through the shell. The shell receives one joined command line, which splits
// an argument that contains a space, so quote those arguments here.
const args = preparedArgs.map((argument) => {
  if (!isWindows || !/[\s&|<>^"]/.test(argument)) return argument
  return `"${argument.replaceAll('"', '\\"')}"`
})
const child = spawn(command, args, {
  env: {
    ...localEnv,
    ...process.env,
    ANTIBURN_STAGE_CLI: cliPayload,
  },
  stdio: "inherit",
  shell: isWindows,
  detached: !isWindows,
})

let shutdownSignal = null
let forceKillTimer = null

function processGroupExists() {
  if (!child.pid) return false
  try {
    process.kill(-child.pid, 0)
    return true
  } catch (error) {
    if (error?.code === "ESRCH") return false
    return true
  }
}

function signalChild(signal) {
  if (!child.pid || (isWindows && (child.exitCode != null || child.signalCode != null))) return
  if (isWindows) {
    const args = ["/pid", String(child.pid), "/t"]
    if (signal === "SIGKILL") args.push("/f")
    spawnSync("taskkill", args, { stdio: "ignore" })
    return
  }
  try {
    process.kill(-child.pid, signal)
  } catch (error) {
    // macOS answers EPERM when no member of the group can take the signal,
    // such as a crashed app that the crash reporter still holds. Throwing
    // here hides the app's own exit, so skip the signal instead.
    if (error?.code !== "ESRCH" && error?.code !== "EPERM") throw error
  }
}

function scheduleForceKill() {
  if (forceKillTimer) clearTimeout(forceKillTimer)
  forceKillTimer = setTimeout(() => {
    forceKillTimer = null
    signalChild("SIGKILL")
  }, 5_000)
}

function finishChildExit(code, signal) {
  const exitSignal = shutdownSignal ?? signal
  if (exitSignal) process.kill(process.pid, exitSignal)
  else process.exitCode = code ?? 1
}

function cleanupAfterExit(code, signal) {
  if (isWindows) {
    finishChildExit(code, signal)
    return
  }

  signalChild("SIGTERM")
  setTimeout(() => {
    if (!processGroupExists()) {
      finishChildExit(code, signal)
      return
    }
    forceKillTimer = setTimeout(() => {
      forceKillTimer = null
      signalChild("SIGKILL")
      finishChildExit(code, signal)
    }, 5_000)
  }, 100)
}

for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) {
  process.once(signal, () => {
    shutdownSignal = signal
    signalChild(signal)
    scheduleForceKill()
  })
}

child.on("error", (error) => {
  console.error(error.message)
  process.exitCode = 1
})

child.on("exit", (code, signal) => {
  if (forceKillTimer) clearTimeout(forceKillTimer)
  cleanupAfterExit(code, signal)
})

process.on("exit", () => signalChild("SIGTERM"))
