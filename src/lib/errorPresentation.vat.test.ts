import { describe, expect, it } from "vitest"
import { t } from "../i18n"
import { presentAppError } from "./errorPresentation"

const messages = {
  en: {
    rejection: "New VAT approvals are unavailable: VAT preparation coverage has not been independently validated. Existing VAT history remains readable and exportable. Submit to Skatteverket outside the app.",
    status: "VAT drafts are unvalidated. New approvals are unavailable; existing VAT history remains readable and exportable.",
    help: "Inspect VAT drafts and existing history. New approvals are unavailable because VAT preparation coverage has not been independently validated. Historical approved returns remain exportable; approval or export is not proof of submission to Skatteverket.",
    consequence: "New VAT approvals are unavailable. This action cannot approve or lock a new period. Existing VAT history remains readable and exportable; submit to Skatteverket outside the app.",
  },
  sv: {
    rejection: "Nya momsgodkännanden är inte tillgängliga: stödet för att förbereda momsdeklarationer har inte validerats oberoende. Befintlig momshistorik kan fortfarande läsas och exporteras. Lämna in till Skatteverket utanför appen.",
    status: "Momsutkast är inte validerade. Nya godkännanden är inte tillgängliga; befintlig momshistorik kan fortfarande läsas och exporteras.",
    help: "Granska momsutkast och befintlig historik. Nya godkännanden är inte tillgängliga eftersom stödet för att förbereda momsdeklarationer inte har validerats oberoende. Historiska godkända deklarationer kan fortfarande exporteras; godkännande eller export är inte bevis på inlämning till Skatteverket.",
    consequence: "Nya momsgodkännanden är inte tillgängliga. Den här åtgärden kan inte godkänna eller låsa en ny period. Befintlig momshistorik kan fortfarande läsas och exporteras; lämna in till Skatteverket utanför appen.",
  },
} as const

describe("unsupported VAT preparation", () => {
  it.each(["en", "sv"] as const)("localizes the top-level rejection in %s without exposing backend diagnostics", (locale) => {
    expect(presentAppError({
      code: "vat_preparation_unsupported",
      message: "Backend diagnostic text",
      details: null,
    }, "Generic fallback", locale)).toBe(messages[locale].rejection)
  })

  it.each(["en", "sv"] as const)("does not promise new approvals in %s status, help or review copy", (locale) => {
    expect(t(locale, "vat.status")).toBe(messages[locale].status)
    expect(t(locale, "help.vat.returns")).toBe(messages[locale].help)
    expect(t(locale, "actionReview.vat.consequence")).toBe(messages[locale].consequence)
  })

  it("preserves error presentation without a locale and for unrelated errors", () => {
    const error = { code: "vat_preparation_unsupported", message: "Backend diagnostic text", details: null }
    expect(presentAppError(error, "Generic fallback")).toBe(error.message)
    expect(presentAppError({ ...error, code: "vat_return_not_found" }, "Generic fallback", "sv")).toBe(error.message)
    expect(presentAppError({ ...error, code: "internal_error" }, "Generic fallback", "sv")).toBe("Generic fallback")
    expect(presentAppError({ ...error, code: "storage_error" }, "Generic fallback", "sv")).toBe("Generic fallback")
  })

  it("preserves historical approval labels", () => {
    expect(t("en", "vat.status.approved")).toBe("Approved")
    expect(t("sv", "vat.status.approved")).toBe("Godkänd")
  })
})
