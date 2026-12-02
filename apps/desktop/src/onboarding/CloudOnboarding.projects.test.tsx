import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { expect, it, vi } from "vitest"
import type { CloudOngoingStatus, CloudWorkspace } from "../lib/cloud"
import { CloudOnboarding } from "./CloudOnboarding"
import {
  cloudProjectFixture,
  ongoingStatus,
  projectGroup,
} from "./__tests__/cloudProjectFixtures"

const personal = { id: "synthetic-personal", name: "Personal", kind: "personal" } as const
const team = { id: "synthetic-team", name: "Example Team", kind: "team" } as const

async function choosePersonalDestination() {
  const destination = await screen.findByRole<HTMLSelectElement>("combobox", {
    name: /Sync destination for Studio/,
  })
  await waitFor(() => expect(destination).toBeEnabled())
  if (destination.value !== personal.id)
    fireEvent.change(destination, { target: { value: personal.id } })
  return destination
}

it("uses Start as explicit grouped consent without saving row defaults", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  const destination = await choosePersonalDestination()
  expect(destination).toHaveValue(personal.id)
  expect(screen.getByText("1 worktree")).toBeVisible()
  expect(screen.queryByText("/Example/claude/projects/studio")).not.toBeInTheDocument()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(start).toHaveAccessibleDescription(expect.stringContaining("Sync full sessions"))
  expect(screen.getByText("1 folder selected", { exact: true })).toBeVisible()
  expect(document.querySelector("footer")).not.toContainElement(
    screen.getByText("1 folder selected"),
  )
  expect(document.querySelector("footer")?.querySelectorAll("p")).toHaveLength(0)
  expect(screen.getByRole("button", { name: "Continue locally" })).toHaveClass(
    "onboarding-secondary",
  )
  expect(start).toBeEnabled()
  fireEvent.click(start)
  expect(await screen.findByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
  expect(ongoing.enable).toHaveBeenCalledOnce()
  expect(screen.getByText("Local tools unavailable")).toBeVisible()
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: /Retry|Remove/ })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Done" }))
  expect(done).toHaveBeenCalledOnce()
})

it.each([false, true])(
  "requires an explicit Personal destination with the only workspace (preview: %s)",
  async (withPreview) => {
    const { port, ongoing } = cloudProjectFixture()
    if (withPreview)
      port.ongoing!.previewGroups = vi.fn(async () => ({
        groups: [],
        sourceRoots: [],
        nextCursor: null,
        partial: false,
      }))
    port.workspaces = vi.fn(async () => [personal])
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )

    const destination = await screen.findByRole("combobox", {
      name: "Sync destination for Studio: /Example/Studio",
    })
    await waitFor(() => expect(destination).toBeEnabled())
    const start = screen.getByRole("button", { name: "Start syncing" })
    expect(destination).toHaveValue("")
    expect(start).toBeDisabled()
    expect(ongoing.enable).not.toHaveBeenCalled()

    fireEvent.change(destination, { target: { value: personal.id } })
    expect(start).toBeEnabled()
    fireEvent.click(start)
    await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())
  },
)

it.each([false, true])(
  "rechecks choices from the early folder preview (binding changes: %s)",
  async (changed) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup()
    const first = group.projects[0]!
    const source = { sourceKind: first.sourceKind, path: first.sourcePath }
    const early = { groups: [group], sourceRoots: [source], nextCursor: null, partial: false }
    let finishListing!: (page: typeof early) => void
    const full = new Promise<typeof early>((resolve) => {
      finishListing = resolve
    })
    port.ongoing!.previewGroups = vi.fn(async () => early)
    ongoing.groups.mockReturnValue(full)
    port.workspaces = vi.fn(async () => [personal, team])
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )

    const destination = await screen.findByRole("combobox", {
      name: "Sync destination for Studio: /Example/Studio",
    })
    expect(screen.getByText("Checking more folders…")).toBeVisible()
    fireEvent.change(destination, { target: { value: team.id } })
    expect(destination).toHaveValue(team.id)
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
    expect(ongoing.enable).not.toHaveBeenCalled()

    const finalPath = "/Example/New Worktree"
    await act(async () =>
      finishListing({
        ...early,
        groups: changed
          ? [
              {
                ...group,
                folderPaths: [...group.folderPaths, finalPath],
                projects: [...group.projects, { ...first, projectPath: finalPath }],
              },
            ]
          : [group],
      }),
    )
    await waitFor(() =>
      expect(screen.queryByText("Checking more folders…")).not.toBeInTheDocument(),
    )
    expect(destination).toHaveValue(changed ? "" : team.id)
    if (changed) expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
    else expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it("shows only selectable folders and puts the matching Team first", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const anchor = projectGroup().projects[0]!
  const source = { sourceKind: anchor.sourceKind, path: anchor.sourcePath }
  const workspace = { ...team, githubOrganization: "example-org" }
  const group = (name: string, available = true) =>
    projectGroup({
      id: name,
      label: name,
      path: `/Example/${name}`,
      folderPaths: [`/Example/${name}`],
      projects: available ? [{ ...anchor, projectPath: `/Example/${name}` }] : [],
      captureSupported: available,
    })
  const listing = {
    groups: [
      group("Zulu"),
      group("Hidden", false),
      group("Alpha"),
      {
        ...group("Studio"),
        githubOrganization: "example-org",
      },
    ],
    sourceRoots: [source],
    nextCursor: null,
    partial: false,
  }
  port.ongoing!.previewGroups = vi.fn(async () => ({ ...listing, groups: [] }))
  port.workspaces = vi.fn(async () => [personal, workspace])
  ongoing.groups.mockResolvedValue(listing)
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  const picker = await screen.findByRole("combobox", {
    name: "Sync destination for Studio: /Example/Studio",
  })
  expect(picker).toHaveValue(team.id)
  expect(
    screen.getByRole("button", { name: "Example Team GitHub organization for Studio" }),
  ).toBeVisible()
  expect(screen.queryByText("Hidden")).not.toBeInTheDocument()
  expect(
    screen.getAllByRole("combobox").map((choice) => choice.getAttribute("aria-label")),
  ).toEqual([
    "Sync destination for Studio: /Example/Studio",
    "Sync destination for Alpha: /Example/Alpha",
    "Sync destination for Zulu: /Example/Zulu",
  ])
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps the folder byline and recognizes a saved repository at a new checkout", async () => {
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const path = "/Example/new/Studio"
  const anchor = projectGroup().projects[0]!
  const group = projectGroup({
    id: "repo-studio",
    path,
    folderPaths: [path],
    worktreeCount: 0,
    repositoryWide: true,
    projects: [{ ...anchor, projectPath: path }],
  })
  ongoing.groups.mockResolvedValue({
    groups: [group],
    sourceRoots: [{ sourceKind: anchor.sourceKind, path: anchor.sourcePath }],
    nextCursor: null,
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  await choosePersonalDestination()
  expect(
    screen.getByText("Sync full sessions from selected folders and their linked worktrees."),
  ).toBeVisible()
  act(() =>
    emitSync(
      ongoingStatus({
        status: "ready",
        consentVersion: "desktop-project-sync-v1",
        projects: [anchor],
        exactProjects: [],
        repositoryGroupIds: [group.id],
        repositoryFolders: [{ groupId: group.id, projects: [anchor] }],
        savedFolders: [{ groupId: group.id, path: anchor.projectPath }],
      }),
    ),
  )
  expect(await screen.findByText(/Sync is already set up for Personal workspace/)).toBeVisible()
  expect(
    screen.queryByRole("combobox", { name: `Sync destination for Studio: ${path}` }),
  ).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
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
  expect(screen.getByRole("option", { name: "Personal" })).toBeEnabled()
  expect(start).toBeDisabled()
  expect(screen.getByRole("option", { name: "Personal (Team)" })).toBeEnabled()
  fireEvent.change(workspace, { target: { value: "synthetic-team" } })
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(workspace).toHaveValue(team.id)
  fireEvent.change(workspace, { target: { value: "synthetic-personal" } })
  expect(workspace).toHaveValue(personal.id)
  expect(start).toBeEnabled()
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

it("requires the user to choose the only verified workspace", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal])
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const destination = await screen.findByRole("combobox", {
    name: "Sync destination for Studio: /Example/Studio",
  })
  expect(destination).toHaveValue("")
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  fireEvent.change(destination, { target: { value: personal.id } })
  expect(screen.getByText("1 folder selected")).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("hides a folder when Desktop cannot verify its worktrees", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValue({
    groups: [projectGroup({ groupingComplete: false, captureSupported: false })],
    sourceRoots: [],
    nextCursor: null,
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(
    await screen.findByText("No selectable folders found in your available sessions."),
  ).toBeVisible()
  expect(screen.queryByText("/Example/Studio")).not.toBeInTheDocument()
  expect(screen.queryByText("Worktrees not verified")).not.toBeInTheDocument()
  expect(screen.queryByText("1 worktree")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
})

it("uses the existing account to save folder consent only for the chosen Team", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const begin = vi.spyOn(port, "begin")
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.enable.mockResolvedValueOnce(
    ongoingStatus({
      status: "ready",
      destinationId: "synthetic-team",
      consentVersion: "desktop-project-sync-v1",
      projects: projectGroup().projects,
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  fireEvent.change(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
    {
      target: { value: "synthetic-team" },
    },
  )
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toHaveValue(
    team.id,
  )
  const start = screen.getByRole("button", { name: "Start syncing" })
  await waitFor(() => expect(start).toBeEnabled())
  fireEvent.click(start)
  expect(await screen.findByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
  expect(begin).not.toHaveBeenCalled()
  expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
  expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({
      destinationId: "synthetic-team",
      projects: projectGroup().projects,
    }),
  )
})

it("confirms a mixed draft and retries only the folder route that failed", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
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
  ongoing.enable
    .mockImplementationOnce(async (consent) => {
      personalStatus = ongoingStatus({
        status: "ready",
        consentVersion: consent.version,
        projects: consent.projects,
        selectedSources: consent.selectedSources,
        projectChoices: consent.projectChoices,
      })
      emit({ syncEnabled: true })
      return personalStatus
    })
    .mockRejectedValueOnce(new Error("Team unavailable"))
    .mockImplementationOnce(async (consent) =>
      ongoingStatus({
        status: "ready",
        destinationId: team.id,
        consentVersion: consent.version,
        projects: consent.projects,
        selectedSources: consent.selectedSources,
        projectChoices: consent.projectChoices,
      }),
    )
  port.workspaces = vi.fn(async () => [personal, team])
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  const studio = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  const docs = screen.getByRole("combobox", { name: /Sync destination for Docs/ })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(studio).toHaveValue("")
  expect(docs).toHaveValue("")
  fireEvent.change(studio, { target: { value: personal.id } })
  fireEvent.change(docs, { target: { value: team.id } })
  await waitFor(() => expect(docs).toBeEnabled())
  expect(screen.getByText("2 folders selected")).toBeVisible()
  expect(screen.getByText("Each folder uploads only to its selected workspace.")).toBeVisible()
  expect(start).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()

  fireEvent.click(start)
  expect(
    await screen.findByText(/Could not confirm folder sync for Example Team/),
  ).toBeVisible()
  act(() => emit({ syncEnabled: true }))
  expect(screen.getByText(/Could not confirm folder sync for Example Team/)).toBeVisible()
  expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
  expect(ongoing.enable).toHaveBeenNthCalledWith(
    1,
    expect.objectContaining({
      destinationId: personal.id,
      projects: projectGroup().projects,
    }),
  )
  expect(ongoing.enable).toHaveBeenNthCalledWith(
    2,
    expect.objectContaining({ destinationId: team.id, projects: [docsProject] }),
  )
  expect(
    screen.queryByRole("combobox", { name: /Sync destination for Studio/ }),
  ).not.toBeInTheDocument()
  expect(screen.getByRole("combobox", { name: /Sync destination for Docs/ })).toHaveValue(
    team.id,
  )

  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(await screen.findByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
  expect(ongoing.enable).toHaveBeenCalledTimes(3)
  expect(ongoing.enable).toHaveBeenNthCalledWith(
    3,
    expect.objectContaining({ destinationId: team.id, projects: [docsProject] }),
  )
})

it("keeps Start disabled while workspace availability is loading or missing", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (workspaces: CloudWorkspace[]) => void
  port.workspaces = vi
    .fn(async (): Promise<CloudWorkspace[]> => [team])
    .mockImplementationOnce(
      () =>
        new Promise<CloudWorkspace[]>((resolve) => {
          finish = resolve
        }),
    )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByText("Checking more folders…")).toBeInTheDocument()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeDisabled()
  const provisional = await screen.findByRole("combobox", {
    name: /Sync destination for Studio/,
  })
  expect(provisional).toBeDisabled()
  expect(provisional).toHaveValue("")
  expect(ongoing.groups).toHaveBeenCalledOnce()
  await waitFor(() => expect(port.workspaces).toHaveBeenCalledOnce())
  await act(async () => finish([team]))
  expect(
    await screen.findByText("The selected Cloud workspace is no longer available."),
  ).toBeVisible()
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  expect(provisional).toBeDisabled()
  expect(start).toBeDisabled()
  expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toBe(
    provisional,
  )
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("starts sync for verified folders while a later page is retrying", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup()
  ongoing.groups.mockRejectedValue(new Error("Page unavailable")).mockResolvedValueOnce({
    groups: [group],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: group.projects[0]!.sourcePath }],
    nextCursor: { environment: "native", cwd: "/Example/Next" },
    partial: true,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  fireEvent.click(await screen.findByRole("button", { name: "Load more folders" }))
  expect(await screen.findByText("Still checking for more folders.")).toBeInTheDocument()
  const start = screen.getByRole("button", { name: "Start syncing" })
  const destination = await choosePersonalDestination()
  expect(destination).toHaveValue(personal.id)
  expect(start).toBeEnabled()
  fireEvent.click(start)
  await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())
  expect(ongoing.enable).toHaveBeenCalledWith(
    expect.objectContaining({ projects: group.projects }),
  )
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
  const toggle = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(toggle).toHaveValue("")
  expect(start).toBeDisabled()
  fireEvent.change(toggle, { target: { value: personal.id } })
  expect(toggle).toHaveValue(personal.id)
  expect(start).toBeEnabled()
  expect(screen.getByText("1 folder selected")).toBeVisible()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("waits for exact folder confirmation before offering Done", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (value: CloudOngoingStatus) => void
  ongoing.enable.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  await choosePersonalDestination()
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  const starting = screen.getByRole("button", { name: "Starting sync…" })
  expect(starting).toBeDisabled()
  expect(starting).toHaveAttribute("aria-busy", "true")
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
  const folder = await choosePersonalDestination()
  const start = screen.getByRole("button", { name: "Start syncing" })
  fireEvent.click(start)
  expect(await screen.findByText(/Could not confirm folder sync for Personal/)).toBeVisible()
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

it("loads another page without approving new members until Start", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValueOnce({
    groups: [projectGroup()],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: { environment: "native", cwd: "/Example/next" },
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  expect(ongoing.groups).toHaveBeenCalledTimes(1)
  ongoing.groups.mockResolvedValue({
    groups: [
      projectGroup({
        folderPaths: [...projectGroup().folderPaths, "/Example/external/studio-review"],
        worktreeCount: 2,
        projects: [
          ...projectGroup().projects,
          {
            sourceKind: "claude_jsonl",
            sourcePath: "/Example/claude/projects/studio",
            projectPath: "/Example/external/studio-review",
          },
        ],
      }),
    ],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: null,
    partial: true,
  })
  fireEvent.click(screen.getByRole("button", { name: "Load more folders" }))
  expect(await screen.findByText("2 worktrees")).toBeVisible()
  expect(screen.getAllByRole("combobox")).toHaveLength(1)
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument()
  expect(screen.queryByText(/Some folders could not be checked/)).not.toBeInTheDocument()
  expect(ongoing.enable).not.toHaveBeenCalled()
  const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
  fireEvent.change(destination, { target: { value: personal.id } })
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())
  expect(ongoing.enable).toHaveBeenCalledWith(
    expect.objectContaining({
      projects: expect.arrayContaining([
        expect.objectContaining({ projectPath: "/Example/external/studio-review" }),
      ]),
    }),
  )
})

it("does not warn when bounded discovery still has pages to check", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValue({
    groups: [projectGroup({ captureSupported: false, projects: [] })],
    sourceRoots: [],
    nextCursor: { environment: "native", cwd: "/Example/next" },
    partial: true,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByRole("button", { name: "Load more folders" })).toBeVisible()
  expect(screen.queryByRole("switch")).not.toBeInTheDocument()
  expect(screen.queryByText(/Could not check uploads/)).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it.each([
  { partial: true, nextCursor: null },
  { partial: false, nextCursor: { environment: "native", cwd: "/Example/Next" } },
])("reports a partial empty result after the final page: %j", async (page) => {
  const { port, ongoing } = cloudProjectFixture()
  const listing = { groups: [], sourceRoots: [], ...page }
  if (page.partial) ongoing.groups.mockResolvedValue(listing)
  else ongoing.groups.mockResolvedValueOnce(listing)
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  if (page.nextCursor) {
    expect(await screen.findByRole("button", { name: "Load more folders" })).toBeVisible()
    expect(screen.queryByText("Folder discovery is incomplete.")).not.toBeInTheDocument()
  } else {
    expect(await screen.findByText("Folder discovery is incomplete.")).toBeVisible()
    expect(screen.getByRole("button", { name: "Retry folder check" })).toBeEnabled()
  }
  expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  expect(document.querySelector("footer")?.querySelectorAll("p")).toHaveLength(0)
  if (page.nextCursor) {
    let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
    ongoing.groups.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve
        }),
    )
    fireEvent.click(screen.getByRole("button", { name: "Load more folders" }))
    expect(await screen.findByText("Checking folders…")).toBeVisible()
    expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
    await act(async () =>
      finish({
        groups: [projectGroup()],
        sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
        nextCursor: null,
        partial: false,
      }),
    )
    const destination = await screen.findByRole("combobox", {
      name: /Sync destination for Studio/,
    })
    expect(destination).toHaveValue("")
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  }
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps verified folders selectable without a partial discovery warning", async () => {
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
  const destination = await screen.findByRole("combobox", {
    name: /Sync destination for Studio/,
  })
  expect(screen.getByText("1 found")).toBeVisible()
  expect(screen.queryByText("Folder discovery is incomplete.")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Retry folder check" })).not.toBeInTheDocument()
  fireEvent.change(destination, { target: { value: personal.id } })
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("automatically finishes additional native discovery batches", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup({ sessionCount: 7 })
  const { sourceKind, sourcePath } = group.projects[0]!
  const done = {
    groups: [group],
    sourceRoots: [{ sourceKind, path: sourcePath }],
    nextCursor: null,
    partial: false,
  }
  const pending = { ...done, partial: true, retrySamePage: true }
  let finishBatch!: (page: typeof pending) => void
  port.ongoing!.previewGroups = vi.fn(async () => done)
  ongoing.groups
    .mockResolvedValueOnce(pending)
    .mockResolvedValueOnce(pending)
    .mockImplementationOnce(() => new Promise((resolve) => (finishBatch = resolve)))
    .mockResolvedValue(done)
  vi.useFakeTimers()
  try {
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )
    await act(() => vi.advanceTimersByTimeAsync(7_100))
    expect(screen.getByText("Checking more folders…", { exact: true })).toBeVisible()
    expect(screen.getByText("7 sessions")).toBeVisible()
    expect(screen.getByText("1 found")).toBeVisible()
    expect(screen.queryByRole("button", { name: "Check more folders" })).not.toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Retry folder check" })).not.toBeInTheDocument()
    const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
    expect(destination).toBeEnabled()
    const start = screen.getByRole("button", { name: "Start syncing" })
    fireEvent.change(destination, { target: { value: personal.id } })
    expect(destination).toHaveValue(personal.id)
    expect(start).toBeEnabled()
    await act(async () => finishBatch(pending))
    expect(screen.getByText("7 sessions")).toBeVisible()
    expect(screen.getByText("1 found")).toBeVisible()
    expect(screen.getByText("1 folder selected")).toBeVisible()
    expect(screen.queryByText("Checking more folders…")).not.toBeInTheDocument()
    expect(screen.queryByText("More folders may be available.")).not.toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Check more folders" })).not.toBeInTheDocument()
    expect(destination).toHaveValue(personal.id)
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
      null,
      null,
      null,
      null,
    ])
    expect(screen.queryByRole("button", { name: "Retry folder check" })).not.toBeInTheDocument()
    expect(start).toBeEnabled()
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    vi.useRealTimers()
  }
})

it.each([
  { workspace: personal, changed: false },
  { workspace: team, changed: false },
  { workspace: personal, changed: true },
])(
  "starts during discovery only with verified folder bindings ($workspace.name, changed: $changed)",
  async ({ workspace, changed }) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup({ sessionCount: 7 })
    const project = group.projects[0]!
    const otherPath = "/Example/Website"
    const other = projectGroup({
      id: "website",
      label: "Website",
      path: otherPath,
      folderPaths: [otherPath],
      projects: [{ ...project, projectPath: otherPath }],
    })
    const listing = {
      groups: [group, other],
      sourceRoots: [{ sourceKind: project.sourceKind, path: project.sourcePath }],
      nextCursor: null,
      partial: true,
      retrySamePage: true,
    }
    const newPath = "/Example/New Worktree"
    const updated = {
      ...group,
      folderPaths: [...group.folderPaths, newPath],
      projects: [{ ...project, projectPath: newPath }, ...group.projects],
    }
    let finishBatch!: (page: typeof listing) => void
    port.ongoing!.previewGroups = vi.fn(async () => listing)
    port.workspaces = vi.fn(async () => [personal, team])
    ongoing.groups
      .mockResolvedValueOnce(listing)
      .mockResolvedValueOnce(listing)
      .mockImplementationOnce(() => new Promise((resolve) => (finishBatch = resolve)))
      .mockImplementation(() => new Promise(() => {}))
    vi.useFakeTimers()
    try {
      render(
        <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
      )
      await act(() => vi.advanceTimersByTimeAsync(7_100))
      expect(finishBatch).toBeTypeOf("function")
      expect(screen.getByText("Checking more folders…")).toBeVisible()
      const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
      const start = screen.getByRole("button", { name: "Start syncing" })
      fireEvent.change(destination, { target: { value: workspace.id } })
      expect(start).toBeEnabled()
      if (changed) {
        await act(async () => finishBatch({ ...listing, groups: [updated, other] }))
        expect(screen.getByText("Checking more folders…")).toBeVisible()
        expect(start).toBeDisabled()
        fireEvent.click(start)
        expect(ongoing.enable).not.toHaveBeenCalled()
        fireEvent.change(destination, { target: { value: "" } })
        fireEvent.change(destination, { target: { value: workspace.id } })
        expect(start).toBeEnabled()
      }
      await act(async () => fireEvent.click(start))
      expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
        expect.objectContaining({
          destinationId: workspace.id,
          projectChoices: { [group.id]: true },
          projects: (changed ? updated : group).projects,
        }),
      )
      if (!changed) await act(async () => finishBatch(listing))
      expect(ongoing.enable).toHaveBeenCalledOnce()
    } finally {
      vi.useRealTimers()
    }
  },
)

it.each([
  { action: "start", workspace: personal },
  { action: "start", workspace: team },
  { action: "retry", workspace: personal },
])(
  "keeps verified folders usable when the native scan pauses ($action, $workspace.name)",
  async ({ action, workspace }) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup({ sessionCount: 7 })
    const unchecked = projectGroup({ id: "unchecked", captureSupported: false })
    const { sourceKind, sourcePath } = group.projects[0]!
    const listing = {
      groups: [group, unchecked],
      sourceRoots: [{ sourceKind, path: sourcePath }],
      nextCursor: null,
      partial: false,
    }
    const paused = { ...listing, partial: true, retrySamePage: true }
    let recovered = false
    port.ongoing!.previewGroups = vi.fn(async () => listing)
    port.workspaces = vi.fn(async () => [personal, team])
    ongoing.groups.mockImplementation(async () => (recovered ? listing : paused))
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )

    const retry = await screen.findByRole("button", { name: "Check more folders" })
    expect(retry).toHaveClass("text-onboarding-muted", "underline")
    expect(screen.getByText("1 found")).toBeVisible()
    expect(screen.queryByText("More folders may be available.")).not.toBeInTheDocument()
    expect(screen.queryByText("Checking more folders…")).not.toBeInTheDocument()
    expect(screen.getByText("7 sessions")).toBeVisible()
    expect(screen.queryByText(/Calculating count/)).not.toBeInTheDocument()
    const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
    expect(destination).toBeEnabled()
    fireEvent.change(destination, { target: { value: workspace.id } })
    const start = screen.getByRole("button", { name: "Start syncing" })
    expect(start).toBeEnabled()
    expect(ongoing.enable).not.toHaveBeenCalled()
    if (action === "start") {
      fireEvent.click(start)
      await waitFor(() =>
        expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
          expect.objectContaining({
            destinationId: workspace.id,
            projectChoices: { [group.id]: true },
            projects: group.projects,
          }),
        ),
      )
    } else {
      recovered = true
      fireEvent.click(retry)
      await waitFor(() => expect(retry).not.toBeInTheDocument())
      expect(destination).toHaveValue(workspace.id)
      expect(start).toBeEnabled()
      expect(ongoing.enable).not.toHaveBeenCalled()
    }
  },
)

it.each([
  "same folder",
  "opt out",
  "changed folder",
  "changed folder before scan ends",
  "missing folder",
  "partial result without more pages",
  "lost workspace",
])("keeps a destination editable while checking more folders (%s)", async (result) => {
  const { port, ongoing } = cloudProjectFixture()
  const studio = projectGroup({ canOpen: true })
  const archive = projectGroup({
    id: "archive",
    path: "/Example/Archive",
    label: "Archive",
    folderPaths: ["/Example/Archive"],
    projects: [{ ...studio.projects[0]!, projectPath: "/Example/Archive" }],
  })
  const listing = {
    groups: [studio, archive],
    sourceRoots: [
      { sourceKind: studio.projects[0]!.sourceKind, path: studio.projects[0]!.sourcePath },
    ],
    nextCursor: null,
    partial: false,
  }
  const paused = { ...listing, partial: true, retrySamePage: true }
  const incomplete = { ...paused, groups: [archive] }
  let finish!: (page: typeof listing) => void
  const delayedListing = new Promise<typeof listing>((resolve) => (finish = resolve))
  port.ongoing!.previewGroups = vi.fn(async () => listing)
  const openProjectFolder = vi.fn(async () => {})
  port.ongoing!.openProjectFolder = openProjectFolder
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.groups.mockResolvedValue(paused)
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  const retry = await screen.findByRole("button", { name: "Check more folders" })
  const openStudio = { name: /Show in .* – \/Example\/Studio/ }
  expect(screen.getByRole("button", openStudio)).toBeEnabled()
  const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
  const archiveDestination = screen.getByRole("combobox", {
    name: /Sync destination for Archive/,
  })
  const start = screen.getByRole("button", { name: "Start syncing" })
  const lostWorkspace = result === "lost workspace"
  const initialTarget = lostWorkspace ? team.id : personal.id
  fireEvent.change(destination, { target: { value: initialTarget } })
  fireEvent.change(archiveDestination, { target: { value: personal.id } })
  if (lostWorkspace) vi.mocked(port.workspaces!).mockResolvedValue([personal])
  ongoing.groups.mockResolvedValueOnce(incomplete).mockReturnValue(delayedListing)
  fireEvent.click(retry)
  destination.focus()

  expect(await screen.findByText("Checking folder details…")).toBeVisible()
  expect(screen.queryByRole("button", openStudio)).toBeNull()
  if (lostWorkspace) {
    expect(
      screen.getByRole("option", { name: "Selected workspace unavailable" }),
    ).toBeDisabled()
    expect(screen.getByText(/A selected workspace can’t receive uploads/)).toBeVisible()
  }
  expect(destination).toBeEnabled()
  expect(destination).toHaveFocus()
  expect(destination).toHaveValue(initialTarget)
  expect(archiveDestination).toBeEnabled()
  expect(start).toBeDisabled()
  const updatedTarget = lostWorkspace ? personal.id : team.id
  fireEvent.change(destination, { target: { value: updatedTarget } })
  expect(destination).toHaveValue(updatedTarget)
  expect(start).toBeDisabled()
  if (result === "opt out") {
    fireEvent.change(destination, { target: { value: "" } })
    expect(destination).toHaveValue("")
    expect(start).toBeEnabled()
  }
  const newWorktree = "/Example/New Worktree"
  const changedFolder =
    result === "changed folder" || result === "changed folder before scan ends"
  const updatedStudio = changedFolder
    ? {
        ...studio,
        folderPaths: [...studio.folderPaths, newWorktree],
        projects: [...studio.projects, { ...studio.projects[0]!, projectPath: newWorktree }],
      }
    : studio
  const partialWithoutMorePages = result === "partial result without more pages"
  await act(async () =>
    finish({
      ...(result === "changed folder before scan ends" ? paused : listing),
      groups:
        result === "missing folder" || partialWithoutMorePages
          ? [archive]
          : [updatedStudio, archive],
      partial: partialWithoutMorePages || result === "changed folder before scan ends",
    }),
  )
  await waitFor(() =>
    expect(screen.queryByText("Checking folder details…")).not.toBeInTheDocument(),
  )
  if (partialWithoutMorePages) {
    expect(destination).toHaveValue(updatedTarget)
    expect(start).toBeDisabled()
    expect(screen.getByText("Folder details need refresh")).toBeVisible()
    expect(screen.getByText(/Selected folders need another check/)).toBeVisible()
    expect(screen.queryByRole("button", openStudio)).toBeNull()
    ongoing.groups.mockResolvedValue(listing)
    fireEvent.click(await screen.findByRole("button", { name: "Retry folder check" }))
    await waitFor(() => expect(start).toBeEnabled())
    expect(destination).toHaveValue(updatedTarget)
    expect(screen.getByRole("button", openStudio)).toBeEnabled()
  }
  if (result === "missing folder") {
    expect(screen.getByText("Folder unavailable for sync")).toBeVisible()
    expect(screen.queryByText("Calculating count..")).toBeNull()
    expect(screen.queryByText("Could not check uploads for some folders.")).toBeNull()
    expect(destination).not.toBeInTheDocument()
    expect(screen.queryByRole("button", openStudio)).toBeNull()
  } else {
    expect(destination).toBeEnabled()
    if (!partialWithoutMorePages) expect(destination).toHaveFocus()
    expect(destination).toHaveValue(changedFolder || result === "opt out" ? "" : updatedTarget)
    fireEvent.click(screen.getByRole("button", openStudio))
    expect(openProjectFolder).toHaveBeenCalledWith(expect.anything(), studio.id)
  }
  if (changedFolder) {
    if (result === "changed folder before scan ends")
      expect(await screen.findByRole("button", { name: "Check more folders" })).toBeEnabled()
    expect(screen.getByText("Folder changed. Choose a destination again.")).toBeVisible()
    fireEvent.change(destination, { target: { value: updatedTarget } })
    expect(destination).toHaveValue(updatedTarget)
    expect(screen.queryByText("Folder changed. Choose a destination again.")).toBeNull()
  }
  expect(start).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("starts verified Team folders while an unselected folder still needs refresh", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const studio = projectGroup()
  const siblingFolder = (id: string, label: string) => {
    const path = `/Example/${label}`
    return projectGroup({
      id,
      label,
      path,
      folderPaths: [path],
      projects: [{ ...studio.projects[0]!, projectPath: path }],
    })
  }
  const website = siblingFolder("website", "Website")
  const archive = siblingFolder("archive", "Archive")
  const listing = {
    groups: [studio, website, archive],
    sourceRoots: [
      { sourceKind: studio.projects[0]!.sourceKind, path: studio.projects[0]!.sourcePath },
    ],
    nextCursor: null,
    partial: true,
    retrySamePage: true,
  }
  port.ongoing!.previewGroups = vi.fn(async () => listing)
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.groups.mockResolvedValue(listing)
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const retry = await screen.findByRole("button", { name: "Check more folders" })
  for (const label of ["Studio", "Website"]) {
    fireEvent.change(
      screen.getByRole("combobox", { name: new RegExp(`Sync destination for ${label}`) }),
      { target: { value: team.id } },
    )
  }
  ongoing.groups.mockResolvedValue({ ...listing, groups: [studio, website] })
  fireEvent.click(retry)
  expect(await screen.findByText("Folder details need refresh")).toBeVisible()
  expect(screen.getByRole("combobox", { name: /Sync destination for Archive/ })).toHaveValue("")
  expect(screen.getByText("2 folders selected")).toBeVisible()
  expect(screen.queryByText(/Selected folders need another check/)).toBeNull()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeEnabled()
  fireEvent.click(start)
  await waitFor(() =>
    expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({
        destinationId: team.id,
        projectChoices: { studio: true, website: true },
        projects: expect.arrayContaining([...studio.projects, ...website.projects]),
      }),
    ),
  )
  expect(ongoing.enable.mock.calls[0]?.[0].projects).toHaveLength(
    studio.projects.length + website.projects.length,
  )
})

it("explains when the selected Team needs its saved folders confirmed", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.status.mockResolvedValue(
    ongoingStatus({
      teamStatuses: [
        ongoingStatus({
          status: "ready",
          destinationId: team.id,
          consentVersion: "desktop-project-sync-v1",
          folderConfirmationRequired: true,
          savedFolders: [{ groupId: "existing", path: "/Example/Existing" }],
        }),
      ],
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const destination = await choosePersonalDestination()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeEnabled()
  fireEvent.change(destination, { target: { value: team.id } })
  expect(screen.getByText(/Review saved folders for the selected Team/)).toBeVisible()
  expect(start).toBeDisabled()
  fireEvent.change(destination, { target: { value: personal.id } })
  expect(start).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("explains an unreadable saved upload status and retries before starting", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.status.mockResolvedValue(
    ongoingStatus({ storageKnown: false, status: "route_denied" }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const destination = await choosePersonalDestination()
  expect(screen.getByText("Couldn’t check saved uploads.")).toBeVisible()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeDisabled()
  ongoing.status.mockResolvedValue(ongoingStatus())
  fireEvent.click(screen.getByRole("button", { name: "Retry folder check" }))
  await waitFor(() => expect(start).toBeEnabled())
  expect(destination).toHaveValue(personal.id)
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
  const message = await screen.findByText("Checking folders…")
  expect(message).toBeVisible()
  expect(message.closest('[role="status"]')).not.toBeNull()
  expect(screen.getAllByText(/checking folders/i)).toEqual([message])
  expect(document.querySelector("#cloud-folder-status")).toHaveTextContent(/^0 found$/)
  expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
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
    await screen.findByText("No selectable folders found in your available sessions."),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("retries a transient folder read without flashing an error or an empty list", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockRejectedValueOnce(new Error("Synthetic discovery failure"))
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  await screen.findByText("Checking folders…")
  expect(screen.queryByText(/could not check your session folders/i)).not.toBeInTheDocument()
  expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toHaveValue("")
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.groups).toHaveBeenCalledTimes(2)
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
  vi.mocked(port.read).mockResolvedValue(healthy)
  act(() => emit({ setupError: "Synthetic setup failure" }))
  expect(screen.queryByText("Synthetic setup failure")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(ongoing.groups).toHaveBeenCalledOnce()
  await act(async () =>
    finish({
      groups: [],
      sourceRoots: [],
      nextCursor: null,
      partial: false,
    }),
  )
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toHaveValue("")
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
  expect(ongoing.groups).toHaveBeenCalledTimes(2)
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("explains unqualified folders after a complete check without offering another read", async () => {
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
  expect(await screen.findByText("Could not check uploads for some folders.")).toBeVisible()
  expect(screen.getAllByText("Could not check uploads for some folders.")).toHaveLength(1)
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(document.querySelector("footer")?.querySelectorAll("p")).toHaveLength(0)
})
