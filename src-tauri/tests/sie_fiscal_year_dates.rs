//! Public SIE regressions: real reviewed first-year dates, not renderer-derived expectations.
#[path = "cash_receipt_recognition/fixture.rs"]
mod fixture;

use fixture::CashFixture;
use oppenbokforing_desktop_lib::{
    db::connect_workspace,
    documents,
    invoicing::cash::{self, BankReceiptIdentity, CashReceiptFacts, CashReceiptRecordInput},
    sie::{sie_export_create, SieExportCreateInput},
};
use sqlx::SqlitePool;
use std::{fs, path::PathBuf};

fn input(key: &str) -> SieExportCreateInput {
    SieExportCreateInput {
        fiscal_year: 2026,
        idempotency_key: key.into(),
        export_directory: None,
    }
}

// Observe all durable rows, including rules, fiscal metadata, issued identity,
// evidence and ledger. Successful exports exclude only expected SIE audit/job
// writes; failed exports exclude nothing. Typed hex preserves BLOB comparisons.
async fn durable_state(pool: &SqlitePool, exclude_sie_writes: bool) -> Vec<(String, Vec<String>)> {
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .fetch_all(pool)
            .await
            .unwrap();
    let mut state = Vec::new();
    for table in tables {
        let columns: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
        ))
        .fetch_all(pool)
        .await
        .unwrap();
        let columns = columns
            .iter()
            .map(|c| format!("json_array(typeof(\"{c}\"), CASE WHEN typeof(\"{c}\")='blob' THEN hex(\"{c}\") ELSE \"{c}\" END)"))
            .collect::<Vec<_>>()
            .join(",");
        let filter = match table.as_str() {
            "local_jobs" if exclude_sie_writes => " WHERE job_type!='sie_export_create'",
            "audit_events" if exclude_sie_writes => " WHERE action!='sie_export_create'",
            _ => "",
        };
        let rows = sqlx::query_scalar(&format!(
            "SELECT json_array({columns}) FROM \"{table}\"{filter} ORDER BY 1"
        ))
        .fetch_all(pool)
        .await
        .unwrap();
        state.push((table, rows));
    }
    state
}

async fn export(fixture: &CashFixture, key: &str) -> PathBuf {
    let before = durable_state(&fixture.pool, true).await;
    let summary = sie_export_create(&fixture.pool, &fixture.workspace, &input(key))
        .await
        .expect("public SIE export");
    assert_eq!(durable_state(&fixture.pool, true).await, before);
    let path = PathBuf::from(&summary.export_path);
    if path.is_absolute() {
        path
    } else {
        fixture.dir.path().join("exports").join(path)
    }
}

fn header(path: &std::path::Path) -> String {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .find(|line| line.starts_with("#RAR "))
        .expect("actual file has fiscal-year header")
        .to_owned()
}

async fn receive(fixture: &CashFixture, short_year: bool) {
    let date = if short_year {
        "2026-06-20"
    } else {
        "2026-01-20"
    };
    let pdf = if short_year {
        fixture::synthetic_bank_pdf_for(date, "SYNTHETIC-SIE-JUNE-RECEIPT", "2026-0001")
    } else {
        fixture::synthetic_bank_pdf()
    };
    let document = documents::store_document_bytes(
        &fixture.pool,
        &fixture.workspace,
        &pdf,
        "SYNTHETIC-sie-receipt.pdf",
        "application/pdf",
    )
    .await
    .unwrap();
    cash::invoice_cash_receipt_record(
        &fixture.pool,
        &fixture.workspace,
        &CashReceiptRecordInput {
            invoice_id: fixture.issued.id.clone(),
            document_id: document.id,
            idempotency_key: "sie-public-receipt".into(),
            facts: CashReceiptFacts {
                actual_received_amount_minor: Some(1_250_000),
                actual_received_on: Some(date.into()),
                currency: Some("SEK".into()),
                received_already: Some(true),
                bank_receipt_identity: Some(BankReceiptIdentity {
                    bank_id: "SYNTHETIC-TEST-BANK".into(),
                    receiving_account_reference: "SYNTHETIC-BUSINESS-ACCOUNT-001".into(),
                    transaction_reference: if short_year {
                        "SYNTHETIC-SIE-JUNE-RECEIPT"
                    } else {
                        "SYNTHETIC-TXN-20260120-001"
                    }
                    .into(),
                }),
                source_entry_locator: Some("page 1".into()),
                bank_pdf_matches_receipt_confirmed: Some(true),
                issued_case_still_applies_confirmed: Some(true),
                no_other_receipts_or_adjustments_confirmed: Some(true),
            },
        },
    )
    .await
    .expect("public full receipt with actual synthetic source facts");
}

#[tokio::test]
async fn approved_short_first_year_replays_exact_bytes_after_reopen() {
    let fixture = CashFixture::issued_dates("2026-06-01", "2026-06-10", "2026-06-15").await;
    receive(&fixture, true).await;
    let stored: (String, String) = sqlx::query_as(
        "SELECT starts_on,ends_on FROM fiscal_years WHERE workspace_id=?1 AND id='fy-' || ?1 || '-2026'",
    )
    .bind(&fixture.workspace)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(stored, ("2026-06-01".into(), "2026-12-31".into()));
    let path = export(&fixture, "short-first-year").await;
    println!(
        "PUBLIC SIE: reviewed/stored June 1 to December 31; actual file header: {}",
        header(&path)
    );
    assert_eq!(header(&path), "#RAR 0 20260601 20261231");
    let bytes = fs::read(&path).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("#VER \"A\" \"1\" 20260620"));
    assert!(String::from_utf8_lossy(&bytes).contains("#TRANS 1930 {} 12500.00 20260620"));
    assert!(String::from_utf8_lossy(&bytes).contains("#TRANS 2611 {} -2500.00 20260620"));
    assert!(String::from_utf8_lossy(&bytes).contains("#TRANS 3041 {} -10000.00 20260620"));
    assert_eq!(export(&fixture, "short-first-year").await, path);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fixture.pool.close().await;
    let reopened = CashFixture {
        pool: connect_workspace(&fixture.dir.path().join("workspace.sqlite"))
            .await
            .unwrap(),
        ..fixture
    };
    let before = durable_state(&reopened.pool, false).await;
    assert_eq!(export(&reopened, "short-first-year").await, path);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(durable_state(&reopened.pool, false).await, before);
}

#[tokio::test]
async fn explicit_new_export_uses_changed_metadata_without_replacing_either_existing_copy() {
    let fixture = CashFixture::issued().await;
    receive(&fixture, false).await;
    let path = export(&fixture, "calendar-preserved").await;
    assert_eq!(header(&path), "#RAR 0 20260101 20261231");
    let bytes = fs::read(&path).unwrap();
    let published_dir = fixture.dir.path().join("published");
    fs::create_dir_all(&published_dir).unwrap();
    let mut publish_input = input("calendar-preserved");
    publish_input.export_directory = Some(published_dir.to_string_lossy().into());
    let published = sie_export_create(&fixture.pool, &fixture.workspace, &publish_input)
        .await
        .unwrap();
    assert_eq!(fs::read(&published.export_path).unwrap(), bytes);
    // Deliberate damaged/changed metadata simulation, NOT cash-origin setup or authority.
    sqlx::query("UPDATE fiscal_years SET starts_on='2026-06-01' WHERE workspace_id=?1 AND id='fy-' || ?1 || '-2026'")
        .bind(&fixture.workspace).execute(&fixture.pool).await.unwrap();
    export(&fixture, "calendar-preserved").await;
    assert_eq!(
        fs::read(&path).unwrap(),
        bytes,
        "existing January artifact must remain byte-identical"
    );
    let before = durable_state(&fixture.pool, true).await;
    sie_export_create(&fixture.pool, &fixture.workspace, &publish_input)
        .await
        .unwrap();
    assert_eq!(durable_state(&fixture.pool, true).await, before);
    assert_eq!(
        fs::read(&published.export_path).unwrap(),
        bytes,
        "published retry must copy the existing bytes, not render today's narrower dates"
    );
    let mut new_request = input("narrow-year");
    new_request.export_directory = publish_input.export_directory.clone();
    let new_copy = sie_export_create(&fixture.pool, &fixture.workspace, &new_request)
        .await
        .unwrap();
    assert_eq!(new_copy.voucher_count, published.voucher_count);
    assert_eq!(new_copy.account_count, published.account_count);
    assert_ne!(new_copy.export_path, published.export_path);
    assert_eq!(
        header(new_copy.export_path.as_ref()),
        "#RAR 0 20260601 20261231"
    );
    let new_path = export(&fixture, "narrow-year").await;
    assert_ne!(new_path, path);
    assert_eq!(header(&new_path), "#RAR 0 20260601 20261231");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&published.export_path).unwrap(), bytes);
}

#[tokio::test]
async fn external_io_failure_can_retry_original_after_a_new_posting() {
    let fixture = CashFixture::issued().await;
    let unavailable = fixture.dir.path().join("not-a-directory");
    fs::write(&unavailable, b"leave untouched").unwrap();
    let mut request = input("external-io-failure");
    request.export_directory = Some(unavailable.to_string_lossy().into_owned());
    let error = sie_export_create(&fixture.pool, &fixture.workspace, &request)
        .await
        .expect_err("destination is not a directory");
    assert_eq!(error.code, "sie_export_destination_unavailable");
    let original = export(&fixture, "external-io-failure").await;
    let before_receipt = fs::read(&original).unwrap();
    assert!(!String::from_utf8_lossy(&before_receipt).contains("#VER "));

    receive(&fixture, false).await;
    request.export_directory = Some(
        fixture
            .dir
            .path()
            .join("recovered")
            .to_string_lossy()
            .into_owned(),
    );
    let published = sie_export_create(&fixture.pool, &fixture.workspace, &request)
        .await
        .unwrap();
    assert_eq!(published.voucher_count, 0);
    assert_eq!(fs::read(published.export_path).unwrap(), before_receipt);
    assert_eq!(fs::read(&original).unwrap(), before_receipt);
    assert_eq!(fs::read(unavailable).unwrap(), b"leave untouched");
    let new_path = export(&fixture, "after-posting").await;
    assert_ne!(new_path, original);
    assert!(fs::read_to_string(new_path).unwrap().contains("#VER "));
}

#[tokio::test]
async fn rejects_same_size_tampering_and_never_adopts_legacy_bytes() {
    let fixture = CashFixture::issued().await;
    let path = export(&fixture, "tampered-original").await;
    let mut bytes = fs::read(&path).unwrap();
    bytes[0] ^= 1;
    fs::write(&path, &bytes).unwrap();

    let legacy = path.with_file_name(format!("sie-{}-2026.se", fixture.workspace));
    fs::write(&legacy, b"historical bytes").unwrap();
    let legacy_path = format!("sie/{}", legacy.file_name().unwrap().to_str().unwrap());
    sqlx::query("INSERT INTO local_jobs (id,workspace_id,job_type,status,idempotency_key,payload_json) VALUES (?1,?2,'sie_export_create','succeeded','legacy',?3)")
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&fixture.workspace)
        .bind(serde_json::json!({"fiscalYear":2026,"summary":{
            "fiscalYear":2026,"exportPath":legacy_path,"voucherCount":0,"accountCount":0
        }}).to_string())
        .execute(&fixture.pool).await.unwrap();

    let before = durable_state(&fixture.pool, false).await;
    for key in ["tampered-original", "legacy"] {
        let error = sie_export_create(&fixture.pool, &fixture.workspace, &input(key))
            .await
            .expect_err("unverified files cannot be replayed");
        assert_eq!(error.code, "sie_export_unverified");
    }
    assert_eq!(durable_state(&fixture.pool, false).await, before);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_ne!(export(&fixture, "replacement").await, path);
    assert_eq!(fs::read(legacy).unwrap(), b"historical bytes");
}

#[tokio::test]
async fn destination_collision_preserves_older_file_and_retry_can_choose_another_folder() {
    let fixture = CashFixture::issued().await;
    let path = export(&fixture, "destination-collision").await;
    let bytes = fs::read(&path).unwrap();
    let directory = fixture.dir.path().join("collision");
    fs::create_dir(&directory).unwrap();
    let occupied = directory.join(path.file_name().unwrap());
    let mut other_bytes = bytes.clone();
    other_bytes[0] ^= 1;
    fs::write(&occupied, &other_bytes).unwrap();
    let before = durable_state(&fixture.pool, false).await;
    let mut request = input("destination-collision");
    request.export_directory = Some(directory.to_string_lossy().into_owned());
    let error = sie_export_create(&fixture.pool, &fixture.workspace, &request)
        .await
        .expect_err("must not clobber an occupied name");
    assert_eq!(error.code, "sie_export_destination_conflict");
    request.export_directory = Some(
        fixture
            .dir
            .path()
            .join("other")
            .to_string_lossy()
            .into_owned(),
    );
    let copied = sie_export_create(&fixture.pool, &fixture.workspace, &request)
        .await
        .unwrap();
    assert_eq!(fs::read(copied.export_path).unwrap(), bytes);
    assert_eq!(fs::read(occupied).unwrap(), other_bytes);
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(durable_state(&fixture.pool, false).await, before);
}

#[tokio::test]
async fn concurrent_exports_share_one_identity_per_key_without_leaking_losing_files() {
    let fixture = CashFixture::issued().await;
    let mut same = input("same-key");
    same.export_directory = Some(
        fixture
            .dir
            .path()
            .join("published")
            .to_string_lossy()
            .into_owned(),
    );
    let different = input("different-key");
    let (a, b, c) = tokio::join!(
        sie_export_create(&fixture.pool, &fixture.workspace, &same),
        sie_export_create(&fixture.pool, &fixture.workspace, &same),
        sie_export_create(&fixture.pool, &fixture.workspace, &different)
    );
    let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
    assert_eq!(a.export_path, b.export_path);
    let internal = export(&fixture, "same-key").await;
    assert_eq!(
        fs::read(a.export_path).unwrap(),
        fs::read(&internal).unwrap()
    );
    assert_ne!(
        internal.file_name(),
        std::path::Path::new(&c.export_path).file_name()
    );
    assert_eq!(fs::read_dir(internal.parent().unwrap()).unwrap().count(), 2);
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM local_jobs WHERE job_type='sie_export_create'),
                (SELECT count(*) FROM audit_events WHERE action='sie_export_create')",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(counts, (2, 2));
}

#[tokio::test]
async fn audit_failure_rolls_back_export_and_allows_clean_retry() {
    let fixture = CashFixture::issued().await;
    sqlx::query("CREATE TRIGGER reject_sie_audit BEFORE INSERT ON audit_events WHEN NEW.action='sie_export_create' BEGIN SELECT RAISE(ABORT, 'controlled audit failure'); END")
        .execute(&fixture.pool).await.unwrap();
    let before = durable_state(&fixture.pool, false).await;
    let error = sie_export_create(&fixture.pool, &fixture.workspace, &input("audit-failure"))
        .await
        .expect_err("audit fault must stop publication");
    assert_eq!(error.code, "storage_error");
    assert_eq!(durable_state(&fixture.pool, false).await, before);
    assert_eq!(
        fs::read_dir(fixture.dir.path().join("exports/sie"))
            .unwrap()
            .count(),
        0
    );
    sqlx::query("DROP TRIGGER reject_sie_audit")
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert!(export(&fixture, "audit-failure").await.is_file());
}

#[tokio::test]
async fn malformed_reversed_or_foreign_year_metadata_fails_closed() {
    let fixture = CashFixture::issued_dates("2026-06-01", "2026-06-10", "2026-06-15").await;
    let missing_path = export(&fixture, "missing-invalid-year").await;
    fs::remove_file(&missing_path).unwrap();
    for (start, end) in [
        ("", "2026-12-31"),
        ("2026-6-01", "2026-12-31"),
        ("2026-02-30", "2026-12-31"),
        ("2026-06-01", "2026-13-01"),
        ("2026-06-01", ""),
        ("2026-12-31", "2026-06-01"),
    ] {
        sqlx::query("UPDATE fiscal_years SET starts_on=?1,ends_on=?2 WHERE workspace_id=?3 AND id='fy-' || ?3 || '-2026'")
            .bind(start).bind(end).bind(&fixture.workspace).execute(&fixture.pool).await.unwrap();
        let before = durable_state(&fixture.pool, false).await;
        for (key, code) in [
            ("invalid-year", "validation_error"),
            ("missing-invalid-year", "sie_export_unverified"),
        ] {
            let error = sie_export_create(&fixture.pool, &fixture.workspace, &input(key))
                .await
                .expect_err("new exports require valid bounds; retry requires original bytes");
            assert_eq!(error.code, code);
            assert_eq!(durable_state(&fixture.pool, false).await, before);
            assert!(!missing_path.exists());
        }
    }
    // Existing helper resolves a deterministic ID: an ID alone is not scope authority.
    sqlx::query("INSERT INTO workspaces(id,name,database_path,documents_path,exports_path) VALUES('foreign','foreign','unused','unused','unused')")
        .execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO workspaces(id,name,database_path,documents_path,exports_path) VALUES('requester','requester','requester-unused','requester-unused','requester-unused')")
        .execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO fiscal_years(id,workspace_id,starts_on,ends_on,status) VALUES('fy-requester-2026','foreign','2026-06-01','2026-12-31','open')")
        .execute(&fixture.pool).await.unwrap();
    let before = durable_state(&fixture.pool, false).await;
    let error = sie_export_create(&fixture.pool, "requester", &input("foreign-year"))
        .await
        .expect_err("foreign fiscal-year row must fail closed");
    assert_eq!(error.code, "validation_error");
    assert_eq!(durable_state(&fixture.pool, false).await, before);
    assert!(!missing_path.exists());
}
