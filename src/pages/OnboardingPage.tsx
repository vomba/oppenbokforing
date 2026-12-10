import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { Link, useNavigate, useSearchParams } from "react-router-dom"
import { HelpTip } from "../components/HelpTip"
import { useLocale } from "../context/LocaleContext"
import { useWorkspace } from "../context/WorkspaceContext"
import { isLocale, t } from "../i18n"
import { profileComplianceFailureMessages } from "../lib/compliancePresentation"
import {
  businessProfileGetCurrent,
  complianceProfileCheck,
  onboardingProfilesSave,
  ruleVersionGet,
  taxProfileGetCurrent,
  vatProfileGetCurrent,
  workspaceSettingsSave,
  type RuleVersionSummary,
} from "../lib/commands"
import type { ComplianceProfileCheckResult } from "../lib/bindings"
import { humanAppError } from "../lib/errorPresentation"
import { loadOptionalProfile } from "../lib/profileLoad"
import { parseSekToMinorUnits } from "../lib/money"
import {
  ONBOARDING_STEPS,
  canAdvanceOnboardingStep,
  canVisitOnboardingStep,
  defaultOnboardingDraft,
  nextOnboardingStep,
  onboardingDraftFromProfiles,
  previousOnboardingStep,
  type OnboardingDraft,
  type OnboardingStep,
} from "../lib/onboardingWizard"

export function OnboardingPage() {
  const navigate = useNavigate()
  const { workspace } = useWorkspace()
  const { locale, setLocale } = useLocale()
  const [searchParams] = useSearchParams()
  const requestedStep = searchParams.get("step")
  const [step, setStep] = useState<OnboardingStep>("business")
  const [draft, setDraft] = useState<OnboardingDraft>(() => defaultOnboardingDraft())
  const [hasSavedProfiles, setHasSavedProfiles] = useState(false)
  const [profilesLoading, setProfilesLoading] = useState(true)
  const [profilesLoadFailed, setProfilesLoadFailed] = useState(false)
  const [ruleVersion, setRuleVersion] = useState<RuleVersionSummary | null>(null)
  const [compliance, setCompliance] = useState<ComplianceProfileCheckResult | null>(null)
  const [status, setStatus] = useState("")
  const [busy, setBusy] = useState(false)
  const [localeBusy, setLocaleBusy] = useState(false)
  const reviewPreviewKey = useRef<string | null>(null)

  const activeRuleYear = ruleVersion?.taxYear ?? new Date().getFullYear()

  const sekValid = useMemo(
    () => ({
      salary: parseSekToMinorUnits(draft.salarySek) !== null,
      profit: parseSekToMinorUnits(draft.businessProfitSek) !== null,
    }),
    [draft.salarySek, draft.businessProfitSek],
  )

  const profileFieldsDisabled = profilesLoading || busy || profilesLoadFailed
  const canAdvance = canAdvanceOnboardingStep(step, draft, sekValid)
  const complianceMessages =
    compliance && !compliance.passed ? profileComplianceFailureMessages(compliance) : []

  useEffect(() => {
    if (!workspace) {
      setProfilesLoading(false)
      setProfilesLoadFailed(false)
      return
    }

    let active = true
    setProfilesLoading(true)
    setProfilesLoadFailed(false)

    void Promise.all([
      loadOptionalProfile(businessProfileGetCurrent, "businessProfile"),
      loadOptionalProfile(taxProfileGetCurrent, "taxProfile"),
      loadOptionalProfile(vatProfileGetCurrent, "vatProfile"),
    ])
      .then(([business, tax, vat]) => {
        if (!active) {
          return
        }
        if (business.failed || tax.failed || vat.failed) {
          setProfilesLoadFailed(true)
          setStatus(t(locale, "onboarding.status.loadFailed"))
          return
        }
        const hydrated = onboardingDraftFromProfiles({
          business: business.profile,
          tax: tax.profile,
          vat: vat.profile,
          workspaceName: workspace.name,
        })
        setDraft(hydrated.draft)
        setHasSavedProfiles(hydrated.hasSavedProfiles)
        if (requestedStep === "vat") {
          const hydratedSekValid = {
            salary: parseSekToMinorUnits(hydrated.draft.salarySek) !== null,
            profit: parseSekToMinorUnits(hydrated.draft.businessProfitSek) !== null,
          }
          if (canVisitOnboardingStep("vat", hydrated.draft, hydratedSekValid)) {
            setStep("vat")
          }
        }
      })
      .finally(() => {
        if (active) {
          setProfilesLoading(false)
        }
      })

    return () => {
      active = false
    }
  }, [workspace, requestedStep])

  useEffect(() => {
    if (!workspace && !profilesLoading) {
      navigate("/")
    }
  }, [navigate, profilesLoading, workspace])

  useEffect(() => {
    setStatus("")
  }, [locale])

  useEffect(() => {
    ruleVersionGet()
      .then(setRuleVersion)
      .catch(() => setRuleVersion(null))
  }, [])

  function updateDraft<K extends keyof OnboardingDraft>(key: K, value: OnboardingDraft[K]) {
    setDraft((current) => ({ ...current, [key]: value }))
  }

  async function handleLocaleChange(nextLocale: string) {
    if (!isLocale(nextLocale) || localeBusy || busy || nextLocale === locale) {
      return
    }

    setLocaleBusy(true)
    try {
      await workspaceSettingsSave({
        locale: nextLocale,
        updaterEnabled: null,
        defaultExportDirectory: null,
        defaultBackupDirectory: null,
        simpleMode: null,
      })
      setLocale(nextLocale)
    } catch (error) {
      const message = humanAppError(error, "onboarding.status.localeFailed")
      setStatus(typeof message === "string" ? message : t(locale, message))
    } finally {
      setLocaleBusy(false)
    }
  }

  async function previewCompliance() {
    const businessProfit = parseSekToMinorUnits(draft.businessProfitSek)
    const salaryIncome = parseSekToMinorUnits(draft.salarySek)
    if (businessProfit === null || salaryIncome === null) {
      return null
    }

    const result = await complianceProfileCheck({
      taxStatus: draft.taxStatus,
      vatStatus: draft.vatStatus,
      expectedBusinessProfitMinor: businessProfit,
      expectedSalaryIncomeMinor: salaryIncome,
      ruleYear: activeRuleYear,
    })
    setCompliance(result)
    return result
  }

  const persistProfiles = useCallback(async () => {
    if (!workspace) {
      return null
    }

    const businessProfit = parseSekToMinorUnits(draft.businessProfitSek)
    const salaryIncome = parseSekToMinorUnits(draft.salarySek)
    if (businessProfit === null || salaryIncome === null) {
      throw new Error("invalid amounts")
    }

    return onboardingProfilesSave({
      business: {
        businessName: draft.businessName,
        ownerName: draft.ownerName,
        residencyCountry: "SE",
        sniCode: draft.sniCode || null,
      },
      tax: {
        taxStatus: draft.taxStatus,
        expectedBusinessProfitMinor: businessProfit,
        expectedSalaryIncomeMinor: salaryIncome,
        activeRuleYear,
      },
      vat: {
        vatStatus: draft.vatStatus,
        reportingPeriod: draft.reportingPeriod,
        accountingMethod: draft.accountingMethod,
        voluntaryRegistrationDate: draft.voluntaryRegistrationDate || null,
        vatFilingDeadlineRegime:
          draft.vatStatus === "exempt_low_turnover" ? null : draft.vatFilingDeadlineRegime,
      },
    })
  }, [workspace, draft, activeRuleYear])

  useEffect(() => {
    if (step !== "review" || !workspace || !canVisitOnboardingStep("review", draft, sekValid)) {
      return
    }

    const previewKey = JSON.stringify({ draft, activeRuleYear })
    if (reviewPreviewKey.current === previewKey) {
      return
    }
    reviewPreviewKey.current = previewKey

    let active = true
    setBusy(true)
    void previewCompliance()
      .catch(() => {
        if (active) {
          setCompliance(null)
        }
      })
      .finally(() => {
        if (active) {
          setBusy(false)
        }
      })

    return () => {
      active = false
    }
  }, [step, workspace, draft, sekValid, activeRuleYear])

  async function handleSave() {
    if (!workspace || busy || profilesLoadFailed) return
    if (!canVisitOnboardingStep("review", draft, sekValid)) {
      setStatus(t(locale, "onboarding.status.invalidAmounts"))
      return
    }

    setBusy(true)
    setStatus(t(locale, "onboarding.status.saving"))
    try {
      const saved = await persistProfiles()
      if (!saved) {
        return
      }
      setCompliance(saved.compliance)

      if (saved.compliance.passed) {
        setStatus(t(locale, "onboarding.status.saved"))
        navigate("/dashboard")
      } else {
        setStatus(t(locale, "onboarding.status.savedReview"))
      }
    } catch (error) {
      const message = humanAppError(error, "onboarding.status.saveFailed")
      setStatus(typeof message === "string" ? message : t(locale, message))
    } finally {
      setBusy(false)
    }
  }

  function handleStepSelect(target: OnboardingStep) {
    if (busy || !canVisitOnboardingStep(target, draft, sekValid)) {
      return
    }
    setStep(target)
  }

  function handleNext() {
    if (!canAdvance || busy) return
    const next = nextOnboardingStep(step)
    if (next) {
      setStep(next)
    }
  }

  function handleBack() {
    const previous = previousOnboardingStep(step)
    if (previous) {
      setStep(previous)
    }
  }

  const pageTitle = hasSavedProfiles
    ? t(locale, "onboarding.titleEdit")
    : t(locale, "onboarding.title")
  const saveLabel = hasSavedProfiles
    ? busy
      ? t(locale, "onboarding.action.saving")
      : t(locale, "onboarding.action.saveEdit")
    : busy
      ? t(locale, "onboarding.action.saving")
      : t(locale, "onboarding.action.save")

  const taxStatusLabel = {
    planning: t(locale, "onboarding.tax.planning"),
    f_skatt: t(locale, "onboarding.tax.fSkatt"),
    fa_skatt: t(locale, "onboarding.tax.faSkatt"),
  }[draft.taxStatus]
  const vatStatusLabel = {
    exempt_low_turnover: t(locale, "onboarding.vat.exempt"),
    registered: t(locale, "onboarding.vat.registered"),
    voluntary_registered: t(locale, "onboarding.vat.voluntaryRegistered"),
  }[draft.vatStatus]
  const reportingPeriodLabel = {
    monthly: t(locale, "onboarding.vat.monthly"),
    quarterly: t(locale, "onboarding.vat.quarterly"),
    yearly: t(locale, "onboarding.vat.yearly"),
  }[draft.reportingPeriod]
  const accountingMethodLabel = {
    invoice_method: t(locale, "onboarding.vat.invoiceMethod"),
    cash_method: t(locale, "onboarding.vat.cashMethod"),
  }[draft.accountingMethod]
  const deadlineRegimeLabels: Record<string, string> = {
    annual_may_12: t(locale, "onboarding.vat.deadline.annualMay"),
    annual_feb_26: t(locale, "onboarding.vat.deadline.annualFebruary"),
    quarterly_12: t(locale, "onboarding.vat.deadline.quarterly"),
    monthly_12: t(locale, "onboarding.vat.deadline.monthly12"),
    monthly_26: t(locale, "onboarding.vat.deadline.monthly26"),
  }
  const deadlineRegimeLabel = draft.vatFilingDeadlineRegime
    ? deadlineRegimeLabels[draft.vatFilingDeadlineRegime] ?? draft.vatFilingDeadlineRegime
    : t(locale, "onboarding.review.deadlineMissing")

  return (
    <main className="app-shell">
      <aside className="sidebar">
        <div>
          <p className="eyebrow">
            {hasSavedProfiles ? t(locale, "onboarding.eyebrowEdit") : t(locale, "onboarding.eyebrow")}
          </p>
          <h1>{pageTitle}</h1>
        </div>
        <label className="locale-switcher">
          {t(locale, "onboarding.locale")}
          <select
            aria-label={t(locale, "onboarding.locale")}
            value={locale}
            onChange={(event) => void handleLocaleChange(event.target.value)}
            disabled={busy || profilesLoading || localeBusy || profilesLoadFailed}
          >
            <option value="sv">{t(locale, "settings.locale.sv")}</option>
            <option value="en">{t(locale, "settings.locale.en")}</option>
          </select>
        </label>
        <nav aria-label={t(locale, "onboarding.eyebrow")}>
          {ONBOARDING_STEPS.map((item) => {
            const visitable = canVisitOnboardingStep(item, draft, sekValid)
            return (
              <button
                key={item}
                type="button"
                className={`wizard-step${step === item ? " wizard-step-active" : ""}`}
                aria-current={step === item ? "step" : undefined}
                disabled={!visitable || busy || profilesLoading || localeBusy || profilesLoadFailed}
                onClick={() => handleStepSelect(item)}
              >
                {t(locale, `onboarding.step.${item}`)}
              </button>
            )
          })}
        </nav>
      </aside>

      <section className="workspace">
        <header className="topbar">
          <div>
            <p className="eyebrow">{workspace?.name ?? "Workspace"}</p>
            <h2>{t(locale, `onboarding.${step}.title`)}</h2>
          </div>
          <Link to={hasSavedProfiles ? "/dashboard" : "/"}>
            {hasSavedProfiles
              ? t(locale, "onboarding.backToDashboard")
              : t(locale, "onboarding.switchWorkspace")}
          </Link>
        </header>

        {profilesLoading ? (
          <p className="status-line" role="status" aria-live="polite">
            {t(locale, "onboarding.status.loading")}
          </p>
        ) : null}

        {status ? (
          <p className="status-line" role="status" aria-live="polite">
            {status}
          </p>
        ) : null}

        {step === "business" ? (
          <section className="panel onboarding-panel">
            <div className="field-label-row">
              <label htmlFor="onboarding-business-name">{t(locale, "onboarding.business.name")}</label>
              <HelpTip label={t(locale, "onboarding.business.name")}>
                {t(locale, "onboarding.business.nameHelp")}
              </HelpTip>
            </div>
            <input
              id="onboarding-business-name"
              value={draft.businessName}
              onChange={(event) => updateDraft("businessName", event.target.value)}
              disabled={profilesLoading || busy || profilesLoadFailed}
            />
            <div className="field-label-row">
              <label htmlFor="onboarding-owner-name">{t(locale, "onboarding.business.owner")}</label>
              <HelpTip label={t(locale, "onboarding.business.owner")}>
                {t(locale, "onboarding.business.ownerHelp")}
              </HelpTip>
            </div>
            <input
              id="onboarding-owner-name"
              value={draft.ownerName}
              onChange={(event) => updateDraft("ownerName", event.target.value)}
              disabled={profilesLoading || busy || profilesLoadFailed}
            />
            <div className="field-label-row">
              <label htmlFor="onboarding-sni-code">{t(locale, "onboarding.business.sni")}</label>
              <HelpTip label={t(locale, "onboarding.business.sni")}>
                {t(locale, "onboarding.business.sniHelp")}
              </HelpTip>
            </div>
            <input
              id="onboarding-sni-code"
              value={draft.sniCode}
              onChange={(event) => updateDraft("sniCode", event.target.value)}
              disabled={profilesLoading || busy || profilesLoadFailed}
            />
          </section>
        ) : null}

        {step === "tax" ? (
          <section className="panel onboarding-panel">
            <label>
              {t(locale, "onboarding.tax.status")}
              <HelpTip label={t(locale, "onboarding.tax.status")}>
                {t(locale, "onboarding.tax.statusHelp")}
              </HelpTip>
              <select
                disabled={profileFieldsDisabled}
                value={draft.taxStatus}
                onChange={(event) =>
                  updateDraft("taxStatus", event.target.value as OnboardingDraft["taxStatus"])
                }
              >
                <option value="planning">{t(locale, "onboarding.tax.planning")}</option>
                <option value="f_skatt">{t(locale, "onboarding.tax.fSkatt")}</option>
                <option value="fa_skatt">{t(locale, "onboarding.tax.faSkatt")}</option>
              </select>
            </label>
            {draft.taxStatus === "fa_skatt" ? (
              <p className="muted">{t(locale, "onboarding.tax.faSkattInvoiceNote")}</p>
            ) : null}
            <label>
              {t(locale, "onboarding.tax.salary")}
              <HelpTip label={t(locale, "onboarding.tax.salary")}>
                {t(locale, "onboarding.tax.salaryHelp")}
              </HelpTip>
              <input
                inputMode="decimal"
                disabled={profileFieldsDisabled}
                value={draft.salarySek}
                onChange={(event) => updateDraft("salarySek", event.target.value)}
              />
            </label>
            <label>
              {t(locale, "onboarding.tax.profit")}
              <HelpTip label={t(locale, "onboarding.tax.profit")}>
                {t(locale, "onboarding.tax.profitHelp")}
              </HelpTip>
              <input
                inputMode="decimal"
                disabled={profileFieldsDisabled}
                value={draft.businessProfitSek}
                onChange={(event) => updateDraft("businessProfitSek", event.target.value)}
              />
            </label>
          </section>
        ) : null}

        {step === "vat" ? (
          <section className="panel onboarding-panel">
            <label>
              {t(locale, "onboarding.vat.status")}
              <HelpTip label={t(locale, "onboarding.vat.status")}>
                {t(locale, "onboarding.vat.statusHelp")}
              </HelpTip>
              <select
                aria-label={t(locale, "onboarding.vat.status")}
                disabled={profileFieldsDisabled}
                value={draft.vatStatus}
                onChange={(event) =>
                  updateDraft("vatStatus", event.target.value as OnboardingDraft["vatStatus"])
                }
              >
                <option value="exempt_low_turnover">{t(locale, "onboarding.vat.exempt")}</option>
                <option value="registered">{t(locale, "onboarding.vat.registered")}</option>
                <option value="voluntary_registered">
                  {t(locale, "onboarding.vat.voluntaryRegistered")}
                </option>
              </select>
            </label>
            <label>
              {t(locale, "onboarding.vat.period")}
              <select
                disabled={profileFieldsDisabled}
                value={draft.reportingPeriod}
                onChange={(event) =>
                  updateDraft(
                    "reportingPeriod",
                    event.target.value as OnboardingDraft["reportingPeriod"],
                  )
                }
              >
                <option value="monthly">{t(locale, "onboarding.vat.monthly")}</option>
                <option value="quarterly">{t(locale, "onboarding.vat.quarterly")}</option>
                <option value="yearly">{t(locale, "onboarding.vat.yearly")}</option>
              </select>
            </label>
            {draft.vatStatus === "voluntary_registered" ? (
              <label>
                {t(locale, "onboarding.vat.voluntaryRegistrationDate")}
                <input
                  type="date"
                  disabled={profileFieldsDisabled}
                  value={draft.voluntaryRegistrationDate}
                  onChange={(event) => updateDraft("voluntaryRegistrationDate", event.target.value)}
                />
              </label>
            ) : null}
            {draft.vatStatus !== "exempt_low_turnover" ? (
              <label>
                {t(locale, "onboarding.vat.deadlineRegime")}
                <HelpTip label={t(locale, "onboarding.vat.deadlineRegime")}>
                  {t(locale, "onboarding.vat.deadlineRegimeHelp")}
                </HelpTip>
                <select
                  aria-label={t(locale, "onboarding.vat.deadlineRegime")}
                  disabled={profileFieldsDisabled}
                  value={draft.vatFilingDeadlineRegime ?? ""}
                  onChange={(event) =>
                    updateDraft("vatFilingDeadlineRegime", event.target.value || null)
                  }
                >
                  <option value="">{t(locale, "onboarding.vat.deadline.none")}</option>
                  <option value="annual_may_12">{t(locale, "onboarding.vat.deadline.annualMay")}</option>
                  <option value="annual_feb_26">{t(locale, "onboarding.vat.deadline.annualFebruary")}</option>
                  <option value="quarterly_12">{t(locale, "onboarding.vat.deadline.quarterly")}</option>
                  <option value="monthly_12">{t(locale, "onboarding.vat.deadline.monthly12")}</option>
                  <option value="monthly_26">{t(locale, "onboarding.vat.deadline.monthly26")}</option>
                </select>
              </label>
            ) : null}
            <label>
              {t(locale, "onboarding.vat.method")}
              <select
                disabled={profileFieldsDisabled}
                value={draft.accountingMethod}
                onChange={(event) =>
                  updateDraft(
                    "accountingMethod",
                    event.target.value as OnboardingDraft["accountingMethod"],
                  )
                }
              >
                <option value="invoice_method">{t(locale, "onboarding.vat.invoiceMethod")}</option>
                <option value="cash_method">{t(locale, "onboarding.vat.cashMethod")}</option>
              </select>
            </label>
          </section>
        ) : null}

        {step === "review" ? (
          <>
            <section className="panel onboarding-panel">
              <p>{t(locale, "onboarding.review.summary")}</p>
              <dl className="review-summary">
                <div>
                  <dt>{t(locale, "onboarding.business.name")}</dt>
                  <dd>{draft.businessName}</dd>
                </div>
                <div>
                  <dt>{t(locale, "onboarding.business.owner")}</dt>
                  <dd>{draft.ownerName}</dd>
                </div>
                <div>
                  <dt>{t(locale, "onboarding.business.sni")}</dt>
                  <dd>{draft.sniCode || t(locale, "onboarding.review.notProvided")}</dd>
                </div>
                <div>
                  <dt>{t(locale, "onboarding.tax.status")}</dt>
                  <dd>{taxStatusLabel}</dd>
                </div>
                <div>
                  <dt>{t(locale, "onboarding.tax.salary")}</dt>
                  <dd>{draft.salarySek}</dd>
                </div>
                <div>
                  <dt>{t(locale, "onboarding.tax.profit")}</dt>
                  <dd>{draft.businessProfitSek}</dd>
                </div>
                <div>
                  <dt>{t(locale, "onboarding.vat.status")}</dt>
                  <dd>{vatStatusLabel}</dd>
                </div>
                <div>
                  <dt>{t(locale, "onboarding.vat.period")}</dt>
                  <dd>{reportingPeriodLabel}</dd>
                </div>
                <div>
                  <dt>{t(locale, "onboarding.vat.method")}</dt>
                  <dd>{accountingMethodLabel}</dd>
                </div>
                {draft.vatStatus === "voluntary_registered" ? (
                  <div>
                    <dt>{t(locale, "onboarding.vat.voluntaryRegistrationDate")}</dt>
                    <dd>
                      {draft.voluntaryRegistrationDate ||
                        t(locale, "onboarding.review.notProvided")}
                    </dd>
                  </div>
                ) : null}
                <div>
                  <dt>{t(locale, "onboarding.vat.deadlineRegime")}</dt>
                  <dd>{deadlineRegimeLabel}</dd>
                </div>
              </dl>
              <div className="form-row">
                <button type="button" className="secondary" onClick={() => setStep("business")}>
                  {t(locale, "onboarding.review.editBusiness")}
                </button>
                <button type="button" className="secondary" onClick={() => setStep("tax")}>
                  {t(locale, "onboarding.review.editTax")}
                </button>
                <button type="button" className="secondary" onClick={() => setStep("vat")}>
                  {t(locale, "onboarding.review.editVat")}
                </button>
              </div>
              {ruleVersion ? (
                <p className="muted">
                  {t(locale, "onboarding.review.rules")}: {ruleVersion.taxYear} ·{" "}
                  <a href={ruleVersion.sourceUrl} target="_blank" rel="noreferrer">
                    {t(locale, "onboarding.review.source")}
                  </a>
                </p>
              ) : null}
            </section>

            {complianceMessages.length > 0 ? (
              <section className="panel compliance-errors" aria-live="polite">
                <h3>{t(locale, "onboarding.compliance.title")}</h3>
                <ul>
                  {complianceMessages.map((key) => (
                    <li key={key}>{t(locale, key)}</li>
                  ))}
                </ul>
              </section>
            ) : null}
          </>
        ) : null}

        <div className="form-row">
          {previousOnboardingStep(step) ? (
            <button type="button" className="secondary" onClick={handleBack} disabled={busy || profilesLoading || profilesLoadFailed}>
              {t(locale, "onboarding.action.back")}
            </button>
          ) : null}
          {step !== "review" ? (
            <button type="button" onClick={handleNext} disabled={!canAdvance || busy || profilesLoading || profilesLoadFailed}>
              {t(locale, "onboarding.action.next")}
            </button>
          ) : (
            <button type="button" onClick={() => void handleSave()} disabled={busy || profilesLoading || profilesLoadFailed}>
              {saveLabel}
            </button>
          )}
        </div>
      </section>
    </main>
  )
}
