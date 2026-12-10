import { describe, expect, it } from "vitest"
import { t } from "../i18n"
import { presentAppError } from "./errorPresentation"

describe("accounting method errors", () => {
  it.each([
    ["cash_timing_unsupported", "errors.method.cashTiming"],
    ["accounting_method_required", "errors.method.required"],
    ["accounting_method_cash_identity_frozen", "errors.method.cashIdentityFrozen"],
    ["accounting_method_posting_frozen", "errors.method.postingFrozen"],
  ] as const)("localizes %s using the stable validation detail", (code, key) => {
    const error = {
      code: "validation_error",
      message: "Backend diagnostic text",
      details: [{ code, field: "accountingMethod", message: "Invalid value" }],
    }
    expect(presentAppError(error, "Generic fallback", "sv")).toBe(t("sv", key))
    expect(presentAppError(error, "Generic fallback", "en")).toBe(t("en", key))
    expect(t("sv", key)).not.toBe(t("en", key))
  })

  it("does not replace unrelated accounting method validation", () => {
    const error = {
      code: "validation_error",
      message: "Invalid accounting method",
      details: [{ code: "invalid_value", field: "accountingMethod", message: "Invalid value" }],
    }
    expect(presentAppError(error, "Generic fallback", "sv")).toBe("Invalid accounting method (accountingMethod)")
  })
})
