//! Headless desktop adapter. Not registered in Tauri until every workspace
//! command, child job and response is routed through an owned session.
use std::path::PathBuf;

use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::{audit::record_event, error::AppError};

use super::ownership::{
    WorkspaceActivation, WorkspaceActivationTarget, WorkspaceController, WorkspaceDrain,
    WorkspaceGeneration, WorkspaceVacancy,
};

/// Copy the selection into a request when creating it, not after delayed work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceSelection {
    Vacant(WorkspaceVacancy),
    Active(WorkspaceGeneration),
}

/// Logical identity and paths only; no handles or leases leave preparation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceMetadata {
    pub id: String,
    pub name: String,
    pub data_dir: PathBuf,
    pub database_path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct WorkspaceLifecycle {
    app_data_dir: PathBuf,
    controller: WorkspaceController<WorkspaceMetadata>,
}

impl WorkspaceLifecycle {
    pub fn new(app_data_dir: PathBuf) -> Self {
        Self {
            app_data_dir,
            controller: WorkspaceController::empty(),
        }
    }

    pub fn selection(&self) -> Option<WorkspaceSelection> {
        // Both identities are checked at admission; a concurrent state change
        // can only make this snapshot stale, never authorize a different epoch.
        self.controller
            .generation()
            .map(WorkspaceSelection::Active)
            .or_else(|| self.controller.vacancy().map(WorkspaceSelection::Vacant))
    }

    pub fn active_snapshot(&self) -> Option<(WorkspaceGeneration, WorkspaceMetadata)> {
        self.controller.active_snapshot()
    }

    pub fn begin_create(
        &self,
        expected: WorkspaceSelection,
        name: &str,
    ) -> Result<WorkspaceActivation, AppError> {
        let name = name.trim().to_owned();
        if name.is_empty() {
            return Err(AppError::validation("Workspace name is required", "name"));
        }
        let id = Uuid::new_v4().to_string();
        let data_dir = self.app_data_dir.join("workspaces").join(&id);
        let database_path = data_dir.join("workspace.sqlite");
        let target = WorkspaceActivationTarget::CreateInNewDirectory(database_path.clone());
        let metadata = WorkspaceMetadata {
            id,
            name,
            data_dir,
            database_path,
        };
        self.activate(expected, target, move |pool| prepare_new(pool, metadata))
    }

    pub fn begin_open(
        &self,
        expected: WorkspaceSelection,
        database_path: PathBuf,
    ) -> Result<WorkspaceActivation, AppError> {
        if database_path.as_os_str().is_empty() {
            return Err(AppError::validation(
                "Database path is required",
                "databasePath",
            ));
        }
        self.activate(
            expected,
            WorkspaceActivationTarget::OpenExisting(database_path.clone()),
            move |pool| prepare_existing(pool, database_path),
        )
    }

    /// Revoke admission and drain. Close audit and renderer ordering are not
    /// wired by this adapter; the owning application must provide those.
    pub fn begin_close(&self, expected: WorkspaceGeneration) -> Result<WorkspaceDrain, AppError> {
        self.controller.begin_drain(expected)
    }

    fn activate<F, Fut>(
        &self,
        expected: WorkspaceSelection,
        target: WorkspaceActivationTarget,
        prepare: F,
    ) -> Result<WorkspaceActivation, AppError>
    where
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<WorkspaceMetadata, AppError>> + Send + 'static,
    {
        match expected {
            WorkspaceSelection::Vacant(epoch) => self
                .controller
                .begin_initial_activation(epoch, target, prepare),
            WorkspaceSelection::Active(generation) => self
                .controller
                .begin_activation(generation, target, prepare),
        }
    }
}

async fn prepare_new(
    pool: SqlitePool,
    metadata: WorkspaceMetadata,
) -> Result<WorkspaceMetadata, AppError> {
    let documents = metadata.data_dir.join("documents");
    let exports = metadata.data_dir.join("exports");
    std::fs::create_dir(&documents)?;
    std::fs::create_dir(&exports)?;
    sqlx::query("INSERT INTO workspaces (id, name, database_path, documents_path, exports_path) VALUES (?1, ?2, ?3, ?4, ?5)")
        .bind(&metadata.id).bind(&metadata.name)
        .bind(metadata.database_path.to_string_lossy().as_ref())
        .bind(documents.to_string_lossy().as_ref()).bind(exports.to_string_lossy().as_ref())
        .execute(&pool).await?;
    super::ensure_workspace_ready(&pool, &metadata.id).await?;
    record_event(
        &pool,
        &metadata.id,
        "workspace_create",
        "workspace",
        Some(&metadata.id),
        &serde_json::json!({ "name": metadata.name }).to_string(),
    )
    .await?;
    Ok(metadata)
}

async fn prepare_existing(
    pool: SqlitePool,
    database_path: PathBuf,
) -> Result<WorkspaceMetadata, AppError> {
    let row = sqlx::query(
        "SELECT id, name, documents_path FROM workspaces WHERE database_path = ?1 LIMIT 1",
    )
    .bind(database_path.to_string_lossy().as_ref())
    .fetch_optional(&pool)
    .await?
    .ok_or_else(|| AppError::validation("Workspace not registered in database", "databasePath"))?;
    let data_dir = database_path
        .parent()
        .ok_or_else(|| AppError::storage("Invalid workspace database path"))?
        .to_path_buf();
    if PathBuf::from(row.get::<String, _>("documents_path")) != data_dir.join("documents") {
        return Err(AppError::validation(
            "Workspace documents path does not match database location",
            "databasePath",
        ));
    }
    let id: String = row.get("id");
    crate::backup::cleanup_stale_backup_staging_for_workspace(&pool).await?;
    record_event(&pool, &id, "workspace_open", "workspace", Some(&id), "{}").await?;
    let _ = crate::jobs::recover_stale_invoice_pdf_jobs(&pool, &id).await;
    let _ = crate::jobs::process_pending_invoice_pdf_jobs(&pool, &id).await;
    Ok(WorkspaceMetadata {
        id,
        name: row.get("name"),
        data_dir,
        database_path,
    })
}
