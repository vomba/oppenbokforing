use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use specta::Type;
use sqlx::{Row, SqlitePool};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
use uuid::Uuid;

use crate::{audit::record_event_tx, error::AppError, workspace::fiscal_year_id_for_year};

mod artifact;

const JOB_SIE_EXPORT: &str = "sie_export_create";
const PROGRAM_NAME: &str = "ÖppenBokföring";
const PROGRAM_VERSION: &str = "0.1.0";

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SieExportSummary {
    pub export_path: String,
    pub fiscal_year: i32,
    pub voucher_count: usize,
    pub account_count: usize,
}

#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SieExportCreateInput {
    pub fiscal_year: i32,
    pub idempotency_key: String,
    pub export_directory: Option<String>,
}

fn normalize_idempotency_key(key: &str) -> Result<String, AppError> {
    Ok(crate::idempotency::normalize_idempotency_key(key)?.to_string())
}

fn sanitize_sie_text(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .replace('"', "'")
        .trim()
        .to_string()
}

pub fn format_sie_amount(signed_minor: i64) -> String {
    let negative = signed_minor < 0;
    let abs_minor = signed_minor.unsigned_abs();
    let major = abs_minor / 100;
    let cents = abs_minor % 100;
    if negative {
        format!("-{major}.{cents:02}")
    } else {
        format!("{major}.{cents:02}")
    }
}

pub(crate) struct SieAccount {
    number: String,
    name: String,
    opening_minor: i64,
    closing_minor: i64,
}

pub(crate) struct SieVoucher {
    index: usize,
    accounting_date: String,
    source_type: String,
    source_id: Option<String>,
    lines: Vec<SieLine>,
}

struct SieLine {
    account_number: String,
    debit_minor: i64,
    credit_minor: i64,
    text: String,
}

pub(crate) struct SieFiscalYearDates {
    starts_on: NaiveDate,
    ends_on: NaiveDate,
}

impl SieFiscalYearDates {
    fn from_stored(starts_on: &str, ends_on: &str) -> Result<Self, AppError> {
        let invalid_dates = || AppError::validation("Invalid fiscal year date range", "fiscalYear");
        let parse = |value: &str| {
            let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| invalid_dates())?;
            // Chrono accepts some non-canonical inputs; stored bounds must be strict ISO dates.
            if value.len() != 10 || date.format("%Y-%m-%d").to_string() != value {
                return Err(invalid_dates());
            }
            Ok(date)
        };
        let starts_on = parse(starts_on)?;
        let ends_on = parse(ends_on)?;
        if starts_on > ends_on {
            return Err(invalid_dates());
        }
        Ok(Self { starts_on, ends_on })
    }
}

struct LoadedSieData {
    company_name: String,
    fiscal_year_dates: SieFiscalYearDates,
    accounts: Vec<SieAccount>,
    vouchers: Vec<SieVoucher>,
}

pub(crate) fn render_sie_type4(
    company_name: &str,
    fiscal_year_dates: &SieFiscalYearDates,
    accounts: &[SieAccount],
    vouchers: &[SieVoucher],
) -> String {
    let today = Utc::now().format("%Y%m%d").to_string();
    let mut lines = vec![
        "#FLAGGA 0".to_string(),
        format!("#PROGRAM \"{PROGRAM_NAME}\" \"{PROGRAM_VERSION}\""),
        "#FORMAT PC8".to_string(),
        format!("#GEN {today}"),
        "#SIETYP 4".to_string(),
        format!("#FNAMN \"{}\"", sanitize_sie_text(company_name)),
        "#VALUTA SEK".to_string(),
        format!(
            "#RAR 0 {} {}",
            fiscal_year_dates.starts_on.format("%Y%m%d"),
            fiscal_year_dates.ends_on.format("%Y%m%d")
        ),
    ];

    for account in accounts {
        lines.push(format!(
            "#KONTO {} \"{}\"",
            account.number,
            sanitize_sie_text(&account.name)
        ));
        if account.opening_minor != 0 {
            lines.push(format!(
                "#IB 0 {} {}",
                account.number,
                format_sie_amount(account.opening_minor)
            ));
        }
        if account.closing_minor != 0 {
            lines.push(format!(
                "#UB 0 {} {}",
                account.number,
                format_sie_amount(account.closing_minor)
            ));
        }
    }

    for voucher in vouchers {
        let ver_text = sanitize_sie_text(&format!(
            "{} {}",
            voucher.source_type,
            voucher.source_id.as_deref().unwrap_or("")
        ));
        lines.push(format!(
            "#VER \"A\" \"{}\" {} \"{}\"",
            voucher.index, voucher.accounting_date, ver_text
        ));
        for line in &voucher.lines {
            let signed_minor = line.debit_minor - line.credit_minor;
            lines.push(format!(
                "#TRANS {} {{}} {} {} \"{}\"",
                line.account_number,
                format_sie_amount(signed_minor),
                voucher.accounting_date,
                sanitize_sie_text(&line.text)
            ));
        }
        lines.push("#VEREND".to_string());
    }

    lines.join("\r\n") + "\r\n"
}

async fn load_sie_data(
    pool: &SqlitePool,
    workspace_id: &str,
    fiscal_year: i32,
) -> Result<LoadedSieData, AppError> {
    let fiscal_year_id = fiscal_year_id_for_year(pool, workspace_id, fiscal_year).await?;

    // All values rendered for a new identity come from the same SQLite view.
    let mut snapshot = pool.begin().await?;
    let fiscal_year_row = sqlx::query(
        r#"
        SELECT starts_on, ends_on FROM fiscal_years
        WHERE id = ?1 AND workspace_id = ?2 LIMIT 1
        "#,
    )
    .bind(&fiscal_year_id)
    .bind(workspace_id)
    .fetch_optional(&mut *snapshot)
    .await?
    .ok_or_else(|| AppError::validation("Fiscal year not found", "fiscalYear"))?;
    let fiscal_year_dates = SieFiscalYearDates::from_stored(
        fiscal_year_row.try_get("starts_on")?,
        fiscal_year_row.try_get("ends_on")?,
    )?;

    let company_name: Option<String> = sqlx::query_scalar(
        r#"
        SELECT business_name FROM sole_trader_profiles
        WHERE workspace_id = ?1
        ORDER BY updated_at DESC
        LIMIT 1
        "#,
    )
    .bind(workspace_id)
    .fetch_optional(&mut *snapshot)
    .await?;

    let company_name = company_name.unwrap_or_else(|| "Enskild firma".to_string());

    let account_rows = sqlx::query(
        r#"
        SELECT a.number, a.name,
          COALESCE(SUM(jl.debit_minor - jl.credit_minor), 0) AS balance_minor
        FROM accounts a
        LEFT JOIN journal_lines jl ON jl.account_id = a.id
        LEFT JOIN vouchers v ON v.id = jl.voucher_id
          AND v.workspace_id = ?1
          AND v.fiscal_year_id = ?2
          AND v.status = 'posted'
        WHERE a.workspace_id = ?1
        GROUP BY a.id, a.number, a.name
        ORDER BY a.number
        "#,
    )
    .bind(workspace_id)
    .bind(&fiscal_year_id)
    .fetch_all(&mut *snapshot)
    .await?;

    let voucher_rows = sqlx::query(
        r#"
        SELECT id, accounting_date, source_type, source_id
        FROM vouchers
        WHERE workspace_id = ?1 AND fiscal_year_id = ?2 AND status = 'posted'
        ORDER BY accounting_date, created_at, id
        "#,
    )
    .bind(workspace_id)
    .bind(&fiscal_year_id)
    .fetch_all(&mut *snapshot)
    .await?;

    let line_rows = sqlx::query(
        r#"
        SELECT jl.voucher_id, a.number AS account_number, jl.debit_minor, jl.credit_minor, v.source_type
        FROM journal_lines jl
        JOIN accounts a ON a.id = jl.account_id
        JOIN vouchers v ON v.id = jl.voucher_id
        WHERE v.workspace_id = ?1 AND v.fiscal_year_id = ?2 AND v.status = 'posted'
        ORDER BY jl.voucher_id, a.number
        "#,
    )
    .bind(workspace_id)
    .bind(&fiscal_year_id)
    .fetch_all(&mut *snapshot)
    .await?;

    snapshot.commit().await?;

    let mut lines_by_voucher: BTreeMap<String, Vec<SieLine>> = BTreeMap::new();
    let mut referenced_accounts = BTreeSet::new();
    for row in line_rows {
        let voucher_id: String = row.get("voucher_id");
        let account_number: String = row.get("account_number");
        referenced_accounts.insert(account_number.clone());
        lines_by_voucher
            .entry(voucher_id)
            .or_default()
            .push(SieLine {
                account_number,
                debit_minor: row.get("debit_minor"),
                credit_minor: row.get("credit_minor"),
                text: row.get("source_type"),
            });
    }

    let all_accounts: Vec<SieAccount> = account_rows
        .iter()
        .map(|row| {
            let balance: i64 = row.get("balance_minor");
            SieAccount {
                number: row.get("number"),
                name: row.get("name"),
                opening_minor: 0,
                closing_minor: balance,
            }
        })
        .collect();

    let accounts: Vec<SieAccount> = all_accounts
        .into_iter()
        .filter(|account| {
            referenced_accounts.contains(&account.number) || account.closing_minor != 0
        })
        .collect();

    let mut vouchers = Vec::new();
    for (index, row) in voucher_rows.iter().enumerate() {
        let voucher_id: String = row.get("id");
        let accounting_date: String = row
            .get::<Option<String>, _>("accounting_date")
            .unwrap_or_else(|| format!("{fiscal_year}0101"));
        let accounting_date = accounting_date.replace('-', "");

        let lines = lines_by_voucher.remove(&voucher_id).unwrap_or_default();

        vouchers.push(SieVoucher {
            index: index + 1,
            accounting_date,
            source_type: row.get("source_type"),
            source_id: row.get("source_id"),
            lines,
        });
    }

    Ok(LoadedSieData {
        company_name,
        fiscal_year_dates,
        accounts,
        vouchers,
    })
}

/// Render package-local ledger bytes from the same SQLite snapshot used by SIE.
/// No standalone export job, file, settings lookup, or external publication.
pub(crate) async fn render_workspace_ledger(
    pool: &SqlitePool,
    workspace_id: &str,
    fiscal_year: i32,
) -> Result<String, AppError> {
    let data = load_sie_data(pool, workspace_id, fiscal_year).await?;
    Ok(render_sie_type4(
        &data.company_name,
        &data.fiscal_year_dates,
        &data.accounts,
        &data.vouchers,
    ))
}

fn idempotency_fiscal_year_mismatch() -> AppError {
    AppError::validation(
        "Idempotency key was already used for a different fiscal year",
        "idempotencyKey",
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdempotentSieExportPayload {
    fiscal_year: i32,
    summary: SieExportSummary,
    // Legacy workspace/year filenames lacked verifiable per-export integrity.
    integrity: Option<artifact::Integrity>,
}

async fn cached_export(
    pool: &SqlitePool,
    workspace_id: &str,
    key: &str,
    fiscal_year: i32,
) -> Result<Option<IdempotentSieExportPayload>, AppError> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT id, payload_json FROM local_jobs
         WHERE workspace_id = ?1 AND job_type = ?2 AND idempotency_key = ?3",
    )
    .bind(workspace_id)
    .bind(JOB_SIE_EXPORT)
    .bind(key)
    .fetch_optional(pool)
    .await?;
    let Some((id, json)) = row else {
        return Ok(None);
    };

    let cached: IdempotentSieExportPayload =
        serde_json::from_str(&json).map_err(|_| artifact::unverified())?;
    if cached.fiscal_year != fiscal_year {
        return Err(idempotency_fiscal_year_mismatch());
    }
    let id = Uuid::parse_str(&id).map_err(|_| artifact::unverified())?;
    if cached.integrity.is_none()
        || cached.summary.fiscal_year != fiscal_year
        || cached.summary.export_path != artifact::relative_path(fiscal_year, id)
    {
        return Err(artifact::unverified());
    }
    Ok(Some(cached))
}

async fn workspace_sie_directory(
    pool: &SqlitePool,
    workspace_id: &str,
    create: bool,
) -> Result<PathBuf, AppError> {
    let (exports_path, database_path): (String, String) =
        sqlx::query_as("SELECT exports_path, database_path FROM workspaces WHERE id = ?1")
            .bind(workspace_id)
            .fetch_one(pool)
            .await?;
    artifact::run_io(move || artifact::workspace_directory(&exports_path, &database_path, create))
        .await
}

async fn publish_export(
    pool: &SqlitePool,
    workspace_id: &str,
    cached: IdempotentSieExportPayload,
    export_directory: Option<&str>,
) -> Result<SieExportSummary, AppError> {
    let root = workspace_sie_directory(pool, workspace_id, false).await?;
    let destination =
        crate::paths::resolve_export_directory(pool, workspace_id, export_directory).await?;
    let mut summary = cached.summary;
    let integrity = cached.integrity.ok_or_else(artifact::unverified)?;
    let relative_path = summary.export_path.clone();
    summary.export_path = artifact::run_io(move || {
        artifact::publish_verified(&root, &relative_path, &integrity, destination.as_deref())
    })
    .await?;
    Ok(summary)
}

async fn create_workspace_export(
    pool: &SqlitePool,
    workspace_id: &str,
    key: &str,
    fiscal_year: i32,
) -> Result<IdempotentSieExportPayload, AppError> {
    let data = load_sie_data(pool, workspace_id, fiscal_year).await?;
    let content = render_sie_type4(
        &data.company_name,
        &data.fiscal_year_dates,
        &data.accounts,
        &data.vouchers,
    );
    let id = Uuid::new_v4();
    let integrity = artifact::Integrity::of(content.as_bytes());
    let payload = IdempotentSieExportPayload {
        fiscal_year,
        summary: SieExportSummary {
            export_path: artifact::relative_path(fiscal_year, id),
            fiscal_year,
            voucher_count: data.vouchers.len(),
            account_count: data.accounts.len(),
        },
        integrity: Some(integrity.clone()),
    };
    let json = serde_json::to_string(&payload).map_err(crate::error::redacted_internal_from)?;
    let root = workspace_sie_directory(pool, workspace_id, true).await?;
    let target = root.join(artifact::filename(fiscal_year, id));
    let staged = artifact::run_io(move || artifact::stage(&root, content.as_bytes())).await?;

    // Stage and sync bytes before taking the writer. While holding it, only the winner
    // of the idempotency insert can publish. Audit and success become visible together.
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query(
        "INSERT INTO local_jobs (id, workspace_id, job_type, status, payload_json, idempotency_key)
         VALUES (?1, ?2, ?3, 'succeeded', ?4, ?5)
         ON CONFLICT (workspace_id, job_type, idempotency_key) WHERE idempotency_key IS NOT NULL
         DO NOTHING",
    )
    .bind(id.to_string())
    .bind(workspace_id)
    .bind(JOB_SIE_EXPORT)
    .bind(json)
    .bind(key)
    .execute(&mut *tx)
    .await?
    .rows_affected();

    if inserted == 0 {
        tx.rollback().await?;
        return cached_export(pool, workspace_id, key, fiscal_year)
            .await?
            .ok_or_else(artifact::unverified);
    }
    record_event_tx(
        &mut *tx,
        workspace_id,
        JOB_SIE_EXPORT,
        "sie_export",
        Some(&id.to_string()),
        &serde_json::json!({
            "exportPath": payload.summary.export_path,
            "fiscalYear": fiscal_year,
            "voucherCount": payload.summary.voucher_count,
            "accountCount": payload.summary.account_count,
            "integrity": integrity,
            "idempotencyKey": key,
        })
        .to_string(),
    )
    .await?;
    artifact::run_io(move || artifact::persist(staged, &target).map_err(AppError::from)).await?;
    // If the process or commit fails here, leave the complete, uniquely named file
    // alone. A later request must never adopt it without the committed identity.
    tx.commit().await?;
    Ok(payload)
}

pub async fn sie_export_create(
    pool: &SqlitePool,
    workspace_id: &str,
    input: &SieExportCreateInput,
) -> Result<SieExportSummary, AppError> {
    let key = normalize_idempotency_key(&input.idempotency_key)?;
    let artifact = match cached_export(pool, workspace_id, &key, input.fiscal_year).await? {
        Some(artifact) => artifact,
        None => create_workspace_export(pool, workspace_id, &key, input.fiscal_year).await?,
    };
    publish_export(
        pool,
        workspace_id,
        artifact,
        input.export_directory.as_deref(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sie_render_includes_required_headers() {
        let content = render_sie_type4(
            "Test AB",
            &SieFiscalYearDates::from_stored("2026-01-01", "2026-12-31").unwrap(),
            &[],
            &[],
        );
        assert!(content.contains("#SIETYP 4"));
        assert!(content.contains("#FORMAT PC8"));
        assert!(content.contains("#FNAMN \"Test AB\""));
        assert!(content.contains("#RAR 0 20260101 20261231"));
    }

    #[test]
    fn sie_sanitizes_control_characters() {
        assert_eq!(sanitize_sie_text("line\nbreak"), "linebreak");
    }

    #[test]
    fn sie_amount_uses_integer_precision() {
        assert_eq!(format_sie_amount(1_234_567_890_12), "1234567890.12");
        assert_eq!(format_sie_amount(-1_234_567_890_12), "-1234567890.12");
    }

    #[test]
    fn sie_includes_zero_balance_referenced_accounts() {
        let accounts = vec![
            SieAccount {
                number: "1510".to_string(),
                name: "Receivable".to_string(),
                opening_minor: 0,
                closing_minor: 0,
            },
            SieAccount {
                number: "3041".to_string(),
                name: "Revenue".to_string(),
                opening_minor: 0,
                closing_minor: 1_000_000,
            },
        ];
        let vouchers = vec![SieVoucher {
            index: 1,
            accounting_date: "20260315".to_string(),
            source_type: "credit_note".to_string(),
            source_id: Some("cn-1".to_string()),
            lines: vec![
                SieLine {
                    account_number: "1510".to_string(),
                    debit_minor: 0,
                    credit_minor: 1_000_000,
                    text: "credit_note".to_string(),
                },
                SieLine {
                    account_number: "3041".to_string(),
                    debit_minor: 1_000_000,
                    credit_minor: 0,
                    text: "credit_note".to_string(),
                },
            ],
        }];
        let content = render_sie_type4(
            "Test AB",
            &SieFiscalYearDates::from_stored("2026-01-01", "2026-12-31").unwrap(),
            &accounts,
            &vouchers,
        );
        assert!(content.contains("#KONTO 1510"));
        assert!(content.contains("#TRANS 1510 {}"));
    }
}
