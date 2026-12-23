import { SettingsRow, SettingsToggleRow } from "./SettingsSearchRows"
import { Check, ChevronDown } from "lucide-react"
import { useId, useState } from "react"

import { Card } from "../../components/ui/Card"
import { Pane } from "../../components/ui/Pane"
import { PushButton } from "../../components/ui/PushButton"
import { RangeSlider } from "../../components/ui/RangeSlider"
import { Row } from "../../components/ui/Row"
import { SectionGroup } from "../../components/ui/SectionGroup"
import { SegmentedControl } from "../../components/ui/SegmentedControl"
import { cn } from "../../lib/cn"
import {
  postSampleNotification,
  postTestNotification,
  type Milestones,
  type NudgePlacement,
  type SampleNotificationKind,
} from "../../lib/ipc"
import { detectPlatform, isMacOS } from "../../lib/platform"
import { settingsControlLabel } from "../../lib/settingsSearchTargets"
import type { AppSettingsController } from "./useAppSettings"

/**
 * Notifications.
 *
 * The pane lists every kind rather than describing a category: a reader
 * deciding whether to allow notifications is entitled to know precisely what
 * they are agreeing to be interrupted by. The shell is the only thing that
 * posts one (`src-tauri/src/notifications.rs`) and enforces the same gates
 * this pane presents.
 *
 * Delivery is antiburn's own notification window, so its presentation —
 * placement and how long it stays — is decided here rather
 * than in the system settings. The test button exists because of that: the
 * system no longer previews these, so the pane must.
 *
 * The master switch describes automatic update notifications because they
 * have no separate control. Milestone notifications also need live readings,
 * so the pane links to Usage while plan limits are off.
 */

export type NotificationsPaneProps = AppSettingsController & {
  /** Open the plan limits switch in the Usage pane. */
  onOpenPlanLimits: () => void
}

const PLACEMENTS: readonly { value: NudgePlacement; label: string }[] = [
  { value: "menuBar", label: "Menu bar" },
  { value: "topRight", label: "Top right" },
]

/** Every kind the shell can post, for the debug-only sample row. */
const SAMPLE_KINDS: readonly { value: SampleNotificationKind; label: string }[] = [
  { value: "updateAvailable", label: "Update" },
  { value: "usageMilestone", label: "Milestone" },
  { value: "test", label: "Test" },
]

const MILESTONE_OPTIONS = Array.from({ length: 20 }, (_, index) => (index + 1) * 5)

function MilestoneSelector({
  value,
  onChange,
  ariaLabel,
  disabled = false,
}: {
  value: Milestones
  onChange: (next: Milestones) => void
  ariaLabel: string
  disabled?: boolean
}) {
  const selected = new Set(value)
  const toggle = (threshold: number) => {
    const next = selected.has(threshold)
      ? value.filter((item) => item !== threshold)
      : [...value, threshold].sort((left, right) => left - right)
    onChange(next)
  }

  return (
    <div role="group" aria-label={ariaLabel} className="mt-2">
      <div className="mb-2 flex items-center gap-2">
        <PushButton
          onClick={() => onChange([...MILESTONE_OPTIONS])}
          disabled={disabled || value.length === MILESTONE_OPTIONS.length}
        >
          Select all
        </PushButton>
        <PushButton onClick={() => onChange([])} disabled={disabled || value.length === 0}>
          Clear all
        </PushButton>
      </div>
      <div className="grid grid-flow-col grid-rows-4 gap-1">
        {MILESTONE_OPTIONS.map((threshold) => {
          const checked = selected.has(threshold)
          return (
            <button
              key={threshold}
              type="button"
              role="checkbox"
              aria-checked={checked}
              disabled={disabled}
              onClick={() => toggle(threshold)}
              className={cn(
                "flex items-center gap-1.5 rounded-control px-1 py-1 transition-colors duration-[var(--duration-fast)] ease-out hover:bg-surface-hover disabled:opacity-50",
                checked ? "text-label" : "text-label-secondary",
              )}
            >
              <span
                aria-hidden="true"
                className={cn(
                  "flex size-3.5 shrink-0 items-center justify-center rounded-small border transition-colors duration-[var(--duration-fast)]",
                  checked
                    ? "border-accent-fill bg-accent-fill text-white"
                    : "border-separator bg-input-fill",
                )}
              >
                {checked && <Check size={12} strokeWidth={3} />}
              </span>
              <span className="type-footnote tabular-nums">{threshold}%</span>
            </button>
          )
        })}
      </div>
    </div>
  )
}

/** Summarize the selected thresholds in the order that the store keeps them. */
function milestoneSummary(value: Milestones): string {
  if (value.length === 0) return "None"
  if (value.length === MILESTONE_OPTIONS.length) return "All"
  return `${value.join(", ")}%`
}

/** One line for a limit window. It expands to every threshold. */
function MilestoneRow({
  searchId,
  value,
  onChange,
  ariaLabel,
  disabled,
}: {
  searchId: "shortMilestones" | "weeklyMilestones"
  value: Milestones
  onChange: (next: Milestones) => void
  ariaLabel: string
  disabled: boolean
}) {
  const [open, setOpen] = useState(false)
  const bodyId = useId()
  return (
    <div
      data-settings-control={searchId}
      tabIndex={-1}
      className={cn(disabled && "opacity-50")}
    >
      <button
        type="button"
        aria-expanded={open}
        aria-controls={open ? bodyId : undefined}
        onClick={() => setOpen(!open)}
        className="flex min-h-[44px] w-full items-center gap-3 px-4 text-left transition-colors duration-[var(--duration-fast)] ease-out hover:bg-surface-hover"
      >
        <span className="shrink-0 type-body text-label">
          {settingsControlLabel(searchId, detectPlatform())}
        </span>
        <span className="min-w-0 flex-1 truncate text-right type-body tabular-nums text-label-secondary">
          {milestoneSummary(value)}
        </span>
        <ChevronDown
          size={14}
          aria-hidden="true"
          className={cn(
            "shrink-0 text-label-secondary transition-transform duration-[var(--duration-fast)] ease-out",
            open && "rotate-180",
          )}
        />
      </button>
      {open && (
        <div id={bodyId} className="px-4 pb-3">
          <MilestoneSelector
            value={value}
            onChange={onChange}
            ariaLabel={ariaLabel}
            disabled={disabled}
          />
        </div>
      )}
    </div>
  )
}

export function NotificationsPane({
  settings,
  update,
  onOpenPlanLimits,
}: NotificationsPaneProps) {
  const on = settings.notificationsEnabled
  const planLimitsOn = settings.liveUsageEnabled && settings.liveUsageStarted
  const macOS = isMacOS()

  return (
    <Pane title="Notifications">
      <Card>
        <SettingsToggleRow
          searchId="notifications"
          description="Get notifications before automatic updates and when usage reaches a milestone."
          checked={on}
          onChange={(next) => void update({ notificationsEnabled: next })}
        />
        <SettingsToggleRow
          searchId="doNotDisturb"
          description={macOS ? "macOS asks once for Focus access." : undefined}
          checked={settings.nudgesRespectDnd}
          onChange={(next) => void update({ nudgesRespectDnd: next })}
          dimmed={!on}
          disabled={!on}
        />
        <SettingsRow
          searchId="autoDismiss"
          description="Hovering pauses the timer."
          trailing={
            <span className="type-body tabular-nums text-label-secondary">
              {settings.nudgeAutoDismissSecs}s
            </span>
          }
        >
          <RangeSlider
            className="mt-2 w-full"
            value={settings.nudgeAutoDismissSecs}
            min={3}
            max={30}
            ariaLabel="Seconds before a notification dismisses itself"
            ariaValueText={`${settings.nudgeAutoDismissSecs} seconds`}
            onChange={(secs) => void update({ nudgeAutoDismissSecs: secs })}
          />
        </SettingsRow>
        <SettingsRow
          searchId="testNotification"
          // Deliberately never dimmed: the test bypasses the master switch,
          // so a reader can see what they would be allowing before they
          // allow it.
          trailing={
            <PushButton onClick={() => void postTestNotification()}>Show test</PushButton>
          }
        />
        {import.meta.env.DEV && (
          <Row
            label="Sample notifications"
            description="Debug builds only. Each button posts one kind with fixed figures, skipping every gate, so the copy can be checked on the real card."
          >
            <div className="mt-2 flex flex-wrap gap-2">
              {SAMPLE_KINDS.map(({ value, label }) => (
                <PushButton key={value} onClick={() => void postSampleNotification(value)}>
                  {label}
                </PushButton>
              ))}
            </div>
          </Row>
        )}
        {macOS && (
          <SettingsRow
            searchId="notificationPosition"
            trailing={
              <SegmentedControl
                options={PLACEMENTS}
                value={settings.nudgePlacement}
                onChange={(next) => void update({ nudgePlacement: next })}
                ariaLabel="Notification position"
              />
            }
          />
        )}
      </Card>

      <SectionGroup title="Usage limits">
        <Card>
          {!planLimitsOn && (
            <Row
              label="Milestone alerts need plan limits, which are off."
              trailing={<PushButton onClick={onOpenPlanLimits}>Open Usage</PushButton>}
            />
          )}
          <MilestoneRow
            searchId="shortMilestones"
            value={settings.milestones5h}
            onChange={(next) => void update({ milestones5h: next })}
            ariaLabel="Five-hour milestone thresholds"
            disabled={!on}
          />
          <MilestoneRow
            searchId="weeklyMilestones"
            value={settings.milestonesWeekly}
            onChange={(next) => void update({ milestonesWeekly: next })}
            ariaLabel="Weekly milestone thresholds"
            disabled={!on}
          />
        </Card>
      </SectionGroup>
    </Pane>
  )
}
