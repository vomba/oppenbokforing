//! Explicit engineering history for consumers of an already-approved VAT return.
//! This fixture is not preparation evidence and must never test approval authority.

use oppenbokforing_desktop_lib::{
    error::AppError,
    vat::{self, VatReturnGetInput, VatReturnSummary},
};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

/// Retain a draft's exact reviewed rows as historical approved state using SQL.
/// No approval call, recalculation, profile/rule change, trigger bypass, or new
/// validation provenance is involved. Call only for positive downstream setup.
/// The supplied key identifies the seeded historical approval replay, not a new
/// approval attempt. Legacy history without a review should be seeded separately.
pub async fn seed_historical_vat_approval(
    pool: &SqlitePool,
    workspace: &str,
    draft: &VatReturnSummary,
    idempotency_key: &str,
) -> Result<VatReturnSummary, AppError> {
    assert_eq!(draft.status, "draft", "history seeding is not a replay API");
    let revision = draft
        .review_revision
        .as_deref()
        .expect("explicit retained review");
    assert!(!idempotency_key.trim().is_empty());
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row = sqlx::query(
        "SELECT vr.status, vr.review_revision, vr.review_snapshot_json, vr.review_snapshot_hash, fp.status AS period_status, fp.ends_on FROM vat_returns vr JOIN fiscal_periods fp ON fp.id=vr.fiscal_period_id WHERE vr.id=?1 AND vr.workspace_id=?2 AND fp.id=?3 AND fp.workspace_id=?2",
    )
    .bind(&draft.id).bind(workspace).bind(&draft.fiscal_period_id)
    .fetch_one(&mut *tx).await?;
    assert_eq!(row.get::<String, _>("status"), "draft");
    assert_eq!(row.get::<String, _>("period_status"), "open");
    assert_eq!(row.get::<String, _>("review_revision"), revision);
    let snapshot: String = row.get("review_snapshot_json");
    let hash: String = row.get("review_snapshot_hash");
    let boxes: Vec<(String, String, i64, Option<String>)> = sqlx::query_as(
        "SELECT id, box_code, amount_minor, source_query_hash FROM vat_return_boxes WHERE vat_return_id=?1 ORDER BY box_code, id",
    ).bind(&draft.id).fetch_all(&mut *tx).await?;
    // Deterministic historical timestamp, not a claim that approval occurred now.
    let approved_at = format!("{} 23:59:59", row.get::<String, _>("ends_on"));
    let updated = sqlx::query("UPDATE vat_returns SET status='approved', approved_at=?1 WHERE id=?2 AND workspace_id=?3 AND status='draft'")
        .bind(&approved_at).bind(&draft.id).bind(workspace).execute(&mut *tx).await?;
    assert_eq!(updated.rows_affected(), 1);
    let locked = sqlx::query("UPDATE fiscal_periods SET status='locked' WHERE id=?1 AND workspace_id=?2 AND status='open'")
        .bind(&draft.fiscal_period_id).bind(workspace).execute(&mut *tx).await?;
    assert_eq!(locked.rows_affected(), 1);
    sqlx::query("INSERT INTO audit_events(id,workspace_id,action,resource_type,resource_id,metadata_json,created_at) VALUES(?1,?2,'vat_return_approved','vat_return',?3,?4,?5)")
        .bind(Uuid::new_v4().to_string()).bind(workspace).bind(&draft.id)
        .bind(serde_json::json!({"fiscalPeriodId":draft.fiscal_period_id,"reviewRevision":revision,"historicalEngineeringFixture":true}).to_string())
        .bind(&approved_at).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO local_jobs(id,workspace_id,job_type,status,payload_json,idempotency_key,created_at,updated_at) VALUES(?1,?2,'vat_return_approve','succeeded',?3,?4,?5,?5)")
        .bind(Uuid::new_v4().to_string()).bind(workspace)
        .bind(serde_json::json!({"vatReturnId":draft.id,"reviewedRevision":revision}).to_string())
        .bind(idempotency_key).bind(&approved_at).execute(&mut *tx).await?;
    let retained: (String, String, String, String) = sqlx::query_as("SELECT review_revision, review_snapshot_json, review_snapshot_hash, approved_at FROM vat_returns WHERE id=?1")
        .bind(&draft.id).fetch_one(&mut *tx).await?;
    assert_eq!(
        retained,
        (revision.to_string(), snapshot, hash, approved_at)
    );
    let retained_boxes: Vec<(String, String, i64, Option<String>)> = sqlx::query_as(
        "SELECT id, box_code, amount_minor, source_query_hash FROM vat_return_boxes WHERE vat_return_id=?1 ORDER BY box_code, id",
    ).bind(&draft.id).fetch_all(&mut *tx).await?;
    assert_eq!(
        boxes, retained_boxes,
        "history must not replace reviewed box rows"
    );
    tx.commit().await?;
    let approved = vat::vat_return_get(
        pool,
        workspace,
        &VatReturnGetInput {
            vat_return_id: draft.id.clone(),
        },
    )
    .await?;
    let mut expected = draft.clone();
    expected.status = "approved".into();
    assert_eq!(
        serde_json::to_value(&approved).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
    Ok(approved)
}
