import { invoke } from "@tauri-apps/api/core"
import { getCurrentWindow } from "@tauri-apps/api/window"
import { hasShell } from "./ipc"
import type { LocalToolsStatus } from "./ipcPayloads"
import { listen } from "./tauriEvents"

/** Read CLI installation status and observe setup updates for this window. */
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
      ? listen<LocalToolsStatus>("local-tools:changed", (event) => listener(event.payload), {
          target: getCurrentWindow().label,
        })
      : () => {},
}
