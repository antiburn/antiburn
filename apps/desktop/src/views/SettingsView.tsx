import { SettingsTargetFocus } from "./settings/SettingsTargetFocus"
import {
  type LucideIcon,
  Bell,
  Bot,
  Info,
  ListChecks,
  MessagesSquare,
  Palette,
  ShieldCheck,
  SlidersHorizontal,
  Gauge,
  SquareTerminal,
} from "lucide-react"
import { useState, useSyncExternalStore, type ReactNode } from "react"

import { Pane } from "../components/ui/Pane"
import { ScrollPane } from "../components/ui/ScrollPane"
import { ResponsiveNavigation } from "../components/ui/ResponsiveNavigation"
import { SidebarNav } from "../components/ui/SidebarNav"
import { closeCurrentWindow } from "../lib/ipc"
import { useGlobalKeydown } from "../lib/useGlobalKeydown"
import { isMacOS } from "../lib/platform"
import { useViewportWidth } from "../lib/viewport"
import { SETTINGS_PANES, isSettingsPane, type SettingsPane } from "../lib/settingsPanes"
import { AboutPane } from "./settings/AboutPane"
import { AppearancePane } from "./settings/AppearancePane"
import { CliSection } from "./settings/CliSection"
import { GeneralPane } from "./settings/GeneralPane"
import { AgentsStepSettings } from "./main-window/overview/stepSettings/AgentsStepSettings"
import { ChecksStepSettings } from "./main-window/overview/stepSettings/ChecksStepSettings"
import { SessionsStepSettings } from "./main-window/overview/stepSettings/SessionsStepSettings"
import { NotificationsPane } from "./settings/NotificationsPane"
import { PrivacyPane } from "./settings/PrivacyPane"
import { SettingsWindowSession } from "./settings/SettingsWindowSession"
import { UsagePane } from "./settings/UsagePane"
import { useAppSettings } from "./settings/useAppSettings"

/**
 * The standalone settings window: a source list on the left, one pane on the
 * right.
 *
 * Every pane writes through immediately (see `useAppSettings`), so the window
 * has no Save button and no dirty state — closing it can never discard a
 * choice.
 *
 * One thing arrives from outside the window: a requested pane. The popover's
 * attention banners open Settings *at* the section that can fix what they
 * reported, and the shell's sign-in link opens it at the account control. A
 * window being created takes the request as it mounts; a window that already
 * exists is told by event, because it is never re-mounted. The window never
 * receives the link itself. `src-tauri/src/app_link.rs` maps each link to a
 * fixed pane.
 */

// Setup comes first: General, then the agents, sessions, and checks the
// first run sets up. Then the panes that change what the app does, then the
// two panes that explain it. Privacy and About close the list. Each of
// the two answers a question about the app instead of changing its behavior.
// Software update lives inside About, with the build it updates, rather than
// as a pane of its own.
const PANE_ICONS: Record<SettingsPane, LucideIcon> = {
  general: SlidersHorizontal,
  agents: Bot,
  sessions: MessagesSquare,
  checks: ListChecks,
  notifications: Bell,
  usage: Gauge,
  appearance: Palette,
  cli: SquareTerminal,
  privacy: ShieldCheck,
  about: Info,
}
const PANES = SETTINGS_PANES.map((pane) => ({ ...pane, icon: PANE_ICONS[pane.id] }))

export function SettingsView() {
  const compact = useViewportWidth() < 720
  const [session] = useState(() => new SettingsWindowSession())
  const { info, pane, control, targetRevision } = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
    session.getSnapshot,
  )
  const controller = useAppSettings()
  const [targetFocus] = useState(() => new SettingsTargetFocus())
  const paneRenderers: Record<SettingsPane, () => ReactNode> = {
    general: () => <GeneralPane {...controller} />,
    cli: () => <CliSection showDebugSkill={info?.debugSkillSupported === true} />,
    agents: () => (
      <Pane
        title="Agents"
        description="The coding agents antiburn scans for sessions to report on."
      >
        <AgentsStepSettings titled manageConnections onOpenCli={() => session.setPane("cli")} />
      </Pane>
    ),
    sessions: () => (
      <Pane
        title="Sessions"
        description="Where antiburn looks for sessions, how far back it reads, and how long it keeps data."
      >
        <SessionsStepSettings sharedCloudSession={session.cloudFolders} />
      </Pane>
    ),
    checks: () => (
      <Pane
        title="Checks"
        description="antiburn checks each session for anti-patterns in the context window, caching, and unused tools or skills."
      >
        <ChecksStepSettings control={control} targetRevision={targetRevision} />
      </Pane>
    ),
    appearance: () => <AppearancePane {...controller} />,
    privacy: () => (
      <PrivacyPane {...controller} info={info} cloudSession={session.cloudFolders} />
    ),
    notifications: () => <NotificationsPane {...controller} />,
    usage: () => <UsagePane {...controller} />,
    about: () => <AboutPane {...controller} info={info} onOpenPane={session.setPane} />,
  }

  // Command-W closes the window when no application menu owns the shortcut.
  // Control-W provides the same fallback on Windows and Linux. The close
  // request uses the title-bar path, and the shell releases this renderer.
  // Esc must NOT close: dismiss-on-Escape is modal behavior and a settings
  // window is not a modal. Do not "fix" this by adding Escape.
  useGlobalKeydown(true, (event) => {
    if ((event.metaKey || event.ctrlKey) && !event.altKey && event.key.toLowerCase() === "w") {
      event.preventDefault()
      void closeCurrentWindow()
    }
  })

  // On macOS the native title bar is hidden (overlay style in
  // `src-tauri/src/settings.rs`), so the content column pushes down past the
  // drag strip: pt-10 (40px) starts content exactly at the strip's bottom
  // edge. Windows/Linux keep the native bar and the original padding.
  const contentPadding = isMacOS() ? "px-6 pb-5 pt-10" : "px-6 py-5"

  return (
    <div
      className="settings-window relative flex h-full min-h-0"
      data-compact-navigation={compact || undefined}
    >
      {isMacOS() && (
        // Custom title bar: the native one is hidden, so this transparent
        // strip is the window's drag handle. h-10 (40px) — taller than the
        // 28px overlay bar on purpose, a more forgiving grab target — and the
        // sidebar and content clearances both stop at its bottom edge, so
        // nothing interactive ever sits under it. No title text: the window
        // is already named by its sidebar. `data-tauri-drag-region` starts a
        // drag only when the mousedown lands on this element itself, so any
        // future child must be pointer-events-none; double-click no-ops
        // because the window is not resizable or maximizable.
        <div
          data-tauri-drag-region
          className="settings-titlebar absolute inset-x-0 top-0 z-10 h-10"
          aria-hidden="true"
        />
      )}
      <ResponsiveNavigation compact={compact} label="Settings navigation">
        {(closeNavigation) => (
          <SidebarNav
            items={PANES}
            value={pane}
            onChange={(next) => {
              if (isSettingsPane(next)) session.setPane(next)
            }}
            onActivate={closeNavigation}
            ariaLabel="Settings sections"
            // The overlay title bar hides the native bar: pt-7 plus the tablist's
            // own py-3 lands the first row at 40px — the bottom edge of the drag
            // strip — while the sidebar material still fills to the window's top
            // edge behind the traffic lights.
            className={`settings-sidebar ${isMacOS() ? "pt-7" : ""}`}
          />
        )}
      </ResponsiveNavigation>

      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <ScrollPane viewportClassName={`settings-content ${contentPadding}`}>
          {/* Keyed by pane so a section switch remounts the panel and plays
              the entrance once; the global reduced-motion clamp in
              styles/motion.css neutralizes it for readers who asked. The ref
              callback resets the shared scroll viewport when this node mounts
              — once per pane switch — in place of a layout effect keyed on
              `pane`. It reaches the viewport through the live DOM (`closest`)
              rather than a React ref: `ScrollPane` rebuilds its own viewport
              ref callback on every render, so a ref *object* can transiently
              read back `null` here (React attaches refs child-before-parent,
              and this node is the viewport's child) even though the viewport
              element itself — a plain DOM ancestor — is already in the tree by
              the time any ref for this commit runs. */}
          <div
            key={pane}
            ref={(node) =>
              node ? targetFocus.attach(node, pane, control, targetRevision) : undefined
            }
            role="tabpanel"
            id={`${pane}-panel`}
            aria-label={compact ? PANES.find((item) => item.id === pane)?.label : undefined}
            aria-labelledby={compact ? undefined : `${pane}-tab`}
            className={`${control ? "" : "animate-step-in "}mx-auto w-full max-w-[600px]`}
          >
            {pane === "privacy" &&
              control === "analytics" &&
              info &&
              !info.analyticsSupported && (
                <div
                  data-settings-control="analytics"
                  tabIndex={-1}
                  className="mb-4 rounded-control bg-surface-card p-4"
                >
                  <p role="status" className="type-body text-label-secondary">
                    Product analytics is unavailable in this build.
                  </p>
                </div>
              )}
            {paneRenderers[pane]()}
          </div>
        </ScrollPane>
      </div>
    </div>
  )
}
