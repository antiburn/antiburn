import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import { afterEach, expect, test, vi } from "vitest"
import type { CloudSnapshot } from "../lib/cloud"
import { DeviceAccessUpdate } from "./DeviceAccessUpdate"

afterEach(cleanup)

const connection: CloudSnapshot = {
  authEnabled: true,
  dashboardAvailable: true,
  accessUpdateAvailable: true,
  captureEnabled: true,
  syncEnabled: false,
  status: "signed_in",
  identity: { id: "synthetic-account", login: "Example" },
  draft: { screen: "identity", folders: [] },
}

test("requests the release access update once", () => {
  const update = vi.fn(async () => true)
  render(
    <DeviceAccessUpdate value={connection} busy={false} update={update} cancel={vi.fn()} />,
  )
  fireEvent.click(screen.getByRole("button", { name: "Update device access" }))
  expect(update).toHaveBeenCalledExactlyOnceWith("required")
})

test("hides the update when the release actions are already present", () => {
  render(
    <DeviceAccessUpdate
      value={{ ...connection, accessUpdateAvailable: false }}
      busy={false}
      update={vi.fn()}
      cancel={vi.fn()}
    />,
  )
  expect(
    screen.queryByRole("button", {
      name: "Update device access",
    }),
  ).toBeNull()
})

test("keeps the current connection visible while access is pending or denied", () => {
  const update = vi.fn()
  const cancel = vi.fn()
  const { rerender } = render(
    <DeviceAccessUpdate
      value={{ ...connection, accessUpdate: "waiting" }}
      busy={false}
      update={update}
      cancel={cancel}
    />,
  )
  expect(screen.getByRole("status")).toHaveTextContent("Your current connection stays active.")
  fireEvent.click(screen.getByRole("button", { name: "Cancel access update" }))
  expect(cancel).toHaveBeenCalledOnce()
  rerender(
    <DeviceAccessUpdate
      value={{ ...connection, accessUpdate: "denied" }}
      busy={false}
      update={update}
      cancel={cancel}
    />,
  )
  expect(screen.getByRole("status")).toHaveTextContent("Device access did not change.")
  expect(screen.getByRole("button", { name: "Update device access" })).toBeEnabled()
})

test.each([false, true])("keeps focus with its owner during access approval (%s)", (leave) => {
  const view = (value: CloudSnapshot, busy: boolean) => (
    <>
      <DeviceAccessUpdate value={value} busy={busy} update={vi.fn()} cancel={vi.fn()} />
      <button type="button">Another setting</button>
    </>
  )
  const { rerender } = render(view(connection, false))
  const update = screen.getByRole("button", { name: "Update device access" })
  const other = screen.getByRole("button", { name: "Another setting" })
  update.focus()
  fireEvent.click(update)
  rerender(view(connection, true))
  expect(update).toHaveFocus()
  if (leave) {
    other.focus()
    window.dispatchEvent(new Event("blur"))
  }
  rerender(view({ ...connection, accessUpdate: "waiting" }, false))
  expect(screen.getByRole("button", { name: "Cancel access update" })).toBe(update)
  expect(leave ? other : update).toHaveFocus()
})
