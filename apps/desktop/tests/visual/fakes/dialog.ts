export async function confirm(message: string): Promise<boolean> {
  window.__ANTIBURN_VISUAL_CONFIRMATIONS__ ??= []
  window.__ANTIBURN_VISUAL_CONFIRMATIONS__.push(message)
  return new URLSearchParams(window.location.search).get("confirm") === "accept"
}

declare global {
  interface Window {
    __ANTIBURN_VISUAL_CONFIRMATIONS__?: string[]
    __ANTIBURN_VISUAL_FOLDER_PICK__?: string | null
    __ANTIBURN_VISUAL_FOLDER_PICK_REQUESTS__?: Array<{
      directory?: boolean
      multiple?: boolean
    }>
  }
}

export async function open(
  options: { directory?: boolean; multiple?: boolean } = {},
): Promise<string | null> {
  const params = new URLSearchParams(window.location.search)
  if (params.get("surface") === "folder-sync") {
    window.__ANTIBURN_VISUAL_FOLDER_PICK_REQUESTS__ ??= []
    window.__ANTIBURN_VISUAL_FOLDER_PICK_REQUESTS__.push(options)
    const picked = window.__ANTIBURN_VISUAL_FOLDER_PICK__ ?? null
    delete window.__ANTIBURN_VISUAL_FOLDER_PICK__
    return picked
  }
  return params.has("folderStability") ? "/Users/fixture/new-folder" : null
}

export async function save(): Promise<string | null> {
  return null
}
