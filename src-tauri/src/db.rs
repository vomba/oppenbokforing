use std::path::Path;

use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    Row, SqlitePool,
};

use crate::error::AppError;

/// Lazy construction lets the ownership supervisor close even failed startup.
pub(crate) fn workspace_pool(database_path: &Path, create_if_missing: bool) -> SqlitePool {
    let connect_options = SqliteConnectOptions::new()
        .filename(database_path)
        .create_if_missing(create_if_missing);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_lazy_with(connect_options)
}

async fn configure_pool(pool: &SqlitePool) -> Result<(), AppError> {
    sqlx::query("PRAGMA foreign_keys = ON;").execute(pool).await?;
    sqlx::query("PRAGMA journal_mode = WAL;").execute(pool).await?;
    Ok(())
}

async fn run_migrations(pool: &SqlitePool) -> Result<(), AppError> {
    sqlx::migrate!("./migrations").run(pool).await?;
    Ok(())
}

/// Opens or creates a workspace database and applies migrations.
pub async fn connect_workspace(database_path: &Path) -> Result<SqlitePool, AppError> {
    let pool = workspace_pool(database_path, true);
    initialize_workspace(&pool, database_path, true).await?;
    Ok(pool)
}

/// Opens an existing workspace without creating a new database file.
/// Validates the file is a registered ÖppenBokföring workspace before migrating.
pub async fn open_existing_workspace(database_path: &Path) -> Result<SqlitePool, AppError> {
    if !database_path.exists() {
        return Err(AppError::validation(
            "Workspace database not found",
            "databasePath",
        ));
    }

    let pool = workspace_pool(database_path, false);
    initialize_workspace(&pool, database_path, false).await?;
    Ok(pool)
}

pub(crate) async fn initialize_workspace(
    pool: &SqlitePool,
    registered_path: &Path,
    create: bool,
) -> Result<(), AppError> {
    configure_pool(pool).await?;
    if create {
        return run_migrations(pool).await;
    }

    let table_exists: Option<i64> = sqlx::query_scalar(
        r#"
        SELECT 1 FROM sqlite_master
        WHERE type = 'table' AND name = 'workspaces'
        LIMIT 1
        "#,
    )
    .fetch_optional(pool)
    .await?;

    if table_exists.is_none() {
        return Err(AppError::validation(
            "Not a valid ÖppenBokföring workspace database",
            "databasePath",
        ));
    }

    let database_path_value = registered_path.to_string_lossy().to_string();
    let row = sqlx::query(
        r#"
        SELECT id FROM workspaces WHERE database_path = ?1 LIMIT 1
        "#,
    )
    .bind(&database_path_value)
    .fetch_optional(pool)
    .await?;

    if row.is_none() {
        return Err(AppError::validation(
            "Workspace not registered in database",
            "databasePath",
        ));
    }

    run_migrations(pool).await
}

/// Opt-in ownership boundary. Legacy raw-pool APIs above remain unguarded.
pub async fn connect_owned_workspace(
    database_path: &Path,
) -> Result<crate::workspace::ownership::OwnedWorkspacePool, AppError> {
    crate::workspace::ownership::open(database_path, true).await
}

/// Opens a registered workspace under the same ownership boundary as creation.
pub async fn open_owned_existing_workspace(
    database_path: &Path,
) -> Result<crate::workspace::ownership::OwnedWorkspacePool, AppError> {
    crate::workspace::ownership::open(database_path, false).await
}

/// Asserts a WAL checkpoint completed successfully before copying the database file.
pub async fn wal_checkpoint_truncate(pool: &SqlitePool) -> Result<(), AppError> {
    let row = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE);")
        .fetch_one(pool)
        .await?;

    let busy: i64 = row.try_get(0).unwrap_or(1);
    let log: i64 = row.try_get(1).unwrap_or(0);
    let checkpointed: i64 = row.try_get(2).unwrap_or(0);
    if busy != 0 {
        return Err(AppError::storage(
            "WAL checkpoint blocked by active transaction; retry backup when workspace is idle",
        ));
    }
    if log > 0 && checkpointed < log {
        return Err(AppError::storage(
            "WAL checkpoint incomplete; retry backup when workspace is idle",
        ));
    }
    Ok(())
}

/// Creates a consistent on-disk SQLite snapshot using `VACUUM INTO`.
pub async fn vacuum_database_into(pool: &SqlitePool, destination: &Path) -> Result<(), AppError> {
    if destination.exists() {
        std::fs::remove_file(destination).map_err(AppError::from)?;
    }
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(AppError::from)?;
    }
    let escaped = destination.to_string_lossy().replace('\'', "''");
    let sql = format!("VACUUM INTO '{escaped}'");
    sqlx::query(&sql).execute(pool).await?;
    Ok(())
}
