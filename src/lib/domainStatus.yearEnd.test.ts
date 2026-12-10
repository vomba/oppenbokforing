import { describe, expect, it } from "vitest"
import { yearEndReadinessDestination, yearEndReadinessLabel } from "./domainStatus"

describe("year-end checklist labels", () => {
  it.each([
    ["fiscal_year_open", "Fiscal year is open", "Räkenskapsåret är öppet"],
    ["k1_allowed", "K1 simplified annual accounts are allowed", "Förenklat årsbokslut enligt K1 är tillåtet"],
    ["year_end_package_present", "Year-end package exists", "Bokslutspaket finns"],
    ["year_end_package_draft", "Year-end package is a draft", "Bokslutspaketet är ett utkast"],
    ["ne_draft_present", "NE draft exists", "NE-utkast finns"],
  ] as const)("localizes %s", (code, english, swedish) => {
    expect(yearEndReadinessLabel("en", code)).toBe(english)
    expect(yearEndReadinessLabel("sv", code)).toBe(swedish)
  })

  it.each(["2026", "2026-Q3", "2026-M12"])("identifies VAT period %s and links to VAT", (period) => {
    const code = `vat_period_${period}`
    expect(yearEndReadinessLabel("en", code)).toBe(`VAT return approved for ${period}`)
    expect(yearEndReadinessLabel("sv", code)).toBe(`Momsunderlaget för ${period} är godkänt`)
    expect(yearEndReadinessDestination(code)).toBe("/vat")
  })

  it("keeps an unknown requirement distinct from a known VAT period", () => {
    const code = "vat_period_unknown"
    expect(yearEndReadinessLabel("sv", code)).toBe("Ett krav för bokslutet behöver granskas.")
    expect(yearEndReadinessDestination(code)).toBeNull()
  })
})
