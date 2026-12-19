import * as TooltipPrimitive from "@radix-ui/react-tooltip"
import {
  cloneElement,
  createContext,
  isValidElement,
  useCallback,
  useContext,
  useRef,
  useState,
  type ReactElement,
  type ReactNode,
  type Ref,
  type RefCallback,
} from "react"

export interface TooltipProps {
  /** Tooltip body. Rich content is allowed — the surface sizes to it. */
  label: ReactNode
  /** The trigger. Must accept a ref and spread props (Radix uses `asChild`). */
  children: ReactNode
  side?: "top" | "right" | "bottom" | "left"
  sideOffset?: number
  contentClassName?: string
  /** Hover delay before opening, in milliseconds. */
  delayMs?: number
  /** Check whether the tooltip has information to reveal before it opens. */
  showWhen?: (() => boolean) | undefined
  /** Let a containing control dismiss itself when the tooltip receives Escape. */
  onEscapeKeyDown?: ((event: KeyboardEvent) => void) | undefined
  /** Keep a keyboard-focused tooltip open when its trigger scrolls into view. */
  keepOpenOnFocus?: boolean
  /**
   * Also toggle on click, not just hover and focus. For info affordances on
   * small or touch targets, where hover alone is undiscoverable.
   */
  interactive?: boolean
}

export interface SharedTooltipRegistration {
  label: ReactNode
  side: NonNullable<TooltipProps["side"]>
  delayMs: number
}

export interface SharedTooltipOwner {
  register: (node: HTMLElement, registration: SharedTooltipRegistration) => () => void
}

export const SharedTooltipOwnerContext = createContext<SharedTooltipOwner | null>(null)
export const TooltipPortalContext = createContext<HTMLElement | null>(null)

function setRef<T>(ref: Ref<T> | undefined, value: T | null): void | (() => void) {
  if (typeof ref === "function") return ref(value)
  if (ref) ref.current = value
}

function SharedTooltip({
  owner,
  label,
  children,
  side,
  delayMs,
}: Required<Pick<TooltipProps, "label" | "children" | "side" | "delayMs">> & {
  owner: SharedTooltipOwner
}) {
  const child = isValidElement(children)
    ? (children as ReactElement<{
        ref?: Ref<HTMLElement> | undefined
        "data-shared-tooltip-trigger"?: string | undefined
      }>)
    : null
  const childRef = child?.props.ref
  const assignTriggerRef = useCallback<RefCallback<HTMLElement>>(
    (node) => {
      const childCleanup = setRef(childRef, node)
      if (!node) return childCleanup
      const unregister = owner.register(node, { label, side, delayMs })
      return () => {
        unregister()
        if (childCleanup) childCleanup()
        else setRef(childRef, null)
      }
    },
    [childRef, delayMs, label, owner, side],
  )

  if (!child) throw new Error("Tooltip requires one element child")
  return cloneElement(child, { ref: assignTriggerRef, "data-shared-tooltip-trigger": "" })
}

function StandaloneTooltip({
  label,
  children,
  side,
  sideOffset,
  contentClassName,
  delayMs,
  interactive,
  showWhen,
  onEscapeKeyDown,
  keepOpenOnFocus,
}: Required<
  Pick<
    TooltipProps,
    | "label"
    | "children"
    | "side"
    | "delayMs"
    | "sideOffset"
    | "contentClassName"
    | "interactive"
    | "keepOpenOnFocus"
  >
> &
  Pick<TooltipProps, "showWhen" | "onEscapeKeyDown">) {
  const [open, setOpen] = useState(false)
  const keyboardFocus = useRef(false)
  const portalContainer = useContext(TooltipPortalContext)

  const rootProps =
    interactive || showWhen || keepOpenOnFocus
      ? {
          open: open && label != null,
          onOpenChange: (next: boolean) =>
            setOpen((next || keyboardFocus.current) && (showWhen?.() ?? true)),
        }
      : {}

  const triggerProps = interactive
    ? {
        onClick: () => setOpen((o) => !o && (showWhen?.() ?? true)),
        onPointerDown: (event: React.PointerEvent) => event.preventDefault(),
      }
    : {}

  return (
    <TooltipPrimitive.Provider delayDuration={delayMs}>
      <TooltipPrimitive.Root {...rootProps}>
        <TooltipPrimitive.Trigger
          asChild
          {...triggerProps}
          onFocus={
            keepOpenOnFocus
              ? (event) => {
                  keyboardFocus.current = event.currentTarget.matches(":focus-visible")
                }
              : undefined
          }
          onBlur={
            keepOpenOnFocus
              ? () => {
                  keyboardFocus.current = false
                }
              : undefined
          }
        >
          {children}
        </TooltipPrimitive.Trigger>
        <TooltipPrimitive.Portal container={portalContainer ?? undefined}>
          <TooltipPrimitive.Content
            side={side}
            sideOffset={sideOffset}
            collisionPadding={8}
            collisionBoundary={portalContainer ?? undefined}
            className={`ui-tooltip max-w-[220px] whitespace-normal ${contentClassName}`}
            onEscapeKeyDown={
              keepOpenOnFocus
                ? (event) => {
                    onEscapeKeyDown?.(event)
                    if (!event.defaultPrevented) keyboardFocus.current = false
                  }
                : onEscapeKeyDown
            }
          >
            {label}
          </TooltipPrimitive.Content>
        </TooltipPrimitive.Portal>
      </TooltipPrimitive.Root>
    </TooltipPrimitive.Provider>
  )
}

/**
 * A tooltip on the platform surface style (`.ui-tooltip`).
 *
 * Radix handles positioning and dismissal. The click toggle suppresses
 * pointer-down dismissal. With keyboard focus retention, blur and Escape
 * still dismiss the tooltip.
 */
export function Tooltip({
  label,
  children,
  side = "top",
  sideOffset = 4,
  contentClassName = "",
  delayMs = 600,
  interactive = false,
  showWhen,
  onEscapeKeyDown,
  keepOpenOnFocus = false,
}: TooltipProps) {
  const owner = useContext(SharedTooltipOwnerContext)
  if (
    owner &&
    sideOffset === 4 &&
    !contentClassName &&
    !interactive &&
    !showWhen &&
    !onEscapeKeyDown &&
    !keepOpenOnFocus
  ) {
    return (
      <SharedTooltip owner={owner} label={label} side={side} delayMs={delayMs}>
        {children}
      </SharedTooltip>
    )
  }

  return (
    <StandaloneTooltip
      label={label}
      side={side}
      sideOffset={sideOffset}
      contentClassName={contentClassName}
      delayMs={delayMs}
      interactive={interactive}
      showWhen={showWhen}
      onEscapeKeyDown={onEscapeKeyDown}
      keepOpenOnFocus={keepOpenOnFocus}
    >
      {children}
    </StandaloneTooltip>
  )
}
