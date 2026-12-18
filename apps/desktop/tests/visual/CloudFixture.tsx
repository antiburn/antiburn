import { useState } from "react"
import { SidebarSignInPreview } from "../../src/onboarding/SidebarSignInPreview"
import { CloudOnboarding } from "../../src/onboarding/CloudOnboarding"
import { createCloudDevPort, isCloudDevScenario } from "../../src/onboarding/cloudDevPort"

/** Exercise the Cloud onboarding components with synthetic sign-in and folder choices. */
export function CloudFixture() {
  const [port] = useState(() => {
    const scenario = new URLSearchParams(window.location.search).get("cloud")
    return createCloudDevPort(isCloudDevScenario(scenario) ? scenario : "marketing")
  })
  if (new URLSearchParams(window.location.search).get("cloud") === "sidebar-sign-in")
    return <SidebarSignInPreview />
  return (
    <CloudOnboarding
      port={port}
      analytics={false}
      onBack={() => {}}
      onComplete={() => {
        document.body.dataset.completed = "true"
      }}
    />
  )
}
