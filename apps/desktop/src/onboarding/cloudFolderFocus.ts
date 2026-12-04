const destinationPicker = 'select:not(:disabled, [aria-disabled="true"]):has(option:enabled)'
const retryButton = 'button[data-folder-retry]:not(:disabled, [aria-disabled="true"])'

function folderFocusTarget(row: Element | null | undefined, fallback: HTMLElement | null) {
  if (!row?.isConnected) return fallback
  return (
    row.querySelector<HTMLElement>(destinationPicker) ??
    row.querySelector<HTMLElement>(retryButton) ??
    row.querySelector<HTMLElement>(
      'button[role="switch"]:not(:disabled, [aria-disabled="true"])',
    ) ??
    fallback
  )
}

/** Restore focus after a recheck removes the focused folder control. */
export function restoreFocusAfterFolderControlRemoval(trigger: HTMLElement | null) {
  if (!trigger) return
  return () => {
    const doc = trigger.ownerDocument
    if (doc.activeElement !== trigger) return
    const row = trigger.closest("[data-cloud-folder]")
    const list = row?.closest<HTMLElement>("[data-cloud-folder-rows]")
    if (!list) return
    queueMicrotask(() => {
      if (trigger.isConnected || !list.isConnected || doc.activeElement !== doc.body) return
      const fallback = list.querySelector<HTMLElement>(destinationPicker) ?? list
      const target = folderFocusTarget(row, fallback)
      target?.focus({ preventScroll: row?.contains(target) ?? false })
    })
  }
}

/** Restore a usable trigger, replacement control, or list only if the action removed focus. */
export async function changeFolderWithFocus(
  trigger: Element | null,
  foldersId: string,
  folderId: string | undefined,
  change: () => Promise<void>,
  fallbackControl?: string,
) {
  if (!trigger || document.activeElement !== trigger) return change()

  const originalRow = trigger.closest<HTMLElement>("[data-cloud-folder]")
  // Keep focus on the row or section while its retry button is absent.
  const waitingTarget = trigger.hasAttribute("data-folder-retry")
    ? (originalRow ?? document.getElementById(foldersId))
    : null
  waitingTarget?.focus({ preventScroll: true })
  let focusMoved = false
  const onFocus = (event: FocusEvent) => {
    if (event.target !== trigger && event.target !== document.body) focusMoved = true
  }
  const onBlur = () => {
    focusMoved = true
  }
  document.addEventListener("focusin", onFocus)
  window.addEventListener("blur", onBlur)
  try {
    await change()
    await new Promise<void>((resolve) => window.requestAnimationFrame(() => resolve()))
    if (
      focusMoved ||
      (document.activeElement !== document.body &&
        document.activeElement !== waitingTarget &&
        !(document.activeElement === trigger && trigger.matches(":disabled")))
    )
      return
    if (
      trigger instanceof HTMLElement &&
      trigger.isConnected &&
      !trigger.matches(':disabled, [aria-disabled="true"]')
    ) {
      trigger.focus()
      return
    }
    const folders = document.getElementById(foldersId)
    const row = originalRow?.isConnected
      ? originalRow
      : Array.from(folders?.querySelectorAll<HTMLElement>("[data-cloud-folder]") ?? []).find(
          (row) => row.dataset.cloudFolder === folderId,
        )
    const sectionControl = fallbackControl
      ? folders?.querySelector<HTMLElement>(fallbackControl)
      : !row && !folderId
        ? (folders?.querySelector<HTMLElement>(`[data-cloud-folder] ${destinationPicker}`) ??
          folders?.querySelector<HTMLElement>(retryButton))
        : null
    const target = folderFocusTarget(
      row,
      sectionControl ?? (waitingTarget?.isConnected ? waitingTarget : folders),
    )
    target?.focus()
  } finally {
    document.removeEventListener("focusin", onFocus)
    window.removeEventListener("blur", onBlur)
  }
}
