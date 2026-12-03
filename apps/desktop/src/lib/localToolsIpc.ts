import { invoke } from "@tauri-apps/api/core"
import { hasShell } from "./ipc"
import type { LocalToolsStatus } from "./ipcPayloads"
import { listen } from "./tauriEvents"

/** Observe debug CLI and skill setup without changing files or vendor settings. */
export const desktopLocalTools = {
  read: (): Promise<LocalToolsStatus> =>
    hasShell()
      ? invoke("get_local_tools_status")
      : Promise.resolve({
          revision: 0,
          phase: "unavailable",
          cliInstalled: false,
          cliTested: false,
          skillInstalled: false,
          terminal: null,
          reason: null,
        }),
  watch: async (listener: (status: LocalToolsStatus) => void) =>
    hasShell()
      ? listen<LocalToolsStatus>("local-tools:changed", (event) => listener(event.payload))
      : () => {},
}
