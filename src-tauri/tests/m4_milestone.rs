pub mod common;

use oppenbokforing_desktop_lib::{
    cashflow,
    counterparties::{self, CounterpartyCreateInput},
    db::connect_workspace,
    expenses::{self, ExpensePostInput},
    invoicing::{
        self, InvoiceCreateDraftInput, InvoiceIssueInput, InvoiceLineInput,
    },
    profiles::{self, BusinessProfileSaveInput, TaxProfileSaveInput, VatProfileSaveInput},
    state::load_golden_scenario,
    vat::{
        self, VatReturnApproveInput, VatReturnDraftCreateInput, VatReturnExportInput,
    },
    workspace::ensure_workspace_ready,
};
use std::fs;
use tempfile::tempdir;
use uuid::Uuid;

async fn setup_workspace(dir: &tempfile::TempDir) -> (sqlx::SqlitePool, String, std::path::PathBuf) {
    let workspace_id = Uuid::new_v4().to_string();
    let data_dir = dir.path().join(&workspace_id);
    fs::create_dir_all(data_dir.join("documents")).expect("documents");
    fs::create_dir_all(data_dir.join("exports")).expect("exports");
    let database_path = data_dir.join("workspace.sqlite");
    let pool = connect_workspace(&database_path).await.expect("connect");

    sqlx::query(
        r#"
        INSERT INTO workspaces (id, name, database_path, documents_path, exports_path)
        VALUES (?1, ?2, ?3, ?4, ?5)
        "#,
    )
    .bind(&workspace_id)
    .bind("M4 fixture workspace")
    .bind(database_path.to_string_lossy().to_string())
    .bind(data_dir.join("documents").to_string_lossy().to_string())
    .bind(data_dir.join("exports").to_string_lossy().to_string())
    .execute(&pool)
    .await
    .expect("workspace row");

    ensure_workspace_ready(&pool, &workspace_id)
        .await
        .expect("bootstrap");

    profiles::save_business_profile(
        &pool,
        &workspace_id,
        &BusinessProfileSaveInput {
            business_name: "M4 Fixture Firma".to_string(),
            owner_name: "Fixture Owner".to_string(),
            residency_country: Some("SE".to_string()),
            sni_code: Some("62010".to_string()),
        },
    )
    .await
    .expect("business profile");

    profiles::save_tax_profile(
        &pool,
        &workspace_id,
        &TaxProfileSaveInput {
            tax_status: "f_skatt".to_string(),
            expected_business_profit_minor: Some(500_000),
            expected_salary_income_minor: Some(0),
            active_rule_year: Some(2026),
        },
    )
    .await
    .expect("tax profile");

    profiles::save_vat_profile(
        &pool,
        &workspace_id,
        &VatProfileSaveInput { vat_status: "registered".to_string(),
        reporting_period: "quarterly".to_string(),
        accounting_method: "invoice_method".to_string(),
        voluntary_registration_date: None, vat_filing_deadline_regime: Some("quarterly_12".to_string()) },
    )
    .await
    .expect("vat profile");

    (pool, workspace_id, data_dir)
}

async fn use_annual_invoice_case(pool: &sqlx::SqlitePool, workspace: &str) {
    profiles::save_vat_profile(
        pool,
        workspace,
        &VatProfileSaveInput {
            vat_status: "registered".into(),
            reporting_period: "yearly".into(),
            accounting_method: "invoice_method".into(),
            voluntary_registration_date: None,
            vat_filing_deadline_regime: Some("annual_may_12".into()),
        },
    )
    .await
    .expect("annual no-EU invoice-method case");
}

// Capture approval-owned state so rejected attempts and historical replays cannot
// silently change the reviewed boxes, period locks, audit or replay records.
async fn approval_rows(pool: &sqlx::SqlitePool) -> Vec<String> {
    let mut state = Vec::new();
    for query in [
        "SELECT json_group_array(json_object('id',id,'status',status,'revision',review_revision,'snapshot',review_snapshot_json,'hash',review_snapshot_hash,'approved',approved_at,'export',export_path)) FROM (SELECT * FROM vat_returns ORDER BY id)",
        "SELECT json_group_array(json_object('id',id,'return',vat_return_id,'box',box_code,'amount',amount_minor,'hash',source_query_hash)) FROM (SELECT * FROM vat_return_boxes ORDER BY id)",
        "SELECT json_group_array(json_object('id',id,'status',status)) FROM (SELECT * FROM fiscal_periods ORDER BY id)",
        "SELECT json_group_array(json_object('id',id,'metadata',metadata_json)) FROM (SELECT * FROM audit_events ORDER BY id)",
        "SELECT json_group_array(json_object('id',id,'payload',payload_json,'key',idempotency_key)) FROM (SELECT * FROM local_jobs ORDER BY id)",
    ] {
        state.push(sqlx::query_scalar(query).fetch_one(pool).await.unwrap());
    }
    state
}

#[tokio::test]
async fn m4_vat_registered_zero_period_fixture() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    let scenario = load_golden_scenario("vat-registered-zero-period").expect("golden scenario");
    let expected = scenario.expected.as_object().expect("expected");

    let draft = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026-Q1".to_string(),
            idempotency_key: "vat-zero-q1".to_string(),
        },
    )
    .await
    .expect("draft");

    assert_eq!(expected["vatReturnRequired"].as_bool(), Some(true));
    assert_eq!(expected["zeroReturn"].as_bool(), Some(draft.zero_return));
    assert_eq!(expected["box49AmountMinor"].as_i64(), Some(draft.box49_amount_minor));
    assert_eq!(draft.box49_amount_minor, 0);

    // The golden arithmetic fixture is not preparation evidence, even for zero.
    let before = approval_rows(&pool).await;
    let error = vat::vat_return_approve(
        &pool,
        &workspace_id,
        &VatReturnApproveInput {
            reviewed_revision: draft.review_revision.clone().expect("review revision"),
            vat_return_id: draft.id.clone(),
            idempotency_key: "approve-zero-q1".to_string(),
        },
    )
    .await
    .expect_err("zero return still requires independently validated preparation");

    assert_eq!(error.code, "vat_preparation_unsupported");
    assert_eq!(before, approval_rows(&pool).await);
}

#[tokio::test]
async fn m4_no_activity_zero_vat_return_fixture() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    profiles::save_vat_profile(
        &pool,
        &workspace_id,
        &VatProfileSaveInput { vat_status: "registered".to_string(),
        reporting_period: "yearly".to_string(),
        accounting_method: "invoice_method".to_string(),
        voluntary_registration_date: None, vat_filing_deadline_regime: Some("annual_may_12".to_string()) },
    )
    .await
    .expect("yearly vat");

    let scenario = load_golden_scenario("no-activity-zero-vat-return").expect("golden scenario");
    let expected = scenario.expected.as_object().expect("expected");

    let fiscal_year_id = format!("fy-{workspace_id}-2026");
    let has_activity = vat::has_business_activity(&pool, &workspace_id, &fiscal_year_id)
        .await
        .expect("activity");
    assert_eq!(expected["businessIncomeOrExpenses"].as_bool(), Some(has_activity));

    let draft = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026".to_string(),
            idempotency_key: "vat-zero-year".to_string(),
        },
    )
    .await
    .expect("yearly draft");

    assert_eq!(expected["vatReturnRequired"].as_bool(), Some(true));
    assert_eq!(
        expected["vatReturnBox49Minor"].as_i64(),
        Some(draft.box49_amount_minor)
    );
    assert_eq!(draft.box49_amount_minor, 0);
    assert_eq!(expected["neReviewCanSuggestRemoval"].as_bool(), Some(!has_activity));
    assert_eq!(
        expected["deregisterGuidanceShownIfNoFutureActivity"].as_bool(),
        Some(!has_activity)
    );
}

#[tokio::test]
async fn m4_fiscal_period_lock_after_vat_fixture() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, data_dir) = setup_workspace(&dir).await;
    use_annual_invoice_case(&pool, &workspace_id).await;

    let scenario = load_golden_scenario("fiscal-period-lock-after-vat").expect("golden scenario");
    let expected = scenario.expected.as_object().expect("expected");

    let customer = counterparties::create_counterparty(
        &pool,
        &workspace_id,
        &CounterpartyCreateInput {
            kind: "customer".to_string(),
            name: "Lock Test AB".to_string(),
            email: None,
            org_number: None,
        },
    )
    .await
    .expect("customer");

    let draft_invoice = invoicing::create_draft(
        &pool,
        &workspace_id,
        &InvoiceCreateDraftInput {
            counterparty_id: customer.id,
            due_date: Some("2026-03-31".to_string()),
            lines: vec![InvoiceLineInput {
                description: "Pre-lock sale".to_string(),
                quantity: 1,
                unit_price_minor: 10_000,
                vat_rate: 0.25,
                account_number: Some("3041".to_string()),
            }],
        },
    )
    .await
    .expect("draft");

    let issued_invoice = common::issue_reviewed(
        &pool,
        &workspace_id,
        &InvoiceIssueInput {
            eligibility_facts: None,
            review_fingerprint: None,
            invoice_id: draft_invoice.id.clone(),
            idempotency_key: "issue-pre-lock".to_string(),
            issue_date: Some("2026-02-01".to_string()),
        },
    )
    .await
    .expect("issue before lock");

    let vat_draft = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026".to_string(),
            idempotency_key: "lock-q1-draft".to_string(),
        },
    )
    .await
    .expect("vat draft");

    // Test consumers of a historical lock, not authority to approve a new return.
    crate::common::vat_history::seed_historical_vat_approval(
        &pool,
        &workspace_id,
        &vat_draft,
        "lock-q1-approve",
    )
    .await
    .expect("historical VAT approval fixture");

    let locked = vat::period_is_locked(&pool, &workspace_id, "2026")
        .await
        .expect("locked check");
    assert_eq!(expected["periodLocked"].as_bool(), Some(locked));

    let receipt_path = data_dir.join("receipt.pdf");
    fs::write(&receipt_path, b"%PDF-1.4\npdf").expect("receipt");

    let doc = oppenbokforing_desktop_lib::documents::document_import(
        &pool,
        &workspace_id,
        &oppenbokforing_desktop_lib::documents::DocumentImportInput {
            source_path: receipt_path.to_string_lossy().to_string(),
            filename: "receipt.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            idempotency_key: "doc-lock-test".to_string(),
        },
    )
    .await
    .expect("doc");

    let post_err = expenses::expense_post(
        &pool,
        &workspace_id,
        &ExpensePostInput {
            amount_minor_ex_vat: 1000,
            vat_rate: 0.25,
            expense_account_number: "5610".to_string(),
            payment_account_number: "1930".to_string(),
            document_id: Some(doc.id),
            no_document_reason: None,
            staged_transaction_id: None,
            idempotency_key: "expense-in-locked".to_string(),
            date: Some("2026-02-15".to_string()),
        },
    )
    .await
    .expect_err("posting in locked period should fail");

    assert_eq!(post_err.code, "locked_period");
    assert_eq!(expected["newPostingsRejected"].as_bool(), Some(true));
    assert_eq!(expected["reversalStillAllowed"].as_bool(), Some(false));

    let credit_err = invoicing::credit_invoice(
        &pool,
        &workspace_id,
        &invoicing::InvoiceCreditInput {
            source_invoice_id: issued_invoice.id,
            idempotency_key: "credit-in-locked".to_string(),
            reason: None,
            issue_date: Some("2026-02-15".to_string()),
        },
    )
    .await
    .expect_err("credit in locked period should fail");

    assert_eq!(credit_err.code, "locked_period");
}

#[tokio::test]
async fn m4_historical_vat_return_export_offline() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, data_dir) = setup_workspace(&dir).await;

    let draft = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026-Q1".to_string(),
            idempotency_key: "export-q1".to_string(),
        },
    )
    .await
    .expect("draft");

    // Export consumes retained history; this SQL fixture is not a new approval.
    let approved = crate::common::vat_history::seed_historical_vat_approval(
        &pool,
        &workspace_id,
        &draft,
        "export-approve",
    )
    .await
    .expect("historical VAT approval fixture");

    let exported = vat::vat_return_export(
        &pool,
        &workspace_id,
        &VatReturnExportInput {
            vat_return_id: approved.id,
            export_directory: None,
        },
    )
    .await
    .expect("export");

    let export_rel = exported.export_path.expect("export path");
    let export_abs = data_dir.join("exports").join(&export_rel);
    assert!(export_abs.exists(), "export file should exist offline");
}

#[tokio::test]
async fn m4_cashflow_overview_exempt_profile() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    profiles::save_vat_profile(
        &pool,
        &workspace_id,
        &VatProfileSaveInput { vat_status: "exempt_low_turnover".to_string(),
        reporting_period: "quarterly".to_string(),
        accounting_method: "invoice_method".to_string(),
        voluntary_registration_date: None, vat_filing_deadline_regime: None },
    )
    .await
    .expect("exempt vat profile");

    let overview = cashflow::cashflow_overview_get(&pool, &workspace_id, 2026)
        .await
        .expect("overview");

    let expected_period =
        vat::current_reporting_period_key("quarterly", chrono::Utc::now().date_naive());

    assert_eq!(overview.tax_reserve_minor, 0);
    assert_eq!(overview.vat_reserve_minor, 0);
    assert_eq!(overview.receivables_balance_minor, 0);
    assert_eq!(overview.spendable_cash_minor, 0);
    assert_eq!(
        overview.vat_period_key.as_deref(),
        Some(expected_period.as_str()),
        "exempt profile gets turnover monitoring period key"
    );
}

#[tokio::test]
async fn m4_cashflow_tax_reserve_from_ledger_profit() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    profiles::save_vat_profile(
        &pool,
        &workspace_id,
        &VatProfileSaveInput { vat_status: "exempt_low_turnover".to_string(),
        reporting_period: "quarterly".to_string(),
        accounting_method: "invoice_method".to_string(),
        voluntary_registration_date: None, vat_filing_deadline_regime: None },
    )
    .await
    .expect("exempt vat profile");

    let customer = counterparties::create_counterparty(
        &pool,
        &workspace_id,
        &CounterpartyCreateInput {
            kind: "customer".to_string(),
            name: "Cashflow Customer".to_string(),
            email: None,
            org_number: None,
        },
    )
    .await
    .expect("customer");

    let draft = invoicing::create_draft(
        &pool,
        &workspace_id,
        &InvoiceCreateDraftInput {
            counterparty_id: customer.id,
            due_date: None,
            lines: vec![InvoiceLineInput {
                description: "Sale".to_string(),
                quantity: 1,
                unit_price_minor: 1_000_000,
                vat_rate: 0.0,
                account_number: Some("3041".to_string()),
            }],
        },
    )
    .await
    .expect("draft");

    common::seed_historical_invoice(
        &pool,
        &workspace_id,
        &InvoiceIssueInput {
            eligibility_facts: None,
            review_fingerprint: None,
            invoice_id: draft.id,
            idempotency_key: "cashflow-tax".to_string(),
            issue_date: Some("2026-06-01".to_string()),
        },
    )
    .await
    .expect("issue");

    let overview = cashflow::cashflow_overview_get(&pool, &workspace_id, 2026)
        .await
        .expect("overview");

    assert_eq!(overview.tax_reserve_minor, 300_000);
    assert_eq!(overview.receivables_balance_minor, 1_000_000);
    assert_eq!(overview.spendable_cash_minor, 700_000);
}

#[tokio::test]
async fn m4_cashflow_tax_reserve_includes_fa_skatt_salary() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    profiles::save_tax_profile(
        &pool,
        &workspace_id,
        &TaxProfileSaveInput {
            tax_status: "fa_skatt".to_string(),
            expected_business_profit_minor: Some(500_000),
            expected_salary_income_minor: Some(2_000_000),
            active_rule_year: Some(2026),
        },
    )
    .await
    .expect("fa-skatt profile");

    let overview = cashflow::cashflow_overview_get(&pool, &workspace_id, 2026)
        .await
        .expect("overview");

    assert_eq!(overview.tax_reserve_minor, 600_000);
}

#[tokio::test]
async fn m4_cashflow_overview_after_historical_vat_approval() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    let draft = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026-Q1".to_string(),
            idempotency_key: "cashflow-post-approve".to_string(),
        },
    )
    .await
    .expect("draft");

    // Cashflow consumes a retained approved return, not a fresh approval path.
    crate::common::vat_history::seed_historical_vat_approval(
        &pool,
        &workspace_id,
        &draft,
        "cashflow-approve",
    )
    .await
    .expect("historical VAT approval fixture");

    let overview = cashflow::cashflow_overview_get(&pool, &workspace_id, 2026)
        .await
        .expect("overview after lock should not draft");
    assert!(overview.vat_reserve_minor >= 0);
}

#[tokio::test]
async fn m4_vat_boxes_net_credit_reversal() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;
    use_annual_invoice_case(&pool, &workspace_id).await;

    let customer = counterparties::create_counterparty(
        &pool,
        &workspace_id,
        &CounterpartyCreateInput {
            kind: "customer".to_string(),
            name: "VAT Net AB".to_string(),
            email: None,
            org_number: None,
        },
    )
    .await
    .expect("customer");

    let draft = invoicing::create_draft(
        &pool,
        &workspace_id,
        &InvoiceCreateDraftInput {
            counterparty_id: customer.id,
            due_date: Some("2026-03-31".to_string()),
            lines: vec![InvoiceLineInput {
                description: "VAT sale".to_string(),
                quantity: 1,
                unit_price_minor: 10_000,
                vat_rate: 0.25,
                account_number: Some("3041".to_string()),
            }],
        },
    )
    .await
    .expect("draft");

    let issued = common::issue_reviewed(
        &pool,
        &workspace_id,
        &InvoiceIssueInput {
            eligibility_facts: None,
            review_fingerprint: None,
            invoice_id: draft.id.clone(),
            idempotency_key: "vat-net-issue".to_string(),
            issue_date: Some("2026-02-01".to_string()),
        },
    )
    .await
    .expect("issue");

    invoicing::credit_invoice(
        &pool,
        &workspace_id,
        &invoicing::InvoiceCreditInput {
            source_invoice_id: issued.id,
            idempotency_key: "vat-net-credit".to_string(),
            reason: None,
            issue_date: Some("2026-02-10".to_string()),
        },
    )
    .await
    .expect("credit");

    let vat_draft = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026".to_string(),
            idempotency_key: "vat-net-q1".to_string(),
        },
    )
    .await
    .expect("vat draft");

    assert_eq!(vat_draft.box49_amount_minor, 0);
    assert!(vat_draft.zero_return);
}

#[tokio::test]
async fn m4_vat_threshold_monitoring() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    profiles::save_vat_profile(
        &pool,
        &workspace_id,
        &VatProfileSaveInput { vat_status: "exempt_low_turnover".to_string(),
        reporting_period: "yearly".to_string(),
        accounting_method: "invoice_method".to_string(),
        voluntary_registration_date: None, vat_filing_deadline_regime: None },
    )
    .await
    .expect("exempt vat");

    let customer = counterparties::create_counterparty(
        &pool,
        &workspace_id,
        &CounterpartyCreateInput {
            kind: "customer".to_string(),
            name: "Threshold Customer".to_string(),
            email: None,
            org_number: None,
        },
    )
    .await
    .expect("customer");

    let first_sale = invoicing::create_draft(
        &pool,
        &workspace_id,
        &InvoiceCreateDraftInput {
            counterparty_id: customer.id.clone(),
            due_date: None,
            lines: vec![InvoiceLineInput {
                description: "Sale below threshold".to_string(),
                quantity: 1,
                unit_price_minor: 11_000_000,
                vat_rate: 0.0,
                account_number: Some("3041".to_string()),
            }],
        },
    )
    .await
    .expect("first draft");

    common::seed_historical_invoice(
        &pool,
        &workspace_id,
        &InvoiceIssueInput {
            eligibility_facts: None,
            review_fingerprint: None,
            invoice_id: first_sale.id,
            idempotency_key: "thresh-first".to_string(),
            issue_date: Some("2026-06-01".to_string()),
        },
    )
    .await
    .expect("issue first sale");

    let exempt_breach_draft = invoicing::create_draft(
        &pool,
        &workspace_id,
        &InvoiceCreateDraftInput {
            counterparty_id: customer.id.clone(),
            due_date: None,
            lines: vec![InvoiceLineInput {
                description: "Exempt breach sale".to_string(),
                quantity: 1,
                unit_price_minor: 1_500_000,
                vat_rate: 0.0,
                account_number: Some("3041".to_string()),
            }],
        },
    )
    .await
    .expect("exempt breach draft");

    let err = common::issue_reviewed(
        &pool,
        &workspace_id,
        &InvoiceIssueInput {
            eligibility_facts: None,
            review_fingerprint: None,
            invoice_id: exempt_breach_draft.id,
            idempotency_key: "thresh-exempt-breach".to_string(),
            issue_date: Some("2026-06-01".to_string()),
        },
    )
    .await
    .expect_err("exempt breach sale must be blocked");
    assert_eq!(err.code, "validation_error");
    assert_eq!(err.details.unwrap()[0].field.as_deref(), Some("eligibility"));

    profiles::save_vat_profile(
        &pool,
        &workspace_id,
        &VatProfileSaveInput {
            vat_status: "registered".to_string(),
            reporting_period: "yearly".to_string(),
            accounting_method: "invoice_method".to_string(),
            voluntary_registration_date: None,
            vat_filing_deadline_regime: Some("annual_may_12".to_string()),
        },
    )
    .await
    .expect("registered vat profile");

    let registered_breach_sale = invoicing::create_draft(
        &pool,
        &workspace_id,
        &InvoiceCreateDraftInput {
            counterparty_id: customer.id,
            due_date: None,
            lines: vec![InvoiceLineInput {
                description: "Registered VAT-charging breach sale".to_string(),
                quantity: 1,
                unit_price_minor: 1_500_000,
                vat_rate: 0.25,
                account_number: Some("3041".to_string()),
            }],
        },
    )
    .await
    .expect("registered breach draft");

    common::seed_historical_invoice(
        &pool,
        &workspace_id,
        &InvoiceIssueInput {
            eligibility_facts: None,
            review_fingerprint: None,
            invoice_id: registered_breach_sale.id,
            idempotency_key: "thresh-registered-breach".to_string(),
            issue_date: Some("2026-06-01".to_string()),
        },
    )
    .await
    .expect("issue registered VAT-charging sale");

    let status = vat::vat_threshold_status(&pool, &workspace_id, 2026)
        .await
        .expect("threshold");
    assert_eq!(status.annual_turnover_minor, 12_500_000);
    assert_eq!(status.warning, "breached");
    assert!(!status.must_register_for_vat);
    assert!(status.must_charge_vat);
}

#[tokio::test]
async fn m4_vat_12_percent_maps_to_correct_boxes() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    let customer = counterparties::create_counterparty(
        &pool,
        &workspace_id,
        &CounterpartyCreateInput {
            kind: "customer".to_string(),
            name: "VAT 12 AB".to_string(),
            email: None,
            org_number: None,
        },
    )
    .await
    .expect("customer");

    let draft = invoicing::create_draft(
        &pool,
        &workspace_id,
        &InvoiceCreateDraftInput {
            counterparty_id: customer.id,
            due_date: Some("2026-02-28".to_string()),
            lines: vec![InvoiceLineInput {
                description: "12% service".to_string(),
                quantity: 1,
                unit_price_minor: 10_000,
                vat_rate: 0.12,
                account_number: Some("3041".to_string()),
            }],
        },
    )
    .await
    .expect("draft");

    common::seed_historical_invoice(
        &pool,
        &workspace_id,
        &InvoiceIssueInput {
            eligibility_facts: None,
            review_fingerprint: None,
            invoice_id: draft.id,
            idempotency_key: "vat12-issue".to_string(),
            issue_date: Some("2026-02-15".to_string()),
        },
    )
    .await
    .expect("issue");

    let vat_draft = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026-Q1".to_string(),
            idempotency_key: "vat12-q1".to_string(),
        },
    )
    .await
    .expect("vat draft");

    let box06 = vat_draft
        .boxes
        .iter()
        .find(|b| b.box_code == "06")
        .map(|b| b.amount_minor)
        .unwrap_or(0);
    let box11 = vat_draft
        .boxes
        .iter()
        .find(|b| b.box_code == "11")
        .map(|b| b.amount_minor)
        .unwrap_or(0);
    assert_eq!(box06, 10_000);
    assert_eq!(box11, 1_200);
}

#[tokio::test]
async fn m4_vat_mixed_rates_split_sales_boxes() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    let customer = counterparties::create_counterparty(
        &pool,
        &workspace_id,
        &CounterpartyCreateInput {
            kind: "customer".to_string(),
            name: "Mixed Rate AB".to_string(),
            email: None,
            org_number: None,
        },
    )
    .await
    .expect("customer");

    let draft = invoicing::create_draft(
        &pool,
        &workspace_id,
        &InvoiceCreateDraftInput {
            counterparty_id: customer.id,
            due_date: Some("2026-03-31".to_string()),
            lines: vec![
                InvoiceLineInput {
                    description: "25% service".to_string(),
                    quantity: 1,
                    unit_price_minor: 10_000,
                    vat_rate: 0.25,
                    account_number: Some("3041".to_string()),
                },
                InvoiceLineInput {
                    description: "12% service".to_string(),
                    quantity: 1,
                    unit_price_minor: 5_000,
                    vat_rate: 0.12,
                    account_number: Some("3041".to_string()),
                },
            ],
        },
    )
    .await
    .expect("draft");

    common::seed_historical_invoice(
        &pool,
        &workspace_id,
        &InvoiceIssueInput {
            eligibility_facts: None,
            review_fingerprint: None,
            invoice_id: draft.id,
            idempotency_key: "mixed-rate-issue".to_string(),
            issue_date: Some("2026-03-15".to_string()),
        },
    )
    .await
    .expect("issue");

    let vat_draft = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026-Q1".to_string(),
            idempotency_key: "mixed-rate-q1".to_string(),
        },
    )
    .await
    .expect("vat draft");

    let box05 = vat_draft
        .boxes
        .iter()
        .find(|b| b.box_code == "05")
        .map(|b| b.amount_minor)
        .unwrap_or(0);
    let box06 = vat_draft
        .boxes
        .iter()
        .find(|b| b.box_code == "06")
        .map(|b| b.amount_minor)
        .unwrap_or(0);
    assert_eq!(box05, 10_000);
    assert_eq!(box06, 5_000);
}

#[tokio::test]
async fn m4_vat_draft_rejects_mismatched_reporting_period() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    profiles::save_vat_profile(
        &pool,
        &workspace_id,
        &VatProfileSaveInput { vat_status: "registered".to_string(),
        reporting_period: "yearly".to_string(),
        accounting_method: "invoice_method".to_string(),
        voluntary_registration_date: None, vat_filing_deadline_regime: Some("annual_may_12".to_string()) },
    )
    .await
    .expect("yearly vat");

    let err = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026-Q1".to_string(),
            idempotency_key: "bad-period".to_string(),
        },
    )
    .await
    .expect_err("quarterly key on yearly profile");

    assert_eq!(err.code, "validation_error");
}

#[tokio::test]
async fn m4_vat_draft_rejects_exempt_profile() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    profiles::save_vat_profile(
        &pool,
        &workspace_id,
        &VatProfileSaveInput { vat_status: "exempt_low_turnover".to_string(),
        reporting_period: "quarterly".to_string(),
        accounting_method: "invoice_method".to_string(),
        voluntary_registration_date: None, vat_filing_deadline_regime: None },
    )
    .await
    .expect("exempt vat");

    let err = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026-Q1".to_string(),
            idempotency_key: "exempt-draft".to_string(),
        },
    )
    .await
    .expect_err("exempt profile cannot create VAT return");

    assert_eq!(err.code, "validation_error");
    assert!(err.message.contains("registered VAT profile"));
}

#[tokio::test]
async fn m4_vat_approve_idempotency_rejects_different_return() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;

    let q1 = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026-Q1".to_string(),
            idempotency_key: "idem-q1".to_string(),
        },
    )
    .await
    .expect("q1");

    let q2 = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026-Q2".to_string(),
            idempotency_key: "idem-q2".to_string(),
        },
    )
    .await
    .expect("q2");

    // Seed only the historical prerequisite; exercise the real replay API below.
    let historical = crate::common::vat_history::seed_historical_vat_approval(
        &pool,
        &workspace_id,
        &q1,
        "shared-approve",
    )
    .await
    .expect("historical Q1 approval fixture");
    let before = approval_rows(&pool).await;
    let replayed = vat::vat_return_approve(
        &pool,
        &workspace_id,
        &VatReturnApproveInput {
            reviewed_revision: q1.review_revision.clone().expect("review revision"),
            vat_return_id: q1.id.clone(),
            idempotency_key: "shared-approve".to_string(),
        },
    )
    .await
    .expect("historical approval replays without new preparation authority");
    assert_eq!(
        serde_json::to_value(&replayed).unwrap(),
        serde_json::to_value(&historical).unwrap()
    );
    assert_eq!(before, approval_rows(&pool).await);

    let err = vat::vat_return_approve(
        &pool,
        &workspace_id,
        &VatReturnApproveInput {
            reviewed_revision: q2.review_revision.clone().expect("review revision"),
            vat_return_id: q2.id,
            idempotency_key: "shared-approve".to_string(),
        },
    )
    .await
    .expect_err("same key different return");

    assert_eq!(err.code, "validation_error");
    assert!(err.message.contains("different VAT return or review revision"));
    assert_eq!(before, approval_rows(&pool).await);
}

#[tokio::test]
async fn m4_vat_approve_rejects_stale_review_after_late_posting() {
    let dir = tempdir().expect("tempdir");
    let (pool, workspace_id, _) = setup_workspace(&dir).await;
    use_annual_invoice_case(&pool, &workspace_id).await;

    let customer = counterparties::create_counterparty(
        &pool,
        &workspace_id,
        &CounterpartyCreateInput {
            kind: "customer".to_string(),
            name: "Late poster".to_string(),
            email: None,
            org_number: None,
        },
    )
    .await
    .expect("customer");

    let draft = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026".to_string(),
            idempotency_key: "late-draft".to_string(),
        },
    )
    .await
    .expect("empty draft");
    assert_eq!(draft.box49_amount_minor, 0);

    let invoice_draft = invoicing::create_draft(
        &pool,
        &workspace_id,
        &InvoiceCreateDraftInput {
            counterparty_id: customer.id,
            due_date: None,
            lines: vec![InvoiceLineInput {
                description: "Late sale".to_string(),
                quantity: 1,
                unit_price_minor: 8_000,
                vat_rate: 0.25,
                account_number: Some("3041".to_string()),
            }],
        },
    )
    .await
    .expect("invoice draft");

    common::issue_reviewed(
        &pool,
        &workspace_id,
        &InvoiceIssueInput {
            eligibility_facts: None,
            review_fingerprint: None,
            invoice_id: invoice_draft.id,
            idempotency_key: "late-issue".to_string(),
            issue_date: Some("2026-03-01".to_string()),
        },
    )
    .await
    .expect("issue");

    let before = approval_rows(&pool).await;
    let error = vat::vat_return_approve(
        &pool,
        &workspace_id,
        &VatReturnApproveInput {
            reviewed_revision: draft.review_revision.clone().expect("review revision"),
            vat_return_id: draft.id.clone(),
            idempotency_key: "late-approve".to_string(),
        },
    )
    .await
    .expect_err("changed source requires regeneration and review");
    assert_eq!(error.code, "validation_error");
    assert!(error.message.contains("Regenerate"));
    assert_eq!(
        before,
        approval_rows(&pool).await,
        "stale rejection preserves exact boxes, locks, audit and replay rows"
    );
    let retained = vat::vat_return_get(
        &pool,
        &workspace_id,
        &vat::VatReturnGetInput {
            vat_return_id: draft.id.clone(),
        },
    )
    .await
    .expect("retained draft");
    assert_eq!(retained.status, "draft");
    assert_eq!(retained.box49_amount_minor, 0);
    assert_eq!(retained.review_revision, draft.review_revision);
    assert_eq!(
        serde_json::to_value(&retained.boxes).unwrap(),
        serde_json::to_value(&draft.boxes).unwrap()
    );

    let fresh = vat::vat_return_draft_create(
        &pool,
        &workspace_id,
        &VatReturnDraftCreateInput {
            period_key: "2026".into(),
            idempotency_key: "late-regenerate".into(),
        },
    )
    .await
    .expect("explicit regeneration and fresh displayed review");
    assert_eq!(fresh.id, draft.id);
    assert_ne!(fresh.review_revision, draft.review_revision);
    assert_eq!(fresh.box49_amount_minor, 2_000);
    // A fresh review fixes staleness, not missing preparation validation.
    // Do not seed history here: this is a real new-approval rejection test.
    let before_fresh_approval = approval_rows(&pool).await;
    let error = vat::vat_return_approve(
        &pool,
        &workspace_id,
        &VatReturnApproveInput {
            vat_return_id: fresh.id.clone(),
            reviewed_revision: fresh
                .review_revision
                .clone()
                .expect("fresh displayed revision"),
            idempotency_key: "late-fresh-approve".into(),
        },
    )
    .await
    .expect_err("fresh review still needs independently validated preparation");
    assert_eq!(error.code, "vat_preparation_unsupported");
    assert_eq!(before_fresh_approval, approval_rows(&pool).await);
    let retained = vat::vat_return_get(
        &pool,
        &workspace_id,
        &vat::VatReturnGetInput {
            vat_return_id: fresh.id.clone(),
        },
    )
    .await
    .expect("fresh draft retained after unsupported approval");
    assert_eq!(retained.status, "draft");
    assert_eq!(
        serde_json::to_value(&retained).unwrap(),
        serde_json::to_value(&fresh).unwrap()
    );
}
