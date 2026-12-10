import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import { MemoryRouter } from "react-router-dom"
import { describe, expect, it, vi } from "vitest"
import { LocaleProvider } from "../context/LocaleContext"
import { SimpleModeProvider } from "../context/SimpleModeContext"
import { WorkspaceProvider } from "../context/WorkspaceContext"
import { sieExportCreate, workspaceSettingsGet, workspaceSettingsSave } from "../lib/commands"
import { pickDirectory } from "../lib/dialogs"
import { SettingsPage } from "./SettingsPage"

const workspace = {
  id: "ws-1",
  name: "Testfirma",
  dataDir: "/tmp/data",
  databasePath: "/tmp/workspace.sqlite",
}

vi.mock("../context/WorkspaceContext", async () => {
  const actual = await vi.importActual<typeof import("../context/WorkspaceContext")>(
    "../context/WorkspaceContext",
  )
  return {
    ...actual,
    useWorkspace: () => ({
      workspace,
      setWorkspace: vi.fn(),
    }),
  }
})

vi.mock("../components/AppSidebar", () => ({
  AppSidebar: () => <nav aria-label="sidebar" />,
}))

vi.mock("../lib/commands", () => ({
  appErrorMessage: (_error: unknown, fallback: string) => fallback,
  accountantPackageExportCreate: vi.fn(),
  accountantPackageImportValidate: vi.fn(),
  integrationStatusGet: vi.fn().mockResolvedValue(null),
  sieExportCreate: vi.fn(),
  taxProfileGetCurrent: vi.fn().mockResolvedValue({ activeRuleYear: 2026 }),
  workspaceSettingsGet: vi.fn().mockResolvedValue({
    id: "settings-1",
    locale: "sv",
    updaterEnabled: false,
    defaultExportDirectory: null,
    defaultBackupDirectory: null,
    dashboardTourCompleted: true,
    simpleMode: false,
  }),
  workspaceSettingsSave: vi.fn().mockImplementation(async (input) => ({
    id: "settings-1",
    locale: "sv",
    updaterEnabled: false,
    defaultExportDirectory: null,
    defaultBackupDirectory: null,
    dashboardTourCompleted: true,
    simpleMode: input.simpleMode ?? false,
  })),
}))

vi.mock("../lib/dialogs", () => ({
  fileNameFromPath: (path: string) => path,
  pickDirectory: vi.fn(),
  pickOpenFile: vi.fn(),
}))

function renderSettings() {
  return render(
    <MemoryRouter>
      <WorkspaceProvider>
        <LocaleProvider initialLocale="sv">
          <SimpleModeProvider>
            <SettingsPage />
          </SimpleModeProvider>
        </LocaleProvider>
      </WorkspaceProvider>
    </MemoryRouter>,
  )
}

describe("SettingsPage", () => {
  it("shows workspace database and data directory paths when advanced mode is on", async () => {
    renderSettings()
    await waitFor(() => {
      expect(screen.getByText("/tmp/workspace.sqlite")).toBeInTheDocument()
      expect(screen.getByText("/tmp/data")).toBeInTheDocument()
    })
  })

  it.each([
    ["sie_export_unverified", "ursprungliga SIE-filen kunde inte verifieras", false],
    ["sie_export_destination_conflict", "redan en annan fil med samma namn", true],
    ["sie_export_destination_unavailable", "Den ursprungliga exporten sparades", true],
  ] as const)("handles %s without silently starting a new export", async (code, message, sameKey) => {
    const exportSie = vi.mocked(sieExportCreate)
    exportSie.mockReset()
    exportSie.mockRejectedValueOnce({ code }).mockResolvedValueOnce({
      exportPath: "/tmp/other/export.se",
      fiscalYear: 2026,
      voucherCount: 1,
      accountCount: 3,
    })
    const picker = vi.mocked(pickDirectory)
    picker.mockReset()
    if (sameKey) {
      vi.mocked(workspaceSettingsGet).mockResolvedValueOnce({
        id: "settings-1",
        locale: "sv",
        updaterEnabled: false,
        defaultExportDirectory: "/tmp/first",
        defaultBackupDirectory: null,
        dashboardTourCompleted: true,
        simpleMode: false,
      })
    } else {
      picker.mockResolvedValueOnce("/tmp/first")
    }
    picker.mockResolvedValueOnce("/tmp/other")
    renderSettings()
    if (sameKey) {
      expect(await screen.findByDisplayValue("/tmp/first")).toBeInTheDocument()
    }
    const button = await screen.findByRole("button", { name: "Exportera SIE (typ 4)" })
    fireEvent.click(button)
    expect(await screen.findByText(new RegExp(message))).toBeInTheDocument()
    expect(exportSie).toHaveBeenCalledTimes(1)
    fireEvent.click(button)
    expect(await screen.findByText(/\/tmp\/other\/export\.se/)).toBeInTheDocument()
    expect(exportSie).toHaveBeenCalledTimes(2)
    const [first, second] = exportSie.mock.calls
    expect(first[0].exportDirectory).toBe("/tmp/first")
    expect(second[0].exportDirectory).toBe("/tmp/other")
    expect(second[0].idempotencyKey === first[0].idempotencyKey).toBe(sameKey)
  })

  it("persists simple mode when the toggle changes", async () => {
    renderSettings()

    await waitFor(() => {
      expect(screen.getByRole("checkbox", { name: "Behåll enkelt läge" })).toBeInTheDocument()
    })

    fireEvent.click(screen.getByRole("checkbox", { name: "Behåll enkelt läge" }))

    await waitFor(() => {
      expect(workspaceSettingsSave).toHaveBeenCalledWith(
        expect.objectContaining({ simpleMode: true }),
      )
    })
  })
})
