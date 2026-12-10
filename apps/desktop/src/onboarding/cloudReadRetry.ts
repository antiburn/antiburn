const retryDelays = [150, 400]

/** Map only closed desktop errors. Never show raw command errors. */
export function cloudReadScopeMessage(error: unknown) {
  const message = error instanceof Error ? error.message : error
  switch (message) {
    case "Cloud workspace sign-in required.":
      return "Sign in again to check Cloud workspaces."
    case "Cloud workspace access denied.":
      return "You do not have access to the selected Cloud workspace."
    case "The signed-in workspace is not available for selection.":
      return "The selected Cloud workspace is no longer available."
    case "Cloud account changed.":
      return "Cloud access changed. Check your sign-in or workspace access."
  }
}

/** Retry incomplete reads. A caller can stop retries without cancelling a read already sent. */
export async function retryCloudRead<T>(
  read: () => Promise<T>,
  signal: AbortSignal,
  incomplete: (value: T) => boolean,
): Promise<T> {
  for (let attempt = 0; ; attempt++) {
    signal.throwIfAborted()
    const value = await read()
    const delay = retryDelays[attempt]
    if (delay === undefined || !incomplete(value)) return value
    await waitForReadRetry(delay, signal)
  }
}

/** Release the timer immediately when the pane exits. */
function waitForReadRetry(delay: number, signal: AbortSignal) {
  return new Promise<void>((resolve) => {
    const finish = () => {
      clearTimeout(timer)
      signal.removeEventListener("abort", finish)
      resolve()
    }
    const timer = setTimeout(finish, delay)
    signal.addEventListener("abort", finish, { once: true })
    if (signal.aborted) finish()
  })
}
