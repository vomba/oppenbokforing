import { cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { MemoryRouter } from "react-router-dom"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import fSkattFixture from "../../fixtures/golden-scenarios/f-skatt-business.json"
import { LocaleProvider } from "../context/LocaleContext"
import { WorkspaceProvider } from "../context/WorkspaceContext"
import type { AppError } from "../lib/bindings"
import { OnboardingPage } from "./OnboardingPage"

const { workspaceSettingsFixture, profileNotFoundError, navigate } = vi.hoisted(() => {
  const workspaceSettingsFixture = {
    id: "settings-1",
    locale: "sv",
    updaterEnabled: false,
    defaultExportDirectory: null,
    defaultBackupDirectory: null,
    dashboardTourCompleted: false,
    simpleMode: true,
  }

  function profileNotFoundError(field: string): AppError {
    return {
      code: "validation_error",
      message: "not found",
      details: [{ field, message: "not found", code: "invalid_value" }],
    }
  }

  return { workspaceSettingsFixture, profileNotFoundError, navigate: vi.fn() }
})

const workspace = {
  id: "ws-1",
  name: "Testfirma",
  dataDir: "/tmp/data",
  databasePath: "/tmp/workspace.sqlite",
}
let activeWorkspace = workspace

vi.mock("../context/WorkspaceContext", async () => {
  const actual = await vi.importActual<typeof import("../context/WorkspaceContext")>(
    "../context/WorkspaceContext",
  )
  return {
    ...actual,
    useWorkspace: () => ({
      workspace: activeWorkspace,
      setWorkspace: vi.fn(),
    }),
  }
})

vi.mock("react-router-dom", async () => {
  const actual = await vi.importActual<typeof import("react-router-dom")>("react-router-dom")
  return {
    ...actual,
    useNavigate: () => navigate,
  }
})

vi.mock("../lib/commands", () => ({
  ruleVersionGet: vi.fn().mockResolvedValue({
    taxYear: 2026,
    sourceUrl: "https://example.com/rules",
  }),
  businessProfileGetCurrent: vi.fn().mockRejectedValue(profileNotFoundError("businessProfile")),
  taxProfileGetCurrent: vi.fn().mockRejectedValue(profileNotFoundError("taxProfile")),
  vatProfileGetCurrent: vi.fn().mockRejectedValue(profileNotFoundError("vatProfile")),
  onboardingProfilesSave: vi.fn().mockResolvedValue({}),
  workspaceSettingsSave: vi.fn().mockResolvedValue(workspaceSettingsFixture),
  complianceProfileCheck: vi.fn().mockResolvedValue({
    scenarioIds: ["vat-exempt-below-threshold"],
    passed: true,
    outcomes: {
      "vat-exempt-below-threshold": {
        mustChargeVat: false,
        mustRegisterForVat: false,
        invoiceMustStateVatExemption: true,
      },
    },
    ruleYear: 2026,
  }),
}))

function OnboardingTestApp() {
  return (
    <MemoryRouter>
      <WorkspaceProvider>
        <LocaleProvider initialLocale="sv">
          <OnboardingPage />
        </LocaleProvider>
      </WorkspaceProvider>
    </MemoryRouter>
  )
}

function renderOnboarding() {
  return render(<OnboardingTestApp />)
}

afterEach(() => {
  cleanup()
  activeWorkspace = workspace
})

beforeEach(async () => {
  navigate.mockClear()
  const commands = await import("../lib/commands")
  vi.mocked(commands.businessProfileGetCurrent).mockClear()
  vi.mocked(commands.taxProfileGetCurrent).mockClear()
  vi.mocked(commands.vatProfileGetCurrent).mockClear()
  vi.mocked(commands.businessProfileGetCurrent).mockRejectedValue(
    profileNotFoundError("businessProfile"),
  )
  vi.mocked(commands.taxProfileGetCurrent).mockRejectedValue(profileNotFoundError("taxProfile"))
  vi.mocked(commands.vatProfileGetCurrent).mockRejectedValue(profileNotFoundError("vatProfile"))
  vi.mocked(commands.workspaceSettingsSave).mockResolvedValue({
    ...workspaceSettingsFixture,
    locale: "sv",
  })
})

describe("OnboardingPage", () => {
  it.each([true, false, "method-blocked"] as const)(
    "registered F-skatt with zero salary navigates only when saved compliance passes (%s)",
    async (passed) => {
      const user = userEvent.setup()
      const commands = await import("../lib/commands")
      const business = {
        id: "bp-1",
        businessName: "Synthetic F-skatt",
        ownerName: "Synthetic Owner",
        residencyCountry: "SE",
        sniCode: null,
      }
      const tax = {
        id: "tp-1",
        taxStatus: "f_skatt",
        expectedBusinessProfitMinor: 18_000_000,
        expectedSalaryIncomeMinor: 0,
        activeRuleYear: 2026,
      }
      const vat = {
        id: "vp-1",
        vatStatus: "registered",
        reportingPeriod: "yearly",
        accountingMethod: "invoice_method",
        voluntaryRegistrationDate: null,
        vatFilingDeadlineRegime: "annual_may_12",
      }
      const compliance = {
        scenarioIds: ["f-skatt-business"],
        passed: true,
        outcomes: { "f-skatt-business": fSkattFixture.expected },
        ruleYear: 2026,
      }
      vi.mocked(commands.businessProfileGetCurrent).mockResolvedValue(business)
      vi.mocked(commands.taxProfileGetCurrent).mockResolvedValue(tax)
      vi.mocked(commands.vatProfileGetCurrent).mockResolvedValue(vat)
      vi.mocked(commands.complianceProfileCheck).mockResolvedValueOnce(compliance)
      if (passed === "method-blocked") {
        vi.mocked(commands.onboardingProfilesSave).mockRejectedValueOnce({
          code: "validation_error",
          message: "English method diagnostic",
          details: [{ code: "accounting_method_posting_frozen", field: "accountingMethod", message: "Invalid value" }],
        })
      } else {
        vi.mocked(commands.onboardingProfilesSave).mockResolvedValueOnce({
          business,
          tax,
          vat,
          compliance: { ...compliance, passed },
        })
      }

      renderOnboarding()
      await waitFor(() => expect(screen.getByRole("button", { name: "Granska" })).toBeEnabled())
      await user.click(screen.getByRole("button", { name: "Granska" }))
      await waitFor(() => expect(screen.getByRole("button", { name: "Spara ändringar" })).toBeEnabled())
      await user.click(screen.getByRole("button", { name: "Spara ändringar" }))
      if (passed === "method-blocked") {
        expect(await screen.findByText(/Bokföringsmetoden kan inte ändras i vanliga inställningar/)).toBeInTheDocument()
        expect(navigate).not.toHaveBeenCalled()
        return
      }
      await waitFor(() => {
        expect(screen.getByText(passed
          ? "Profiler sparade. Kontroller godkända."
          : "Profiler sparade — granska kontroller innan fakturering.",
        )).toBeInTheDocument()
      })
      expect(commands.onboardingProfilesSave).toHaveBeenLastCalledWith(expect.objectContaining({
        tax: expect.objectContaining({ taxStatus: "f_skatt", expectedSalaryIncomeMinor: 0 }),
        vat: expect.objectContaining({
          vatStatus: "registered",
          reportingPeriod: "yearly",
          accountingMethod: "invoice_method",
          vatFilingDeadlineRegime: "annual_may_12",
        }),
      }))
      if (passed) {
        expect(navigate).toHaveBeenCalledWith("/dashboard")
      } else {
        // Even a passing preview/outcomes must not override a false backend result.
        expect(navigate).not.toHaveBeenCalled()
      }
      expect(screen.queryByText(
        "FA-skatt kräver separat planering för lön och firma.",
      )).not.toBeInTheDocument()
      expect(screen.queryByText(
        "Skatteplanering behöver din förväntade lön.",
      )).not.toBeInTheDocument()
    },
  )

  it("disables later wizard steps until business details are complete", async () => {
    renderOnboarding()
    await waitFor(() => {
      expect(screen.getByRole("textbox", { name: "Företagsnamn på fakturor" })).toBeEnabled()
    })
    expect(screen.getByRole("button", { name: "Moms" })).toBeDisabled()
    expect(screen.getByRole("button", { name: "Granska" })).toBeDisabled()
  })

  it.each(["Skatt", "Moms"])("disables visible %s fields while switching workspaces", async (step) => {
    const user = userEvent.setup()
    const commands = await import("../lib/commands")
    const view = renderOnboarding()
    const company = await screen.findByRole("textbox", { name: "Företagsnamn på fakturor" })
    await waitFor(() => expect(company).toBeEnabled())
    await user.clear(company)
    await user.type(company, "Testfirma AB")
    await user.type(screen.getByRole("textbox", { name: "Ägarens namn" }), "Test Ägare")
    await user.click(screen.getByRole("button", { name: step }))
    const selectors = screen.getAllByRole("combobox").filter((field) =>
      field.getAttribute("aria-label") !== "Språk",
    )
    expect(selectors.length).toBeGreaterThan(0)
    for (const field of selectors) expect(field).toBeEnabled()

    vi.mocked(commands.businessProfileGetCurrent).mockImplementationOnce(() => new Promise(() => {}))
    activeWorkspace = { ...workspace, id: "ws-2", name: "Annan testfirma" }
    view.rerender(<OnboardingTestApp />)

    for (const field of selectors) expect(field).toBeDisabled()
  })

  it("loads saved profiles when editing business details", async () => {
    const commands = await import("../lib/commands")
    vi.mocked(commands.businessProfileGetCurrent).mockResolvedValue({
      id: "bp-1",
      businessName: "Konsult AB",
      ownerName: "Anna",
      residencyCountry: "SE",
      sniCode: "62010",
    })
    vi.mocked(commands.taxProfileGetCurrent).mockResolvedValue({
      id: "tp-1",
      taxStatus: "f_skatt",
      expectedBusinessProfitMinor: 0,
      expectedSalaryIncomeMinor: 0,
      activeRuleYear: 2026,
    })
    vi.mocked(commands.vatProfileGetCurrent).mockResolvedValue({
      id: "vp-1",
      vatStatus: "exempt_low_turnover",
      reportingPeriod: "quarterly",
      accountingMethod: "invoice_method",
      voluntaryRegistrationDate: null,
      vatFilingDeadlineRegime: null,
    })

    renderOnboarding()

    await waitFor(() => {
      expect(screen.getByRole("heading", { name: "Uppdatera företagsuppgifter" })).toBeInTheDocument()
    })
    expect(screen.getByRole("textbox", { name: "Företagsnamn på fakturor" })).toHaveValue("Konsult AB")
    expect(screen.getByRole("textbox", { name: "Ägarens namn" })).toHaveValue("Anna")
  })

  it("blocks editing when profile loading fails", async () => {
    const commands = await import("../lib/commands")
    vi.mocked(commands.businessProfileGetCurrent).mockRejectedValue({
      code: "storage_error",
      message: "Database failed",
    })

    renderOnboarding()

    await waitFor(() => {
      expect(
        screen.getByText(/Kunde inte ladda sparade uppgifter/i),
      ).toBeInTheDocument()
    })
    expect(screen.getByRole("button", { name: "Fortsätt" })).toBeDisabled()
  })

  it("does not reload profiles when locale changes", async () => {
    const user = userEvent.setup()
    const commands = await import("../lib/commands")
    vi.mocked(commands.businessProfileGetCurrent).mockResolvedValue({
      id: "bp-1",
      businessName: "Konsult AB",
      ownerName: "Anna",
      residencyCountry: "SE",
      sniCode: "62010",
    })
    vi.mocked(commands.taxProfileGetCurrent).mockResolvedValue({
      id: "tp-1",
      taxStatus: "f_skatt",
      expectedBusinessProfitMinor: 0,
      expectedSalaryIncomeMinor: 0,
      activeRuleYear: 2026,
    })
    vi.mocked(commands.vatProfileGetCurrent).mockResolvedValue({
      id: "vp-1",
      vatStatus: "exempt_low_turnover",
      reportingPeriod: "quarterly",
      accountingMethod: "invoice_method",
      voluntaryRegistrationDate: null,
      vatFilingDeadlineRegime: null,
    })

    renderOnboarding()

    await waitFor(() => {
      expect(commands.businessProfileGetCurrent).toHaveBeenCalledTimes(1)
    })

    await user.selectOptions(screen.getByRole("combobox", { name: "Språk" }), "en")

    await waitFor(() => {
      expect(screen.getByRole("combobox", { name: "Language" })).toBeInTheDocument()
    })
    expect(commands.businessProfileGetCurrent).toHaveBeenCalledTimes(1)
    expect(screen.getByRole("textbox", { name: "Business name on invoices" })).toHaveValue(
      "Konsult AB",
    )
  })


  it("opens the VAT step from a tax-task query when saved prerequisites permit it", async () => {
    const commands = await import("../lib/commands")
    vi.mocked(commands.businessProfileGetCurrent).mockResolvedValue({
      id: "bp-1",
      businessName: "Konsult AB",
      ownerName: "Anna",
      residencyCountry: "SE",
      sniCode: "62010",
    })
    vi.mocked(commands.taxProfileGetCurrent).mockResolvedValue({
      id: "tp-1",
      taxStatus: "f_skatt",
      expectedBusinessProfitMinor: 0,
      expectedSalaryIncomeMinor: 0,
      activeRuleYear: 2026,
    })
    vi.mocked(commands.vatProfileGetCurrent).mockResolvedValue({
      id: "vp-1",
      vatStatus: "exempt_low_turnover",
      reportingPeriod: "quarterly",
      accountingMethod: "invoice_method",
      voluntaryRegistrationDate: null,
      vatFilingDeadlineRegime: null,
    })

    render(
      <MemoryRouter initialEntries={["/onboarding?step=vat"]}>
        <WorkspaceProvider>
          <LocaleProvider initialLocale="sv">
            <OnboardingPage />
          </LocaleProvider>
        </WorkspaceProvider>
      </MemoryRouter>,
    )

    await waitFor(() => {
      expect(screen.getByRole("combobox", { name: "Momsstatus" })).toBeInTheDocument()
    })
  })
  it("switches onboarding language and persists workspace locale", async () => {
    const user = userEvent.setup()
    const commands = await import("../lib/commands")

    renderOnboarding()

    await waitFor(() => {
      expect(screen.getByRole("heading", { name: "Ställ in ditt företag" })).toBeInTheDocument()
    })

    await user.selectOptions(screen.getByRole("combobox", { name: "Språk" }), "en")

    await waitFor(() => {
      expect(commands.workspaceSettingsSave).toHaveBeenCalledWith(
        expect.objectContaining({ locale: "en" }),
      )
    })
    expect(screen.getByRole("combobox", { name: "Language" })).toBeInTheDocument()
    expect(screen.getByRole("heading", { name: "Set up your business" })).toBeInTheDocument()
  })

  it("previews compliance on the review step", async () => {
    const user = userEvent.setup()
    const commands = await import("../lib/commands")

    renderOnboarding()

    await waitFor(() => {
      expect(screen.getByRole("textbox", { name: "Företagsnamn på fakturor" })).toBeEnabled()
    })

    await user.type(screen.getByRole("textbox", { name: "Företagsnamn på fakturor" }), "Test AB")
    await user.type(screen.getByRole("textbox", { name: "Ägarens namn" }), "Anna")
    await user.click(screen.getByRole("button", { name: "Fortsätt" }))
    await user.click(screen.getByRole("button", { name: "Fortsätt" }))
    await user.click(screen.getByRole("button", { name: "Fortsätt" }))

    await waitFor(() => {
      expect(commands.complianceProfileCheck).toHaveBeenCalled()
    })
    expect(screen.getByRole("heading", { name: "Granska och spara" })).toBeInTheDocument()
  })

  it("reviews every persisted planning and voluntary VAT decision and edits the VAT step", async () => {
    const user = userEvent.setup()
    const commands = await import("../lib/commands")
    vi.mocked(commands.businessProfileGetCurrent).mockResolvedValue({
      id: "bp-1",
      businessName: "Konsult AB",
      ownerName: "Anna",
      residencyCountry: "SE",
      sniCode: "62010",
    })
    vi.mocked(commands.taxProfileGetCurrent).mockResolvedValue({
      id: "tp-1",
      taxStatus: "planning",
      expectedBusinessProfitMinor: 120_000_00,
      expectedSalaryIncomeMinor: 48_000_50,
      activeRuleYear: 2026,
    })
    vi.mocked(commands.vatProfileGetCurrent).mockResolvedValue({
      id: "vp-1",
      vatStatus: "voluntary_registered",
      reportingPeriod: "quarterly",
      accountingMethod: "cash_method",
      voluntaryRegistrationDate: "2026-01-01",
      vatFilingDeadlineRegime: null,
    })

    renderOnboarding()

    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Granska" })).toBeEnabled()
    })
    await user.click(screen.getByRole("button", { name: "Granska" }))

    expect(screen.getByText("Planering")).toBeInTheDocument()
    expect(screen.getByText("Momsregistrerad frivilligt")).toBeInTheDocument()
    expect(screen.getByText("48000,50")).toBeInTheDocument()
    expect(screen.getByText("120000")).toBeInTheDocument()
    expect(screen.getByText("2026-01-01")).toBeInTheDocument()
    expect(screen.getByText(/Inget deklarationsdatum är valt/i)).toBeInTheDocument()

    await user.click(screen.getByRole("button", { name: "Redigera momsprofil" }))

    expect(screen.getByRole("combobox", { name: "Momsstatus" })).toHaveValue(
      "voluntary_registered",
    )
    expect(
      screen.getByRole("combobox", {
        name: "Vilket schema för momsens förfallodag visar Skatteverket för dig?",
      }),
    ).toHaveValue("")
    expect(screen.getByLabelText("Datum för frivillig momsregistrering")).toHaveValue(
      "2026-01-01",
    )
  })

  it("explains F-skatt on invoices when FA-skatt is selected", async () => {
    const user = userEvent.setup()

    renderOnboarding()

    await waitFor(() => {
      expect(screen.getByRole("textbox", { name: "Företagsnamn på fakturor" })).toBeEnabled()
    })

    await user.type(screen.getByRole("textbox", { name: "Företagsnamn på fakturor" }), "Test AB")
    await user.type(screen.getByRole("textbox", { name: "Ägarens namn" }), "Anna")
    await user.click(screen.getByRole("button", { name: "Fortsätt" }))
    await user.selectOptions(screen.getByDisplayValue("F-skatt"), "fa_skatt")

    expect(
      screen.getByText(/På fakturor till kunder ska det stå Godkänd för F-skatt/i),
    ).toBeInTheDocument()
  })
})
