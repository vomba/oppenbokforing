import { t, type Locale, type MessageKey } from "../i18n"
import type { AppError } from "./bindings"

function methodErrorKey(error: AppError): MessageKey | undefined {
  if (error.code !== "validation_error" || !Array.isArray(error.details)) return undefined
  switch (error.details.find((detail) => detail.field === "accountingMethod")?.code) {
    case "cash_timing_unsupported":
      return "errors.method.cashTiming"
    case "accounting_method_required":
      return "errors.method.required"
    case "accounting_method_cash_identity_frozen":
      return "errors.method.cashIdentityFrozen"
    case "accounting_method_posting_frozen":
      return "errors.method.postingFrozen"
  }
}

/**
 * Present a command error for UI status lines.
 * Hides storage/internal details; surfaces validation messages (+ field hints).
 */
export function presentAppError(error: unknown, fallback: string, locale?: Locale): string {
  if (!error || typeof error !== "object") {
    return fallback
  }
  const appError = error as AppError
  if (locale && appError.code === "vat_preparation_unsupported") {
    return t(locale, "errors.vat.preparationUnsupported")
  }
  const methodKey = methodErrorKey(appError)
  if (locale && methodKey) return t(locale, methodKey)
  if (appError.code === "internal_error" || appError.code === "storage_error") {
    return fallback
  }
  if (appError.code === "validation_error" && appError.details?.length) {
    const fields = appError.details
      .map((detail) => detail.field ?? detail.message)
      .filter(Boolean)
      .join(", ")
    return fields ? `${appError.message} (${fields})` : appError.message
  }
  if (typeof appError.message === "string" && appError.message.length > 0) {
    return appError.message
  }
  return fallback
}
