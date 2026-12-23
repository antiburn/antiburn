import type { HTMLAttributes, ReactNode } from "react"

import { cn } from "../../lib/cn"

/** A single row inside a `Card`: label on the left, an optional trailing
 *  control on the right, and a full-width description underneath.
 *
 *  The label is `type-body` (13px/400), not the semibold `type-headline`: a card
 *  is a run of peer rows, so the label separates from its description by size
 *  and contrast (13px full-contrast over 11px secondary) the way a native
 *  settings pane does, instead of every row shouting its own heading.
 *
 *  A row that has only a label and a control is shorter than a row that also has
 *  a description or children. */
export function Row({
  label,
  description,
  descriptionId,
  trailing,
  dimmed,
  children,
  className,
  ...rootProps
}: {
  label: ReactNode
  // `| undefined` on the forwarded props is deliberate: under
  // `exactOptionalPropertyTypes` a wrapper such as `ToggleRow` cannot pass its
  // own optional value through unless the target accepts an explicit undefined.
  description?: string | undefined
  /** Bind the description to the trailing control when it explains that control. */
  descriptionId?: string | undefined
  trailing?: ReactNode
  dimmed?: boolean | undefined
  /** Extra full-width content rendered below the description, e.g. a slider track. */
  children?: ReactNode
} & Omit<HTMLAttributes<HTMLDivElement>, "title" | "onChange" | "children">) {
  return (
    <div
      {...rootProps}
      className={cn(
        "ui-settings-row grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 px-4",
        description || children ? "min-h-[58px] py-3" : "min-h-[44px] py-1.5",
        dimmed && "opacity-50",
        className,
      )}
    >
      <p className="type-body min-w-0 text-pretty text-label">{label}</p>
      <div className="ui-settings-row-control min-w-0">{trailing}</div>
      {description && (
        <p
          id={descriptionId}
          className="type-footnote col-span-2 mt-0.5 w-full text-pretty text-label-secondary"
        >
          {description}
        </p>
      )}
      {children && <div className="col-span-2 w-full">{children}</div>}
    </div>
  )
}
