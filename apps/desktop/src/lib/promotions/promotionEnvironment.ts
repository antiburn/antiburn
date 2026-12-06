import {
  getMainWindowVisible,
  onMainWindowVisibilityChanged,
  getPromotionReadiness,
  hasShell,
  markPromotionsSeen,
  retirePromotion,
  onOnboardingChanged,
  type PromotionReadiness,
} from "../ipc"
import { PROMOTION_LAUNCHER_OPENED_KEY } from "./PromotionSession"
import type { PromotionEnvironment } from "./PromotionSession"

const LEGACY_SEEN_KEY = "antiburn.promotions.seen.v1"
const PENDING_SEEN_KEY = "antiburn.promotions.pending-seen.v1"
const BROWSER_RETIRED_KEY = "antiburn.promotions.retired.v1"
const unavailable: PromotionReadiness = {
  manual: false,
  automatic: false,
  cloudEnabled: null,
  claudeModInstalled: false,
  seenPromotions: [],
  retiredPromotions: null,
}

let manualReady = false
let revision = 0
const pendingSeen = new Set<string>()
let pendingMigration: { raw: string; keys: readonly string[] } | undefined
let savingSeen = false

/** Merge queued pairs and leave a failed batch ready for the next focus refresh. */
async function flushSeen(): Promise<void> {
  if (savingSeen || (!pendingSeen.size && !pendingMigration)) return
  const migration = pendingMigration
  const keys = [...new Set([...pendingSeen, ...(migration?.keys ?? [])])]
  savingSeen = true
  try {
    await markPromotionsSeen(keys)
  } catch {
    return
  } finally {
    savingSeen = false
  }
  for (const key of keys) pendingSeen.delete(key)
  savePendingSeen(keys)
  if (migration && migration === pendingMigration) {
    pendingMigration = undefined
    try {
      if (localStorage.getItem(LEGACY_SEEN_KEY) === migration.raw) {
        localStorage.removeItem(LEGACY_SEEN_KEY)
      }
    } catch {
      // A later launch can import the same pairs again.
    }
  }
  void flushSeen()
}

function readSeenKeys(raw: string | null): readonly string[] {
  const parsed: unknown = JSON.parse(raw ?? "[]")
  return Array.isArray(parsed)
    ? parsed.filter((value): value is string => typeof value === "string")
    : []
}

function isSeenPair(key: string): boolean {
  const match = /^([a-z0-9]+(?:-[a-z0-9]+)*)@([1-9][0-9]*)$/.exec(key)
  return match?.[0] === key && Number.isSafeInteger(Number(match[2]))
}

function readPendingSeen(): readonly string[] {
  try {
    return readSeenKeys(localStorage.getItem(PENDING_SEEN_KEY)).filter(isSeenPair)
  } catch {
    return []
  }
}

/** Keep unacknowledged presentations available after the renderer exits. */
function savePendingSeen(committed: readonly string[] = []): void {
  try {
    const saved = new Set([...readPendingSeen(), ...pendingSeen])
    for (const key of committed) saved.delete(key)
    if (saved.size) localStorage.setItem(PENDING_SEEN_KEY, JSON.stringify([...saved]))
    else localStorage.removeItem(PENDING_SEEN_KEY)
  } catch {
    // Retry from memory when local storage is unavailable.
  }
}

async function refreshReadiness() {
  const request = ++revision
  const readiness = await getPromotionReadiness()
    .then((ready) => {
      if (hasShell()) return ready
      return {
        ...ready,
        retiredPromotions: readSeenKeys(localStorage.getItem(BROWSER_RETIRED_KEY)),
      }
    })
    .catch(() => unavailable)
  if (request !== revision) return undefined
  manualReady = readiness.manual
  return readiness
}

export const promotionEnvironment: PromotionEnvironment = {
  isManualReady: () => manualReady,
  loadReady: async () => (await refreshReadiness()) ?? unavailable,
  onReady: async (listener) => {
    let active = true
    let refresh = 0
    const sync = () => {
      const request = ++refresh
      void refreshReadiness().then((ready) => {
        if (active && request === refresh && ready !== undefined) listener(ready)
      })
    }
    const changed = () => {
      manualReady = false
      listener(unavailable)
      sync()
    }
    const focused = () => {
      void flushSeen()
      sync()
    }
    const visibilityChanged = () => {
      if (document.visibilityState === "visible") sync()
    }
    const stop = await onOnboardingChanged(changed).catch(() => () => {})
    window.addEventListener("focus", focused)
    document.addEventListener("visibilitychange", visibilityChanged)
    return () => {
      active = false
      stop()
      window.removeEventListener("focus", focused)
      document.removeEventListener("visibilitychange", visibilityChanged)
    }
  },
  loadVisible: getMainWindowVisible,
  onVisible: onMainWindowVisibilityChanged,
  isForeground: () => document.visibilityState === "visible" && document.hasFocus(),
  restoreLegacySeen() {
    const native = hasShell()
    if (native) {
      for (const key of readPendingSeen()) pendingSeen.add(key)
    }
    const recovered = [...pendingSeen]
    try {
      const raw = localStorage.getItem(LEGACY_SEEN_KEY)
      const keys = [...new Set(readSeenKeys(raw).filter(isSeenPair))]
      if (native && raw !== null && keys.length && pendingMigration?.raw !== raw) {
        pendingMigration = { raw, keys }
      }
      return [...new Set([...keys, ...recovered])]
    } catch {
      return recovered
    } finally {
      if (native) void flushSeen()
    }
  },
  writeSeen(key) {
    if (hasShell()) {
      pendingSeen.add(key)
      savePendingSeen()
      void flushSeen()
      return
    }
    try {
      const seen = new Set(readSeenKeys(localStorage.getItem(LEGACY_SEEN_KEY)))
      seen.add(key)
      localStorage.setItem(LEGACY_SEEN_KEY, JSON.stringify([...seen]))
    } catch {
      // Keep the seen pair in the session when browser storage is unavailable.
    }
  },
  async retire(id) {
    if (hasShell()) return retirePromotion(id)
    const retired = new Set(readSeenKeys(localStorage.getItem(BROWSER_RETIRED_KEY)))
    if (retired.has(id)) return false
    retired.add(id)
    localStorage.setItem(BROWSER_RETIRED_KEY, JSON.stringify([...retired]))
    return true
  },
  readLauncherOpened: () => localStorage.getItem(PROMOTION_LAUNCHER_OPENED_KEY),
  writeLauncherOpened: (value) => localStorage.setItem(PROMOTION_LAUNCHER_OPENED_KEY, value),
}
