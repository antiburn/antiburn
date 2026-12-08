import { useId, useRef, useState } from "react"
import { CloudFolderSyncStep } from "./CloudFolderSyncStep"
import { createFolderSyncFixture, type FolderSyncScenario } from "./folderSyncFixtures"
import type { AccessOutcome, Folder, ReadyFolder } from "./folderSyncDraft"
import { pickFolderSyncDirectory } from "./folderSyncPicker"

type PreviewScreen = "folders" | "identity" | "local" | { readyCount: number }
type AccessPrompt = { folder: Folder; resolve: (outcome: AccessOutcome) => void }

/** Mount the folder step with local inputs and simulated actions. */
export function CloudFolderSyncPreview({
  scenario = "empty",
}: {
  scenario?: FolderSyncScenario
}) {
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
  const id = useId()
  const dialog = useRef<HTMLDialogElement | null>(null)

  function close(outcome: AccessOutcome) {
    if (!dialog.current?.open) return
    dialog.current.close()
    onClose()
    prompt.resolve(outcome)
  }

  return (
    <dialog
      ref={(element) => {
        dialog.current = element
        if (element && !element.open) {
          element.showModal()
          element.querySelector<HTMLButtonElement>("[data-preview-cancel]")?.focus()
        }
      }}
      aria-labelledby={id}
      aria-describedby={`${id}-description`}
      onCancel={(event) => {
        event.preventDefault()
        close("denied")
      }}
      onKeyDown={(event) => {
        if (event.key !== "Tab") return
        const buttons =
          event.currentTarget.querySelectorAll<HTMLButtonElement>("button:enabled")
        const first = buttons[0]
        const last = buttons[buttons.length - 1]
        if (document.activeElement === (event.shiftKey ? first : last)) {
          event.preventDefault()
          const target = event.shiftKey ? last : first
          target?.focus()
        }
      }}
      className="m-auto max-h-[calc(100%_-_2rem)] w-[min(438px,calc(100%_-_2rem))] overflow-auto rounded-popover border border-onboarding-edge bg-onboarding-paper p-4 text-onboarding-ink shadow-popover backdrop:bg-modal-scrim"
    >
      <h2 className="type-title-3 mb-3" id={id}>
        Allow access to {prompt.folder.name}?
      </h2>
      <p className="type-body text-onboarding-muted" id={`${id}-description`}>
        Antiburn needs access to {prompt.folder.displayPath} to sync sessions from this folder.
      </p>
      <div className="onboarding-footer mt-3 justify-end p-0!">
        <button
          type="button"
          className="onboarding-secondary"
          data-preview-cancel
          onClick={() => close("denied")}
        >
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
    </dialog>
  )
}
