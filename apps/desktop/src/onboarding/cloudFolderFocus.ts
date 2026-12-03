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
  const folders = document.getElementById(foldersId)
  // Keep focus on the row or section while its retry button is absent.
  const waitingTarget = trigger.hasAttribute("data-folder-retry")
    ? (originalRow ?? folders)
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
    const row = originalRow?.isConnected
      ? originalRow
      : Array.from(folders?.querySelectorAll<HTMLElement>("[data-cloud-folder]") ?? []).find(
          (row) => row.dataset.cloudFolder === folderId,
        )
    const control = row?.querySelector<HTMLElement>(
      'select:not(:disabled), button[data-folder-retry], button[role="switch"]:not(:disabled)',
    )
    const target =
      control ??
      (fallbackControl ? folders?.querySelector<HTMLElement>(fallbackControl) : null) ??
      (waitingTarget?.isConnected ? waitingTarget : folders)
    target?.focus()
  } finally {
    document.removeEventListener("focusin", onFocus)
    window.removeEventListener("blur", onBlur)
  }
}
