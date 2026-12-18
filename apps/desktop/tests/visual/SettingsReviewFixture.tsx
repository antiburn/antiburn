import { ScrollPane } from "../../src/components/ui/ScrollPane"
import { CloudFolderSyncStep } from "../../src/onboarding/CloudFolderSyncStep"
import { createFolderSyncFixture } from "../../src/onboarding/folderSyncFixtures"

/** Exercise the desktop editor with a long list and mixed existing destinations. */
export function SettingsReviewFixture() {
  const { inputs, seed } = createFolderSyncFixture("overlap-mixed")
  const folders = [
    ...inputs.folders,
    ...Array.from({ length: 38 }, (_, index) => ({
      id: `repo-${index}`,
      parentId: "projects",
      name: `client-project-${index}`,
      displayPath: `~/Work/Projects/client-project-${index}`,
      kind: "repository" as const,
      access: "ready" as const,
    })),
  ]
  return (
    <ScrollPane className="h-screen" viewportClassName="settings-content">
      <CloudFolderSyncStep
        settings
        uploadPaused={false}
        inputs={{ ...inputs, folders, suggestionIds: ["sandbox", "studio", "projects"] }}
        seed={seed}
        confirmation={{
          revision: "0:initial",
          needsApprovalIds: [],
          available: true,
          save: async (selection) => ({
            revision: "1:saved",
            saved: { ...selection, reviewedIds: selection.reviewedIds ?? [] },
          }),
        }}
        actions={{
          pickFolder: () => ({ kind: "cancelled" }),
          requestAccess: () => "denied",
          onBack: () => {},
        }}
      />
      <div className="h-screen" aria-hidden="true" />
    </ScrollPane>
  )
}
