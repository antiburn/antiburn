import type { CloudOngoingPort, CloudProjectCursor } from "../../../src/lib/cloud"

export type FolderPage = Awaited<ReturnType<CloudOngoingPort["groups"]>>

/** Hold synthetic IPC until the browser test supplies the next page. */
export function holdFolderPage(cursor: CloudProjectCursor | null): Promise<FolderPage> {
  const data = document.body.dataset
  data.folderReadCalls = String(Number(data.folderReadCalls ?? 0) + 1)
  data.folderCursor = cursor?.cwd ?? "first"
  if (data.folderReadsFail) return Promise.reject(new Error("Synthetic folder check failure"))
  return new Promise((resolve, reject) => {
    window.addEventListener(
      "fixture:folder-page",
      (event) => {
        const page = (event as CustomEvent<FolderPage | null>).detail
        if (page) resolve(page)
        else reject(new Error("Synthetic folder check failure"))
      },
      { once: true },
    )
  })
}
