import { SettingsRow } from "./SettingsSearchRows"
import { lazy, Suspense, useState } from "react"

import { Card } from "../../components/ui/Card"
import { Pane } from "../../components/ui/Pane"
import { SectionGroup } from "../../components/ui/SectionGroup"
import type { AppInfo } from "../../lib/ipc"
import { detectPlatform, type Platform } from "../../lib/platform"
import { PushButton } from "../../components/ui/PushButton"
import type { AboutDocumentId } from "./AboutDocumentView"
import { UpdatesSection } from "./UpdatesSection"
import type { AppSettingsController } from "./useAppSettings"

const AboutDocumentView = lazy(() =>
  import("./AboutDocumentView").then(({ AboutDocumentView }) => ({
    default: AboutDocumentView,
  })),
)

/** Display names for the masthead; `detectPlatform` reports lowercase ids. */
const PLATFORM_LABELS: Record<Platform, string> = {
  macos: "macOS",
  windows: "Windows",
  linux: "Linux",
  unknown: "Unknown",
}

/**
 * About: what this build is, how it updates, and what it is licensed under.
 *
 * Each legal row has an `Open` button that pushes an `AboutDocumentView` over
 * this pane.
 */
export interface AboutPaneProps extends AppSettingsController {
  info: AppInfo | null
}

/** Ids of the `Open` buttons, so focus can return to the one that was pressed
 *  once its document closes — by then React has unmounted the original node. */
const OPEN_BUTTON_ID: Record<AboutDocumentId, string> = {
  licence: "about-open-licence",
  notices: "about-open-notices",
  attributions: "about-open-attributions",
}

export function AboutPane({ settings, update, loaded, info }: AboutPaneProps) {
  const [openDocument, setOpenDocument] = useState<AboutDocumentId | null>(null)
  // Which row to hand focus back to, once its document closes and this pane
  // remounts the button that opened it. `autoFocus` on that button (below)
  // acts the moment the node is created, so there is no separate step needed
  // to move focus there — unlike a ref an effect would have to read.
  const [returnFocusTo, setReturnFocusTo] = useState<AboutDocumentId | null>(null)

  if (openDocument) {
    return (
      <Suspense
        fallback={
          <p role="status" className="type-body text-label-secondary">
            Loading document…
          </p>
        }
      >
        <AboutDocumentView
          id={openDocument}
          onBack={() => {
            setReturnFocusTo(openDocument)
            setOpenDocument(null)
          }}
        />
      </Suspense>
    )
  }

  return (
    <Pane title="About">
      {/* The app identity sits directly on the window surface rather than in a
          Card: it is a masthead, not a group of settings rows, and card chrome
          would read as an empty container around it. */}
      <div className="flex flex-col items-center gap-3 py-2 text-center">
        <div>
          <p className="type-title-1 text-label">antiburn</p>
          <p className="type-callout text-label-secondary">
            Local-first visibility into your AI coding-agent sessions.
          </p>
        </div>
        <div>
          <p className="type-body tabular-nums text-label">Version {info?.appVersion ?? "—"}</p>
          <p className="type-footnote text-label-secondary">
            {PLATFORM_LABELS[detectPlatform()]}
            {info?.arch ? ` · ${info.arch}` : ""}
          </p>
          <p className="type-footnote tabular-nums text-label-secondary">
            <span data-settings-control="pricingCatalog" tabIndex={-1}>
              models.dev pricing {info?.pricingCatalogVersion ?? "—"}
            </span>
            {" · "}
            <span data-settings-control="localDatabase" tabIndex={-1}>
              Database v{info?.schemaVersion ?? "—"}
            </span>
          </p>
        </div>
      </div>

      <UpdatesSection settings={settings} update={update} loaded={loaded} info={info} />

      {/* Each `Open` has its own accessible name, because a list of buttons
          with one name is hard to navigate with a screen reader. */}
      <SectionGroup title="Legal">
        <Card>
          <SettingsRow
            searchId="license"
            trailing={
              <div className="flex items-center gap-2">
                <span className="type-body tabular-nums text-label-secondary">MIT</span>
                <PushButton
                  id={OPEN_BUTTON_ID.licence}
                  ariaLabel="Open licence text"
                  onClick={() => setOpenDocument("licence")}
                  autoFocus={returnFocusTo === "licence"}
                >
                  Open
                </PushButton>
              </div>
            }
          />
          <SettingsRow
            searchId="legalNotices"
            trailing={
              <PushButton
                id={OPEN_BUTTON_ID.notices}
                ariaLabel="Open legal notices"
                onClick={() => setOpenDocument("notices")}
                autoFocus={returnFocusTo === "notices"}
              >
                Open
              </PushButton>
            }
          />
          <SettingsRow
            searchId="thirdParty"
            trailing={
              <PushButton
                id={OPEN_BUTTON_ID.attributions}
                ariaLabel="Open third-party attributions"
                onClick={() => setOpenDocument("attributions")}
                autoFocus={returnFocusTo === "attributions"}
              >
                Open
              </PushButton>
            }
          />
        </Card>
      </SectionGroup>
    </Pane>
  )
}
