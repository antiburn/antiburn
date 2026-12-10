import { vi } from "vitest"
import { emptyCloudSnapshot, type CloudPort, type CloudSnapshot } from "../../lib/cloud"
import type { LocalToolsStatus } from "../../lib/ipcPayloads"

/** Synthetic local tool status. The fixture does not inspect an installed CLI. */
export function localToolsStatus(
  phase: LocalToolsStatus["phase"] = "unavailable",
  revision = 0,
): LocalToolsStatus {
  return {
    revision,
    phase,
    cliInstalled: phase === "installed" || phase === "ready",
    cliTested: phase === "ready",
    skillInstalled: phase === "ready",
    terminal: phase === "ready" ? { command: "antiburn-dev", availability: "ready" } : null,
    reason: phase === "failed" ? "setup_unavailable" : null,
  }
}

/** Mock account and tool commands at the renderer boundary. */
export function cloudAccountFixture() {
  const destination = { id: "synthetic-personal", name: "Personal", kind: "personal" } as const
  let value: CloudSnapshot = {
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "signed_in",
    identity: { id: "synthetic-account", login: "Example" },
    grantId: "synthetic-grant",
    grantExpiresAt: 10_000,
    destination,
    draft: { screen: "folders" },
  }
  const accounts = new Set<(value: CloudSnapshot) => void>()
  const tools = new Set<(value: LocalToolsStatus) => void>()
  let localTools = localToolsStatus()
  const port: CloudPort = {
    workspaces: vi.fn(async () => [destination]),
    read: vi.fn(async () => value),
    watch: vi.fn(async (listener) => {
      accounts.add(listener)
      return vi.fn(() => {
        accounts.delete(listener)
      })
    }),
    begin: vi.fn(async () => value),
    cancel: vi.fn(async () => value),
    save: vi.fn(async (draft) => {
      value = { ...value, draft }
      return value
    }),
    signOut: vi.fn(async () => {
      value = { ...emptyCloudSnapshot, authEnabled: value.authEnabled, status: "signed_out" }
      return value
    }),
    localTools: {
      read: vi.fn(async () => localTools),
      watch: vi.fn(async (listener) => {
        tools.add(listener)
        return vi.fn(() => {
          tools.delete(listener)
        })
      }),
    },
  }
  return {
    port,
    emit: (patch: Partial<CloudSnapshot>) => {
      value = { ...value, ...patch }
      accounts.forEach((listener) => listener(value))
    },
    emitLocalTools: (status: LocalToolsStatus) => {
      localTools = status
      tools.forEach((listener) => listener(status))
    },
  }
}
