import { Info } from "lucide-react"
import { useId, type HTMLAttributes, type ReactNode } from "react"

import { Tooltip } from "../presentation/Tooltip"
import { Row } from "./Row"
import { ToggleSwitch } from "./ToggleSwitch"

/** A `Row` whose trailing control is a switch. The row label doubles as the
 *  switch's accessible name, so a caller never has to repeat it.
 *
 *  Use `info` for an explanation that the reader does not need before each use.
 *  It opens from an info button and stays the switch's accessible description.
 *  The description copy is hidden so that a screen reader does not read it again
 *  as part of the row label.
 *  Keep data, cost, and consequence text in `description`. */
export function ToggleRow({
  label,
  description,
  info,
  checked,
  onChange,
  dimmed,
  disabled,
  disabledTooltip,
  ...rootProps
}: {
  label: string
  description?: string | undefined
  info?: string | undefined
  checked: boolean
  onChange: (next: boolean) => void
  dimmed?: boolean
  disabled?: boolean
  disabledTooltip?: ReactNode
  children?: ReactNode
} & Omit<HTMLAttributes<HTMLDivElement>, "title" | "onChange" | "children">) {
  const id = useId()
  const infoId = useId()
  const descriptionId = description ? id : undefined
  const describedBy =
    [descriptionId, info ? infoId : undefined].filter(Boolean).join(" ") || undefined
  const toggle = (
    <ToggleSwitch
      checked={checked}
      onCheckedChange={onChange}
      aria-label={label}
      aria-describedby={describedBy}
      disabled={disabled}
    />
  )

  return (
    <Row
      label={
        info ? (
          <span className="inline-flex items-center gap-1.5">
            {label}
            <Tooltip label={info} side="right" delayMs={150} interactive>
              <button
                type="button"
                data-row-info=""
                aria-label={`About ${label}`}
                className="relative shrink-0 rounded-control text-label-tertiary transition-colors duration-[var(--duration-fast)] ease-out after:absolute after:-inset-[14px] hover:text-label-secondary"
              >
                <Info size={12} aria-hidden="true" />
              </button>
            </Tooltip>
            <span id={infoId} hidden>
              {info}
            </span>
          </span>
        ) : (
          label
        )
      }
      description={description}
      descriptionId={descriptionId}
      dimmed={dimmed}
      {...rootProps}
      trailing={
        disabled && disabledTooltip ? (
          <Tooltip label={disabledTooltip} side="top" delayMs={400}>
            <span
              aria-checked={checked}
              aria-disabled="true"
              aria-describedby={describedBy}
              aria-label={label}
              className="inline-flex min-h-10 min-w-10 items-center justify-center rounded-control"
              data-disabled-tooltip-trigger=""
              role="switch"
              tabIndex={0}
            >
              <span aria-hidden="true" className="pointer-events-none inline-flex">
                {toggle}
              </span>
            </span>
          </Tooltip>
        ) : (
          toggle
        )
      }
    />
  )
}
