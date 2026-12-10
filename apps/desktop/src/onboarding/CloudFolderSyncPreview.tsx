import { useState } from "react"
import { CloudFolderSyncStep, FolderSyncConfirmation } from "./CloudFolderSyncStep"
import {
  createFolderSyncFixture,
  folderSyncScenarios,
  type FolderSyncScenario,
} from "./folderSyncFixtures"
import type { AccessOutcome, Folder, ReadyFolder } from "./folderSyncDraft"
import { pickFolderSyncDirectory } from "./folderSyncPicker"

type PreviewScreen = "folders" | "identity" | "local" | { readyCount: number }
type AccessPrompt = { folder: Folder; resolve: (outcome: AccessOutcome) => void }

/** Mount the named preview, or an empty draft when the name is absent or unknown. */
export function CloudFolderSyncPreview({ scenario: requested }: { scenario?: string | null }) {
  const scenario = folderSyncScenarios.find((name) => name === requested) ?? "empty"
  return <FolderSyncPreviewSession key={scenario} scenario={scenario} />
}

function FolderSyncPreviewSession({ scenario }: { scenario: FolderSyncScenario }) {
  const [fixture] = useState(() => createFolderSyncFixture(scenario))
  const [screen, setScreen] = useState<PreviewScreen>("folders")
  const [prompt, setPrompt] = useState<AccessPrompt | null>(null)
  const inFolders = screen === "folders"

  return (
    <div className="relative h-full">
      <div className="h-full" hidden={!inFolders} inert={!inFolders}>
        <CloudFolderSyncStep
          inputs={fixture.inputs}
          seed={fixture.seed}
          active={inFolders}
          actions={{
            pickFolder: pickFolderSyncDirectory,
            requestAccess: (folderId) => {
              const folder = fixture.inputs.folders.find((entry) => entry.id === folderId)
              return folder
                ? new Promise((resolve) => setPrompt({ folder, resolve }))
                : "denied"
            },
            startSync: (ready: readonly ReadyFolder[]) =>
              setScreen({ readyCount: ready.length }),
            onBack: () => setScreen("identity"),
            onContinueLocally: () => setScreen("local"),
          }}
        />
      </div>
      {screen !== "folders" && (
        <PreviewOutcome screen={screen} onReturn={() => setScreen("folders")} />
      )}
      {prompt && <PreviewAccessDialog prompt={prompt} onClose={() => setPrompt(null)} />}
    </div>
  )
}

function focusReturnAction(button: HTMLButtonElement | null) {
  button?.focus()
}

function PreviewOutcome({
  screen,
  onReturn,
}: {
  screen: Exclude<PreviewScreen, "folders">
  onReturn: () => void
}) {
  const heading =
    screen === "identity"
      ? "Signed in to Antiburn"
      : screen === "local"
        ? "Continue using Antiburn locally"
        : "Folder choices confirmed"
  const description =
    screen === "identity"
      ? "Personal and Studio Team are available."
      : screen === "local"
        ? "Folder sync can be set up later."
        : screen.readyCount === 1
          ? "1 folder is ready to sync."
          : `${screen.readyCount} folders are ready to sync.`
  return (
    <main className="grid h-full place-content-center justify-items-center gap-3 bg-onboarding-paper px-10 text-center text-onboarding-ink">
      <div className="onboarding-drag-region" data-tauri-drag-region />
      <h1 className="type-cloud-folder-title">{heading}</h1>
      <p className="type-body text-onboarding-muted">{description}</p>
      <div className="onboarding-footer p-0!">
        <button
          ref={focusReturnAction}
          type="button"
          className="onboarding-primary"
          onClick={onReturn}
        >
          {screen === "identity" ? "Continue to folders" : "Back to folders"}
        </button>
      </div>
    </main>
  )
}

function PreviewAccessDialog({
  prompt,
  onClose,
}: {
  prompt: AccessPrompt
  onClose: () => void
}) {
  function close(outcome: AccessOutcome) {
    onClose()
    prompt.resolve(outcome)
  }

  return (
    <FolderSyncConfirmation
      title={`Allow access to ${prompt.folder.name}?`}
      description={`Antiburn needs access to ${prompt.folder.displayPath} to sync sessions from this folder.`}
      onCancel={() => close("denied")}
    >
      <div className="folder-sync-dialog-actions">
        <button type="button" data-dialog-cancel onClick={() => close("denied")}>
          Don’t Allow
        </button>
        <button
          type="button"
          className="onboarding-primary min-w-0!"
          onClick={() => close("granted")}
        >
          Allow
        </button>
      </div>
    </FolderSyncConfirmation>
  )
}
