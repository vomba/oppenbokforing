//! Exercise approval persistence without authorizing any tax preparation case.
use super::*;

async fn state(pool: &SqlitePool) -> (String, Option<String>, String, i64, i64) {
    sqlx::query_as(
        "SELECT vr.status, vr.approved_at, fp.status,
            (SELECT COUNT(*) FROM audit_events WHERE action='vat_return_approved'),
            (SELECT COUNT(*) FROM local_jobs WHERE job_type='vat_return_approve')
         FROM vat_returns vr JOIN fiscal_periods fp ON fp.id=vr.fiscal_period_id WHERE vr.id='return'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn persistence_failure_rolls_back_status_lock_audit_and_replay_together() {
    for (name, trigger) in [
        (
            "reject_approval_audit",
            "CREATE TRIGGER reject_approval_audit BEFORE INSERT ON audit_events WHEN NEW.action='vat_return_approved' BEGIN SELECT RAISE(ABORT, 'test audit failure'); END",
        ),
        (
            "reject_approval_replay",
            "CREATE TRIGGER reject_approval_replay BEFORE INSERT ON local_jobs WHEN NEW.job_type='vat_return_approve' BEGIN SELECT RAISE(ABORT, 'test replay failure'); END",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("workspace.sqlite");
        let pool = crate::db::connect_workspace(&database).await.unwrap();
        sqlx::query("INSERT INTO workspaces(id,name,database_path,documents_path,exports_path) VALUES ('w','Fixture',?1,'documents','exports')")
            .bind(database.to_string_lossy().as_ref()).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO fiscal_years(id,workspace_id,starts_on,ends_on,status) VALUES ('year','w','2026-01-01','2026-12-31','open')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO fiscal_periods(id,workspace_id,fiscal_year_id,period_key,starts_on,ends_on,status) VALUES ('period','w','year','2026','2026-01-01','2026-12-31','open')").execute(&pool).await.unwrap();
        let inserted = sqlx::query("INSERT INTO vat_returns(id,workspace_id,fiscal_period_id,status,rule_version_id,review_revision) SELECT 'return','w','period','draft',id,'review' FROM rule_versions WHERE tax_year=2026 AND status='active'")
            .execute(&pool).await.unwrap();
        assert_eq!(inserted.rows_affected(), 1);
        sqlx::query(trigger).execute(&pool).await.unwrap();

        let input = VatReturnApproveInput {
            vat_return_id: "return".into(),
            reviewed_revision: "review".into(),
            idempotency_key: "approve".into(),
        };
        let before = state(&pool).await;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let err = persist_new_approval_tx(&mut tx, "w", "period", &input, "approve")
            .await
            .expect_err("trigger must abort the write");
        assert_eq!(err.code, "storage_error");
        // Match the public command's early-return rollback, not a compensating update.
        drop(tx);
        assert_eq!(state(&pool).await, before);
        sqlx::query(&format!("DROP TRIGGER {name}")).execute(&pool).await.unwrap();

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        persist_new_approval_tx(&mut tx, "w", "period", &input, "approve").await.unwrap();
        tx.commit().await.unwrap();
        let (status, approved_at, period, audits, jobs) = state(&pool).await;
        assert_eq!((status.as_str(), period.as_str(), audits, jobs), ("approved", "locked", 1, 1));
        assert!(approved_at.is_some());
        pool.close().await;
    }
}
