import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { expect, it, onTestFinished, vi } from "vitest"
import { CLOUD_BUSY_MESSAGE, type CloudOngoingStatus, type CloudWorkspace } from "../lib/cloud"
import { CloudOnboarding } from "./CloudOnboarding"
import { CloudSession } from "./CloudSession"
import { createCloudDevPort } from "./cloudDevPort"
import {
  cloudProjectFixture,
  localToolsStatus,
  ongoingStatus,
  projectGroup,
} from "./__tests__/cloudProjectFixtures"

const personal = { id: "synthetic-personal", name: "Personal", kind: "personal" } as const
const team = { id: "synthetic-team", name: "Example Team", kind: "team" } as const

it("requires a Personal destination and saves it only on Start", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  const picker = await screen.findByRole("combobox", {
    name: "Sync destination for Studio: /Example/Studio",
  })
  expect(picker).toHaveDisplayValue("Don't sync")
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  fireEvent.change(picker, { target: { value: personal.id } })
  expect(screen.getByText("1 worktree")).toBeVisible()
  expect(screen.queryByText("/Example/claude/projects/studio")).not.toBeInTheDocument()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(start).toHaveAccessibleDescription(expect.stringContaining("Sync full sessions"))
  const selection = screen.getByRole("status", { name: "Sync selection" })
  expect(selection).toHaveTextContent(/^1 folder selected 1 to Personal$/)
  expect(screen.getByRole("contentinfo")).not.toContainElement(selection)
  expect(document.querySelector("footer")?.querySelectorAll("p")).toHaveLength(0)
  expect(screen.getByRole("button", { name: "Continue locally" })).toHaveClass(
    "onboarding-secondary",
  )
  expect(start).toBeEnabled()
  fireEvent.click(start)
  expect(await screen.findByText("Syncing to Personal")).toBeVisible()
  expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ destinationId: personal.id, projects: projectGroup().projects }),
  )
  expect(port.prepareSync).not.toHaveBeenCalled()
  expect(port.start).not.toHaveBeenCalled()
  expect(screen.getByText("Local tools unavailable")).toBeVisible()
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: /Retry|Remove/ })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Done" }))
  expect(done).toHaveBeenCalledOnce()
})

it("requires a folder destination and distinguishes Personal from a Team with the same name", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, { ...team, name: personal.name }])
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const workspace = await screen.findByRole("combobox", {
    name: "Sync destination for Studio: /Example/Studio",
  })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(workspace).toHaveValue("")
  expect(screen.getByRole("status", { name: "Sync selection" })).toHaveTextContent(
    "0 folders selected",
  )
  expect(screen.queryByText("Folders", { exact: true })).not.toBeInTheDocument()
  expect(screen.queryByText("Destination", { exact: true })).not.toBeInTheDocument()
  expect(screen.queryByText("Sync destination", { exact: true })).not.toBeInTheDocument()
  expect(screen.getByRole("option", { name: "Personal" })).toBeEnabled()
  expect(start).toBeDisabled()
  expect(screen.getByRole("option", { name: "Team: Personal" })).toBeEnabled()
  fireEvent.change(workspace, { target: { value: "synthetic-team" } })
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(start).toHaveAccessibleDescription(
    expect.stringContaining("1 folder selected 1 to Team: Personal"),
  )
  fireEvent.change(workspace, { target: { value: "synthetic-personal" } })
  expect(start).toHaveAccessibleDescription(
    expect.stringContaining("1 folder selected 1 to Personal"),
  )
  expect(start).toBeEnabled()
  fireEvent.change(workspace, { target: { value: "" } })
  expect(start).toBeDisabled()
  fireEvent.change(workspace, { target: { value: "synthetic-personal" } })
  fireEvent.click(start)
  await waitFor(() =>
    expect(ongoing.enable).toHaveBeenCalledWith(
      expect.objectContaining({
        destinationId: "synthetic-personal",
        projectChoices: { studio: true },
      }),
    ),
  )
})

it("offers the same destination dropdown for one verified workspace", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal])
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(
    await screen.findByRole("combobox", {
      name: "Sync destination for Studio: /Example/Studio",
    }),
  ).toHaveDisplayValue("Don't sync")
  expect(screen.getByRole("status", { name: "Sync selection" })).toHaveTextContent(
    /^0 folders selected$/,
  )
  expect(screen.getByRole("option", { name: "Personal" })).toBeEnabled()
  expect(screen.queryByRole("switch")).not.toBeInTheDocument()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("preselects the uniquely matching Team without saving and lets the user override it", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, { ...team, githubOrganization: "Studio-Org" }])
  ongoing.groups.mockResolvedValue({
    groups: [projectGroup({ githubOrganization: "studio-org" })],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: null,
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  expect(picker).toHaveValue(team.id)
  const organization = screen.getByRole("button", {
    name: "Example Team GitHub organization for Studio",
  })
  expect(organization).toHaveTextContent("Example Team")
  expect(screen.queryByText("Auto-selected")).not.toBeInTheDocument()
  fireEvent.click(organization)
  expect(await screen.findByRole("tooltip")).toHaveTextContent(
    "We selected Team: Example Team for this repository. You can change it before syncing.",
  )
  fireEvent.click(organization)
  expect(screen.getByRole("img", { name: "Git repository" })).toBeVisible()
  expect(ongoing.enable).not.toHaveBeenCalled()
  fireEvent.change(picker, { target: { value: personal.id } })
  expect(picker).toHaveValue(personal.id)
  fireEvent.click(organization)
  expect(await screen.findByRole("tooltip")).toHaveTextContent(
    "This repository is in Example Team’s GitHub organization.",
  )
  expect(screen.getByRole("tooltip")).not.toHaveTextContent("We selected")
  expect(screen.getByRole("status", { name: "Sync selection" })).toHaveTextContent(
    "1 to Personal",
  )
})

it("returns to the host and restores the unconfirmed destination after re-entering", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, team])
  const session = new CloudSession(port, false, false, true)
  const onBack = vi.fn()
  const cloud = (
    <CloudOnboarding
      port={port}
      session={session}
      analytics={false}
      onBack={onBack}
      onComplete={vi.fn()}
    />
  )
  const view = render(cloud)
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  fireEvent.change(picker, { target: { value: team.id } })
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(onBack).toHaveBeenCalledOnce()
  expect(port.save).not.toHaveBeenCalled()
  view.unmount()
  render(cloud)
  await waitFor(() =>
    expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toBeEnabled(),
  )
  expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toHaveValue(
    team.id,
  )
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps a manual opt-out through discovery refresh and Back", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, { ...team, githubOrganization: "studio-org" }])
  ongoing.groups.mockResolvedValue({
    groups: [projectGroup({ githubOrganization: "studio-org" })],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: null,
    partial: false,
  })
  const session = new CloudSession(port, false, false, true)
  const cloud = (
    <CloudOnboarding
      port={port}
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />
  )
  const view = render(cloud)
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  expect(picker).toHaveValue(team.id)
  fireEvent.change(picker, { target: { value: "" } })
  await act(session.loadProjects)
  expect(picker).toHaveDisplayValue("Don't sync")
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  view.unmount()
  render(cloud)
  await waitFor(() => expect(screen.getByRole("combobox")).toBeEnabled())
  expect(screen.getByRole("combobox")).toHaveDisplayValue("Don't sync")
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps a removed suggested Team visible and blocks Personal fallback", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const verified = { ...team, githubOrganization: "studio-org" }
  let workspaces: CloudWorkspace[] = [personal, verified]
  port.workspaces = vi.fn(async () => workspaces)
  ongoing.groups.mockResolvedValue({
    groups: [projectGroup({ githubOrganization: "studio-org" })],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: null,
    partial: false,
  })
  const session = new CloudSession(port, false, false, true)
  render(
    <CloudOnboarding
      port={port}
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  expect(picker).toHaveValue(team.id)
  const displayed = session.getSnapshot()
  workspaces = [personal]
  await act(session.loadProjects)
  expect(picker).toHaveDisplayValue("Selected workspace unavailable")
  expect(picker).toHaveValue(team.id)
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  await act(async () => {
    await session.startSync(displayed)
    await session.startSync()
  })
  expect(ongoing.enable).not.toHaveBeenCalled()

  workspaces = [personal, { ...verified, id: "replacement-team" }]
  await act(session.loadProjects)
  expect(picker).toHaveValue(team.id)
  fireEvent.change(picker, { target: { value: personal.id } })
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  await waitFor(() =>
    expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ destinationId: personal.id }),
    ),
  )
})

it.each(["ambiguous", "legacy opt-out", "missing mapping"])(
  "leaves Team unselected with %s",
  async (reason) => {
    const { port, ongoing } = cloudProjectFixture()
    const mapped = { ...team, githubOrganization: "studio-org" }
    port.workspaces = vi.fn(async () => [
      personal,
      reason === "missing mapping" ? team : mapped,
      ...(reason === "ambiguous" ? [{ ...mapped, id: "synthetic-other-team" }] : []),
    ])
    if (reason === "legacy opt-out")
      ongoing.status.mockResolvedValue(ongoingStatus({ projectChoices: { legacy: false } }))
    ongoing.groups.mockResolvedValue({
      groups: [projectGroup({ githubOrganization: "studio-org", legacyGroupIds: ["legacy"] })],
      sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
      nextCursor: null,
      partial: false,
    })
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )
    expect(
      await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
    ).toHaveDisplayValue("Don't sync")
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it("uses the existing account to save folder consent only for the chosen Team", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const begin = vi.spyOn(port, "begin")
  port.workspaces = vi.fn(async () => [personal, team])
  let finish!: (status: CloudOngoingStatus) => void
  ongoing.enable.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  fireEvent.change(picker, { target: { value: personal.id } })
  fireEvent.change(picker, { target: { value: team.id } })
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(screen.getByRole("status", { name: "Sync selection" })).toHaveTextContent(
    "1 folder selected 1 to Team: Example Team",
  )
  const start = screen.getByRole("button", { name: "Start syncing" })
  await waitFor(() => expect(start).toBeEnabled())
  fireEvent.click(start)
  expect(screen.getByRole("button", { name: "Starting sync…" })).toBe(start)
  expect(start).toHaveAttribute("aria-busy", "true")
  expect(start).toBeDisabled()
  expect(start.querySelector("svg")).toHaveClass("motion-safe:animate-spin")
  expect(screen.queryByText("Confirming folder sync…")).not.toBeInTheDocument()
  await act(async () =>
    finish(
      ongoingStatus({
        status: "ready",
        destinationId: "synthetic-team",
        consentVersion: "desktop-project-sync-v1",
        projects: projectGroup().projects,
      }),
    ),
  )
  expect(await screen.findByText("Background sync enabled")).toBeVisible()
  expect(begin).not.toHaveBeenCalled()
  expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
  expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({
      destinationId: "synthetic-team",
      projects: projectGroup().projects,
    }),
  )
})

it.each([
  { first: personal, remaining: team },
  { first: team, remaining: personal },
])(
  "shows completion and retries only the failed $remaining.name route",
  async ({ first, remaining }) => {
    const { port, ongoing } = cloudProjectFixture()
    const docsProject = {
      sourceKind: "claude_jsonl" as const,
      sourcePath: "/Example/claude/projects/docs",
      projectPath: "/Example/Docs",
    }
    ongoing.groups.mockResolvedValue({
      groups: [
        projectGroup(),
        projectGroup({
          id: "docs",
          label: "Docs",
          path: docsProject.projectPath,
          folderPaths: [docsProject.projectPath],
          worktreeCount: 0,
          projects: [docsProject],
        }),
      ],
      sourceRoots: [
        { sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" },
        { sourceKind: docsProject.sourceKind, path: docsProject.sourcePath },
      ],
      nextCursor: null,
      partial: false,
    })
    let personalStatus = ongoingStatus()
    ongoing.status.mockImplementation(async () => personalStatus)
    const saveConsent = async (consent: Parameters<typeof ongoing.enable>[0]) => {
      const result = ongoingStatus({
        status: "ready",
        destinationId: consent.destinationId,
        consentVersion: consent.version,
        projects: consent.projects,
        selectedSources: consent.selectedSources,
        projectChoices: consent.projectChoices,
      })
      if (consent.destinationId === personal.id) personalStatus = result
      return result
    }
    ongoing.enable
      .mockImplementationOnce(saveConsent)
      .mockRejectedValueOnce(new Error("Destination unavailable"))
      .mockImplementationOnce(saveConsent)
    port.workspaces = vi.fn(async () => [personal, team])
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )

    const studio = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
    const docs = screen.getByRole("combobox", { name: /Sync destination for Docs/ })
    const start = screen.getByRole("button", { name: "Start syncing" })
    expect(studio).toHaveValue("")
    expect(docs).toHaveValue("")
    fireEvent.change(studio, { target: { value: first.id } })
    fireEvent.change(docs, { target: { value: remaining.id } })
    await waitFor(() => expect(docs).toBeEnabled())
    expect(screen.getByRole("status", { name: "Sync selection" })).toHaveTextContent(
      "2 folders selected 1 to Personal · 1 to Team: Example Team",
    )
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(start).toBeEnabled()

    fireEvent.click(start)
    const remainingName = remaining.kind === "personal" ? "Personal" : remaining.name
    expect(
      await screen.findByText(new RegExp(`Could not confirm folder sync for ${remainingName}`)),
    ).toBeVisible()
    expect(screen.getByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
    fireEvent.click(screen.getByRole("button", { name: "Review remaining folders" }))
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled(),
    )
    expect(ongoing.enable).toHaveBeenNthCalledWith(
      1,
      expect.objectContaining({
        destinationId: first.id,
        projects: projectGroup().projects,
      }),
    )
    expect(ongoing.enable).toHaveBeenNthCalledWith(
      2,
      expect.objectContaining({ destinationId: remaining.id, projects: [docsProject] }),
    )
    expect(
      screen.queryByRole("combobox", { name: /Sync destination for Studio/ }),
    ).not.toBeInTheDocument()
    expect(screen.getByRole("combobox", { name: /Sync destination for Docs/ })).toHaveValue(
      remaining.id,
    )

    fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
    expect(await screen.findByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
    expect(ongoing.enable).toHaveBeenCalledTimes(3)
    expect(ongoing.enable).toHaveBeenNthCalledWith(
      3,
      expect.objectContaining({ destinationId: remaining.id, projects: [docsProject] }),
    )
  },
)

it("keeps Start disabled while workspace availability is loading or missing", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (workspaces: CloudWorkspace[]) => void
  port.workspaces = vi.fn(
    () =>
      new Promise<CloudWorkspace[]>((resolve) => {
        finish = resolve
      }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const loading = await screen.findByText("Checking folders…")
  expect(loading).toHaveClass("activity-row-title-shimmer")
  expect(loading.closest(".cloud-folder-list")).toBeVisible()
  expect(screen.getByText("Checking folders")).toHaveClass("sr-only")
  expect(screen.getByText("0 found")).toBeVisible()
  expect(screen.queryByRole("status", { name: "Sync selection" })).not.toBeInTheDocument()
  expect(screen.queryByText(/Checking workspace destinations/)).not.toBeInTheDocument()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeDisabled()
  expect(screen.queryByRole("switch")).not.toBeInTheDocument()
  await waitFor(() => expect(port.workspaces).toHaveBeenCalledOnce())
  await act(async () => finish([team]))
  expect(screen.getByText(/Workspace availability could not be confirmed/)).toBeVisible()
  expect(screen.queryByText("0 found")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Retry folder check" })).toBeEnabled()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  expect(start).toBeDisabled()
  expect(screen.queryByRole("combobox")).not.toBeInTheDocument()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("does not treat a previously checked folder as a new Personal choice", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.status.mockResolvedValueOnce(
    ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      projectChoices: { studio: true },
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(
    screen.getByRole("option", { name: "Choose a workspace", selected: true }),
  ).toBeVisible()
  expect(start).toBeDisabled()
  fireEvent.change(picker, { target: { value: personal.id } })
  expect(start).toBeEnabled()
  expect(picker).toHaveValue(personal.id)
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("shows the saved Personal destination without offering to move the folder", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.status.mockResolvedValueOnce(
    ongoingStatus({
      status: "ready",
      projects: projectGroup().projects,
      consentVersion: "desktop-project-sync-v1",
      projectChoices: { studio: true },
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByText(/Sync is already set up for Personal workspace/)).toBeVisible()
  expect(screen.queryByRole("combobox")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("lets older servers add an explicit Personal choice with the one-workspace switch", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => null)
  ongoing.status.mockResolvedValueOnce(
    ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      projectChoices: { anotherFolder: false },
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(picker).toHaveDisplayValue("Don't sync")
  expect(start).toBeDisabled()
  fireEvent.change(picker, { target: { value: personal.id } })
  expect(picker).toHaveValue(personal.id)
  expect(start).toBeEnabled()
  expect(screen.getByRole("status", { name: "Sync selection" })).toHaveTextContent(
    /^1 folder selected 1 to Personal$/,
  )
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("waits for exact folder confirmation before offering Done", async () => {
  const { port, ongoing, emitLocalTools } = cloudProjectFixture()
  let finish!: (value: CloudOngoingStatus) => void
  ongoing.enable.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  const picker = await screen.findByRole("combobox")
  fireEvent.change(picker, { target: { value: personal.id } })
  const start = screen.getByRole("button", { name: "Start syncing" })
  fireEvent.click(start)
  expect(screen.getByRole("button", { name: "Starting sync…" })).toBe(start)
  expect(start).toBeDisabled()
  expect(start.querySelector("svg")).toHaveClass("motion-safe:animate-spin")
  expect(screen.queryByText("Confirming folder sync…")).not.toBeInTheDocument()
  expect(screen.queryByText("Syncing to Personal")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
  await act(async () =>
    finish(
      ongoingStatus({
        status: "ready",
        consentVersion: "desktop-project-sync-v1",
        projects: projectGroup().projects,
      }),
    ),
  )
  const heading = screen.getByRole("heading", { name: "Syncing your sessions" })
  expect(screen.getByText("Syncing to Personal")).toBeVisible()
  expect(screen.getByText("Local tools unavailable")).toBeVisible()
  act(() => emitLocalTools(localToolsStatus("ready", 1)))
  expect(screen.getByText("Local tools ready")).toBeVisible()
  expect(screen.getByRole("heading", { name: "Syncing your sessions" })).toBe(heading)
  fireEvent.click(screen.getByRole("button", { name: "Done" }))
  expect(done).toHaveBeenCalledOnce()
  expect(ongoing.enable).toHaveBeenCalledOnce()
})

it("keeps a failed single-workspace choice selected and ready to retry", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  ongoing.enable.mockRejectedValueOnce(new Error("Synthetic unknown result"))
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const folder = await screen.findByRole("combobox")
  fireEvent.change(folder, { target: { value: personal.id } })
  const start = screen.getByRole("button", { name: "Start syncing" })
  fireEvent.click(start)
  expect(await screen.findByText(/Couldn’t verify that sync started/)).toBeVisible()
  act(() => emit({ syncEnabled: false }))
  expect(folder).toHaveValue(personal.id)
  expect(start).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
  expect(ongoing.enable).toHaveBeenCalledOnce()
  fireEvent.click(start)
  expect(await screen.findByRole("button", { name: "Done" })).toBeEnabled()
  expect(ongoing.enable).toHaveBeenCalledTimes(2)
  expect(ongoing.enable.mock.calls[0]).toEqual(ongoing.enable.mock.calls[1])
})

it("explains a rejected selection that exceeds the linked-worktree limit", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.enable.mockRejectedValueOnce(
    "This selection includes too many folders and linked worktrees. Select fewer folders and try again.",
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const folder = await screen.findByRole("combobox")
  fireEvent.change(folder, { target: { value: personal.id } })
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(await screen.findByText(/Select fewer folders and try again/)).toBeVisible()
  expect(folder).toHaveValue(personal.id)
  fireEvent.change(folder, { target: { value: "" } })
  expect(screen.queryByText(/Select fewer folders and try again/)).not.toBeInTheDocument()
})

it("updates the Personal limit from the selected source and project bindings", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const sources = ["studio", "studio-other"].map((name) => ({
    sourceKind: "claude_jsonl" as const,
    path: `/Example/claude/projects/${name}`,
  }))
  const folderPaths = [
    "/Example/Studio",
    ...Array.from({ length: 99 }, (_, index) => `/Example/worktrees/studio-${index}`),
  ]
  ongoing.groups.mockResolvedValue({
    groups: [
      projectGroup({
        folderPaths,
        worktreeCount: 99,
        projects: sources.flatMap((source) =>
          folderPaths.map((projectPath) => ({
            sourceKind: source.sourceKind,
            sourcePath: source.path,
            projectPath,
          })),
        ),
      }),
      projectGroup({
        id: "docs",
        label: "Docs",
        path: "/Example/Docs",
        folderPaths: ["/Example/Docs"],
        worktreeCount: 0,
        projects: [
          {
            sourceKind: "claude_jsonl",
            sourcePath: "/Example/claude/projects/studio",
            projectPath: "/Example/Docs",
          },
        ],
      }),
    ],
    sourceRoots: sources,
    nextCursor: null,
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const docs = await screen.findByRole("combobox", { name: /Sync destination for Docs/ })
  const studio = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
  fireEvent.change(studio, { target: { value: personal.id } })
  fireEvent.change(docs, { target: { value: personal.id } })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(await screen.findByText(/Select fewer folders and try again/)).toBeVisible()
  expect(start).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()

  fireEvent.change(docs, { target: { value: "" } })
  expect(screen.queryByText(/Select fewer folders and try again/)).not.toBeInTheDocument()
  expect(start).toBeEnabled()
  fireEvent.click(start)
  expect(await screen.findByText("Syncing to Personal")).toBeVisible()
  expect(ongoing.enable.mock.calls[0]?.[0].projects).toHaveLength(200)
})

it("checks pages automatically while keeping manual choices available", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const roots = [
    { sourceKind: "claude_jsonl" as const, path: "/Example/claude/projects/studio" },
  ]
  const studio = projectGroup()
  let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
  ongoing.groups
    .mockResolvedValueOnce({
      groups: [studio],
      sourceRoots: roots,
      nextCursor: { revision: 1 },
      partial: false,
    })
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve
        }),
    )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  expect(screen.getByText("Checking more folders")).toBeVisible()
  expect(screen.getByText("1 found")).toBeVisible()
  expect(screen.queryByRole("button", { name: "Check more folders" })).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(picker).toBeEnabled()
  fireEvent.change(picker, { target: { value: personal.id } })
  expect(picker).toHaveValue(personal.id)
  expect(ongoing.groups).toHaveBeenCalledTimes(2)
  await act(async () =>
    finish({
      groups: [projectGroup({ worktreeCount: 2 })],
      sourceRoots: roots,
      nextCursor: null,
      partial: false,
    }),
  )
  expect(await screen.findByText("2 worktrees")).toBeVisible()
  expect(screen.queryByText("Checking more folders")).not.toBeInTheDocument()
  expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toHaveValue(
    personal.id,
  )
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("resumes a busy page and preserves the current destination choices", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, { ...team, githubOrganization: "Studio-Org" }])
  const studio = projectGroup({ githubOrganization: "Studio-Org" })
  let finishRetry!: () => void
  const roots = [
    { sourceKind: "claude_jsonl" as const, path: "/Example/claude/projects/studio" },
  ]
  ongoing.groups
    .mockResolvedValueOnce({
      groups: [studio],
      sourceRoots: roots,
      nextCursor: { revision: 1 },
      partial: false,
    })
    .mockRejectedValueOnce(CLOUD_BUSY_MESSAGE)
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishRetry = () =>
            resolve({ groups: [studio], sourceRoots: roots, nextCursor: null, partial: false })
        }),
    )

  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  const retry = await screen.findByRole("button", { name: "Retry folder check" })
  expect(screen.getByText("Couldn’t finish checking folders.")).toBeVisible()
  expect(screen.getByRole("status", { name: "Sync selection" })).toHaveTextContent(
    "1 folder selected 1 to Team: Example Team",
  )
  expect(
    screen.queryByText(/Workspace availability could not be confirmed/),
  ).not.toBeInTheDocument()
  const picker = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
  expect(picker).toHaveValue(team.id)
  fireEvent.change(picker, { target: { value: personal.id } })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeDisabled()
  expect(screen.getByRole("button", { name: "Back" })).toBeEnabled()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  retry.focus()
  fireEvent.click(retry)
  expect(screen.getByText("Checking more folders").closest('[role="status"]')).toHaveFocus()
  expect(
    screen.queryByRole("button", { name: /Retry folder check|Checking…/ }),
  ).not.toBeInTheDocument()
  expect(ongoing.groups).toHaveBeenCalledTimes(3)
  expect(picker).toBeEnabled()
  await act(async () => finishRetry())
  await waitFor(() => expect(start).toBeEnabled())
  expect(picker).toHaveValue(personal.id)
  expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
    null,
    { revision: 1 },
    { revision: 1 },
  ])
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("sorts Team matches first and each group by name only when discovery finishes", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, { ...team, githubOrganization: "Studio-Org" }])
  const source = {
    sourceKind: "claude_jsonl" as const,
    path: "/Example/claude/projects/studio",
  }
  const folder = (label: string, path: string, githubOrganization?: string) =>
    projectGroup({
      id: path,
      path,
      label,
      ...(githubOrganization && { githubOrganization }),
      folderPaths: [path],
      projects: [{ sourceKind: source.sourceKind, sourcePath: source.path, projectPath: path }],
    })
  const zebra = folder("Zebra", "/Example/first")
  const teamZulu = folder("Zulu", "/Example/team-z", "studio-org")
  const beta = folder("beta", "/Example/second")
  let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
  ongoing.groups
    .mockResolvedValueOnce({
      groups: [zebra, teamZulu, beta],
      sourceRoots: [source],
      nextCursor: { revision: 1 },
      partial: false,
    })
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve
        }),
    )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  const picker = await screen.findByRole("combobox", { name: /Sync destination for Zulu/ })
  const labels = () =>
    screen
      .getAllByRole("combobox")
      .map((control) =>
        control.getAttribute("aria-label")?.replace("Sync destination for ", ""),
      )
  expect(screen.getByText("Checking more folders")).toBeVisible()
  expect(screen.getByText("3 found")).toBeVisible()
  expect(labels()).toEqual([
    "Zebra: /Example/first",
    "Zulu: /Example/team-z",
    "beta: /Example/second",
  ])
  expect(picker).toHaveValue(team.id)
  fireEvent.change(picker, { target: { value: personal.id } })

  await act(async () =>
    finish({
      groups: [
        folder("Alpha", "/Example/team-b", "Studio-Org"),
        folder("aardvark", "/Example/third", "other-org"),
        folder("alpha", "/Example/team-a", "studio-org"),
      ],
      sourceRoots: [source],
      nextCursor: null,
      partial: false,
    }),
  )
  expect(screen.queryByText("Checking more folders")).not.toBeInTheDocument()
  expect(labels()).toEqual([
    "alpha: /Example/team-a",
    "Alpha: /Example/team-b",
    "Zulu: /Example/team-z",
    "aardvark: /Example/third",
    "beta: /Example/second",
    "Zebra: /Example/first",
  ])
  expect(screen.getByRole("combobox", { name: /Sync destination for Zulu/ })).toBe(picker)
  expect(picker).toHaveValue(personal.id)
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("retries a failed continuation from a fresh listing", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups
    .mockResolvedValueOnce({
      groups: [projectGroup({ captureSupported: false, projects: [] })],
      sourceRoots: [],
      nextCursor: { revision: 1 },
      partial: false,
    })
    .mockRejectedValueOnce(new Error("Synthetic continuation failure"))
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByText("Couldn’t check folders.")).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  fireEvent.click(screen.getByRole("button", { name: "Retry folder check" }))
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toHaveDisplayValue("Don't sync")
  expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
    null,
    { revision: 1 },
    null,
  ])
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("reports a partially checked empty listing with Retry", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValueOnce({
    groups: [],
    sourceRoots: [],
    nextCursor: null,
    partial: true,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByText("Some folders couldn’t be checked.")).toBeVisible()
  expect(screen.queryByText("No folders available to sync")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Retry folder check" })).toBeEnabled()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps selectable folders available without prompting to retry a partial listing", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValueOnce({
    groups: [projectGroup()],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: null,
    partial: true,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toHaveDisplayValue("Don't sync")
  fireEvent.change(screen.getByRole("combobox"), { target: { value: personal.id } })
  expect(screen.queryByText("Some folders couldn’t be checked.")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("shows a complete empty result only after its pending discovery finishes", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
  ongoing.groups.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const checking = await screen.findByText("Checking folders…")
  expect(checking).toHaveClass("activity-row-title-shimmer")
  expect(checking.closest(".cloud-folder-list")).toBeVisible()
  expect(screen.queryByText(/No folders available to sync/)).not.toBeInTheDocument()
  await waitFor(() => expect(ongoing.groups).toHaveBeenCalledOnce())
  await act(async () =>
    finish({
      groups: [],
      sourceRoots: [],
      nextCursor: null,
      partial: false,
    }),
  )
  expect(
    (await screen.findByText("No folders available to sync")).closest(".cloud-folder-footer"),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("offers failure recovery instead of claiming an empty folder result", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let completeRetry!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
  ongoing.groups
    .mockRejectedValueOnce(new Error("Synthetic discovery failure"))
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          completeRetry = resolve
        }),
    )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const failure = await screen.findByText("Couldn’t check folders.")
  const panel = failure.closest(".cloud-folder-footer")
  expect(panel).toBeVisible()
  expect(screen.queryByText(/No folders available to sync/)).not.toBeInTheDocument()
  const retry = screen.getByRole("button", { name: "Retry folder check" })
  expect(panel).toContainElement(retry)
  fireEvent.click(retry)
  const checking = await screen.findByText("Checking folders…")
  expect(checking.closest(".cloud-folder-list")).toBeVisible()
  expect(checking).not.toHaveClass("activity-row-title-shimmer")
  expect(screen.getByText("Checking folders").closest('[role="status"]')).toHaveFocus()
  expect(screen.queryByRole("button", { name: "Retry folder check" })).not.toBeInTheDocument()
  await act(async () =>
    completeRetry({ groups: [], sourceRoots: [], nextCursor: null, partial: false }),
  )
  expect(panel).toContainElement(await screen.findByText("No folders available to sync"))
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("reloads account setup before retrying discovery after a setup failure", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  const healthy = await port.read()
  let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
  ongoing.groups.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  await waitFor(() => expect(ongoing.groups).toHaveBeenCalledOnce())
  act(() => emit({ setupError: "Synthetic setup failure" }))
  expect(screen.getByText("Synthetic setup failure")).toBeVisible()
  const retry = screen.getByRole("button", { name: "Retry" })
  expect(retry).toBeEnabled()
  vi.mocked(port.read).mockResolvedValue(healthy)
  fireEvent.click(retry)
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toHaveDisplayValue("Don't sync")
  await act(async () =>
    finish({
      groups: [],
      sourceRoots: [],
      nextCursor: null,
      partial: false,
    }),
  )
  expect(
    screen.getByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toHaveDisplayValue("Don't sync")
  expect(screen.queryByText(/No folders available to sync/)).not.toBeInTheDocument()
  expect(ongoing.groups).toHaveBeenCalledTimes(2)
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("omits unavailable folders after a complete check", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValue({
    groups: [projectGroup({ captureSupported: false, projects: [] })],
    sourceRoots: [],
    nextCursor: null,
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(
    (await screen.findByText("No folders available to sync")).closest(".cloud-folder-footer"),
  ).toBeVisible()
  expect(screen.queryByText("Studio")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: /Other folders/ })).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(document.querySelector("footer")?.querySelectorAll("p")).toHaveLength(0)
})

it.each(["same", "expanded", "excluded", "removed", "retried", "intermediate"] as const)(
  "reconciles a %s discovery choice without granting consent",
  async (outcome) => {
    const { port, ongoing } = cloudProjectFixture()
    let reportIntersection!: (ratio: number) => void
    const observe = vi.fn()
    vi.stubGlobal(
      "IntersectionObserver",
      class {
        constructor(callback: IntersectionObserverCallback) {
          reportIntersection = (intersectionRatio) =>
            callback(
              [{ intersectionRatio } as IntersectionObserverEntry],
              this as unknown as IntersectionObserver,
            )
        }
        observe(target: Element) {
          observe(target)
        }
        disconnect() {}
      },
    )
    onTestFinished(() => {
      vi.unstubAllGlobals()
    })
    const source = {
      sourceKind: "claude_jsonl" as const,
      path: "/Example/claude/projects/studio",
    }
    const studio = projectGroup({ canOpen: false, sessionCount: 0, captureSessionCount: 1 })
    const extra = "/Example/StudioClone"
    let showPreview!: () => void
    let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
    let rejectPage!: (error: string) => void
    const nextPage = () =>
      new Promise<Awaited<ReturnType<typeof ongoing.groups>>>((resolve, reject) => {
        finish = resolve
        rejectPage = reject
      })
    ongoing.groups
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            showPreview = () =>
              resolve({
                groups: [studio],
                sourceRoots: [source],
                nextCursor: { revision: 1 },
                partial: false,
                preview: outcome !== "intermediate",
              })
          }),
      )
      .mockImplementationOnce(nextPage)
      .mockImplementationOnce(nextPage)
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )

    const initialCue = await screen.findByText("Checking folders…")
    expect(initialCue.closest(".cloud-folder-list")).toBeVisible()
    const initialStatus = screen.getByText("Checking folders")
    expect(initialStatus).toHaveClass("sr-only")
    expect(screen.getByText("0 found")).toBeVisible()
    const status = initialStatus.closest<HTMLElement>('[role="status"]')
    const footer = status?.closest(".cloud-folder-footer")
    expect(footer).toBeVisible()
    await waitFor(() => expect(ongoing.groups).toHaveBeenCalledOnce())
    await act(async () => showPreview())
    const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
    const start = screen.getByRole("button", { name: "Start syncing" })
    expect(picker).toBeEnabled()
    const footerLoading = screen.getByText("Checking more folders")
    const count = screen.getByText("1 found")
    expect(status).toContainElement(footerLoading)
    expect(footerLoading).toHaveClass("sr-only")
    expect(count).toBeVisible()
    expect(footer).toContainElement(status)
    expect(status).toBeVisible()
    const list = screen.getByRole("region", { name: "Project folders" })
    const loadingCue = screen.getByText("Checking more folders…")
    expect(list).toContainElement(loadingCue)
    expect(loadingCue).toBeVisible()
    const cueContent = loadingCue.parentElement
    const cueRow = cueContent?.parentElement
    expect(cueContent).toHaveAttribute("aria-hidden", "true")
    expect(cueContent?.querySelector("svg")).toBeVisible()
    expect(cueRow).toHaveClass("cloud-folder-loading-row")
    expect(cueRow?.previousElementSibling).toContainElement(picker)
    expect(observe).toHaveBeenLastCalledWith(cueContent)
    act(() => reportIntersection(0.999))
    expect(footerLoading).toHaveClass("sr-only")
    expect(count).toBeVisible()
    act(() => reportIntersection(0.75))
    expect(footerLoading).not.toHaveClass("sr-only")
    expect(count).toBeVisible()
    act(() => reportIntersection(1))
    expect(footerLoading).toHaveClass("sr-only")
    expect(count).toBeVisible()
    fireEvent.change(picker, { target: { value: personal.id } })
    if (outcome === "excluded") fireEvent.change(picker, { target: { value: "" } })
    expect(start).toBeDisabled()
    expect(ongoing.enable).not.toHaveBeenCalled()

    if (outcome === "retried") {
      await act(async () => rejectPage(CLOUD_BUSY_MESSAGE))
      expect(status).not.toHaveClass("sr-only")
      expect(start).toBeDisabled()
      fireEvent.click(screen.getByRole("button", { name: "Retry folder check" }))
      expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
        null,
        { revision: 1 },
        { revision: 1 },
      ])
      expect(picker).toHaveValue(personal.id)
      expect(start).toBeDisabled()
    }

    const finalGroup =
      outcome === "expanded" || outcome === "excluded" || outcome === "intermediate"
        ? projectGroup({
            folderPaths: [...studio.folderPaths, extra],
            projects: [
              ...studio.projects,
              { sourceKind: source.sourceKind, sourcePath: source.path, projectPath: extra },
            ],
          })
        : projectGroup()
    await act(async () =>
      finish({
        groups: outcome === "removed" ? [] : [finalGroup],
        sourceRoots: [source],
        nextCursor: null,
        partial: false,
        replaceGroups: true,
      }),
    )
    expect(screen.queryByText("Checking more folders")).not.toBeInTheDocument()
    expect(loadingCue).not.toBeInTheDocument()
    expect(status).not.toHaveClass("sr-only")
    expect(footer).toContainElement(status)
    expect(screen.getByText(outcome === "removed" ? "0 found" : "1 found")).toBeVisible()
    if (outcome === "removed") {
      expect(picker).not.toBeInTheDocument()
    } else {
      expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toBe(picker)
      if (outcome === "same" || outcome === "retried") {
        expect(picker).toHaveValue(personal.id)
        expect(start).toBeEnabled()
      } else if (outcome === "excluded") {
        expect(picker).toHaveValue("")
        expect(start).toBeDisabled()
      } else {
        expect(start).toBeDisabled()
        expect(screen.getByText(/Choose a workspace or Don't sync/)).toBeVisible()
        fireEvent.change(picker, { target: { value: personal.id } })
        expect(start).toBeEnabled()
      }
    }
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it("shows an initially unavailable folder only after discovery verifies it", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const roots = [
    { sourceKind: "claude_jsonl" as const, path: "/Example/claude/projects/studio" },
  ]
  const studio = projectGroup()
  ongoing.groups.mockResolvedValueOnce({
    groups: [projectGroup({ captureSupported: false, projects: [] })],
    sourceRoots: [],
    nextCursor: { revision: 1 },
    partial: false,
  })
  let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
  ongoing.groups.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByText("Checking folders…")).toBeVisible()
  expect(screen.queryByText("Studio")).not.toBeInTheDocument()
  await act(async () =>
    finish({
      groups: [studio],
      sourceRoots: roots,
      nextCursor: null,
      replaceGroups: true,
      partial: false,
    }),
  )
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toBeVisible()
  expect(screen.queryByText("Checking folders…")).not.toBeInTheDocument()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("opens the Personal-only simulated picker with both folders at Don't sync", async () => {
  render(
    <CloudOnboarding
      port={createCloudDevPort("folders-personal")}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )
  const studio = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  const website = screen.getByRole("combobox", { name: /Sync destination for Website/ })
  expect(studio).toHaveDisplayValue("Don't sync")
  expect(website).toHaveDisplayValue("Don't sync")
  expect(screen.getAllByRole("option", { name: /^Personal$/ })).toHaveLength(2)
  expect(screen.queryByRole("option", { name: /^Team:/ })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
})

it("shows destination pickers and linked worktrees in the simulated folders preview", async () => {
  render(
    <CloudOnboarding
      port={createCloudDevPort("folders")}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )
  const studio = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  expect(studio).toHaveTextContent("Team: Studio")
  expect(
    screen.getByRole("combobox", { name: /Sync destination for Website/ }),
  ).toHaveTextContent("Don't sync")
  expect(screen.getByText("2 worktrees")).toBeVisible()
  expect(screen.queryByRole("switch")).not.toBeInTheDocument()
})

it("opens local folder rows without changing destination selection", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.openProjectFolder = vi.fn().mockResolvedValue(undefined)
  const studio = projectGroup({ canOpen: true })
  ongoing.groups.mockResolvedValueOnce({
    groups: [studio],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: null,
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const folderPath = await screen.findByRole("button", { name: /Show in .*Studio/ })
  expect(folderPath).toHaveTextContent("/Example/Studio")
  fireEvent.click(folderPath)
  expect(vi.mocked(port.openProjectFolder).mock.calls.map(([, groupId]) => groupId)).toEqual([
    studio.id,
  ])
  expect(
    screen.getByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toHaveDisplayValue("Don't sync")
  expect(ongoing.enable).not.toHaveBeenCalled()
})
