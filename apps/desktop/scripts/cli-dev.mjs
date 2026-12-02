import { execFileSync } from "node:child_process"
import { targets } from "../../../scripts/build-cli-sidecar.mjs"

/** Map the host payload that the Desktop build script prepares. */
export function prepareCliDev(
  args,
  {
    readHost = () => execFileSync("rustc", ["-vV"], { encoding: "utf8" }),
    createConfig = () => "src-tauri/tauri.sidecar.conf.json",
  } = {},
) {
  const separator = args.indexOf("--")
  const tauriArgs = separator < 0 ? args : args.slice(0, separator)
  const forwardedArgs = separator < 0 ? [] : args.slice(separator)
  if (!tauriArgs.includes("--with-cli")) return args
  const host = /^host: (.+)$/m.exec(readHost())?.[1]?.trim()
  if (!targets.includes(host)) throw new Error("Unsupported CLI development host")
  const targetIndex = tauriArgs.indexOf("--target")
  const target =
    targetIndex >= 0
      ? tauriArgs[targetIndex + 1]
      : tauriArgs.find((arg) => arg.startsWith("--target="))?.slice(9)
  const hasTarget = targetIndex >= 0 || tauriArgs.some((arg) => arg.startsWith("--target="))
  if (hasTarget && (!target || target.startsWith("-")))
    throw new Error("CLI development target requires a value")
  if (target && target !== host)
    throw new Error("CLI development setup requires the host target")
  if (tauriArgs[0] !== "dev" && tauriArgs[0] !== "build")
    throw new Error("CLI setup requires a Tauri dev or build command")
  if (
    tauriArgs[0] === "build" &&
    !host.endsWith("-apple-darwin") &&
    !tauriArgs.includes("--no-bundle")
  ) {
    throw new Error(
      "Manual CLI bundles on Windows and Linux are unsupported. Use --no-bundle locally or the release workflow, which prepares and seals the CLI before bundling.",
    )
  }
  return [
    ...tauriArgs.filter((arg) => arg !== "--with-cli"),
    "--config",
    createConfig(),
    ...forwardedArgs,
  ]
}
