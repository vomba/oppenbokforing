use chrono::Utc;
use serde::{Deserialize, Serialize};
use specta::Type;
use sqlx::SqlitePool;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use uuid::Uuid;

use sha2::{Digest, Sha256};

use crate::{
    audit::{record_event, record_event_tx},
    error::AppError,
    sie,
    workspace::{
        ensure_path_within_root, reject_path_traversal, resolve_workspace_exports_dir,
        safe_join_under,
    },
    year_end::{self, YearEndPackageFindInput},
};

mod publication;

const MANIFEST_VERSION: u32 = 1;
const JOB_ACCOUNTANT_EXPORT: &str = "accountant_package_export_create";
const MAX_VALIDATE_HASH_BYTES: u64 = 52_428_800;
const MAX_MANIFEST_BYTES: u64 = 1_048_576;

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AccountantPackageEntry {
    pub relative_path: String,
    pub sha256: String,
    pub bytes: u64,
    pub entry_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AccountantPackageManifest {
    pub version: u32,
    pub workspace_id: String,
    pub workspace_name: String,
    pub fiscal_year: i32,
    pub created_at: String,
    pub entries: Vec<AccountantPackageEntry>,
    pub manifest_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AccountantPackageExportSummary {
    pub package_path: String,
    pub manifest: AccountantPackageManifest,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AccountantPackageValidateSummary {
    pub valid: bool,
    pub workspace_id: String,
    pub workspace_name: String,
    pub fiscal_year: i32,
    pub entry_count: usize,
    pub manual_fallback_hint: String,
}

#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AccountantPackageExportCreateInput {
    pub fiscal_year: i32,
    pub idempotency_key: String,
    pub export_directory: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AccountantPackageImportValidateInput {
    pub package_path: String,
}

fn normalize_idempotency_key(key: &str) -> Result<String, AppError> {
    Ok(crate::idempotency::normalize_idempotency_key(key)?.to_string())
}

fn hash_file(path: &Path, max_bytes: Option<u64>) -> Result<(String, u64), AppError> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    let mut bytes = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        if let Some(limit) = max_bytes {
            if bytes > limit {
                return Err(AppError::validation(
                    "Package entry exceeds size limit",
                    "packagePath",
                ));
            }
        }
        hasher.update(&buffer[..read]);
    }
    Ok((format!("{:x}", hasher.finalize()), bytes))
}

fn hash_string(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn resolve_package_path(
    package_path: &str,
    exports_path: &str,
    database_path: &str,
) -> Result<PathBuf, AppError> {
    reject_path_traversal(package_path, "packagePath")?;
    let export_root = resolve_workspace_exports_dir(exports_path, database_path)?;
    let path = PathBuf::from(package_path);
    if path.is_absolute() {
        // Absolute paths come from the native folder/file picker (export→validate
        // round-trip). Bound blast radius by requiring a real file; package entries
        // are still confined under the manifest directory via ensure_path_within_root.
        if !path.is_file() {
            return Err(AppError::validation(
                "Package manifest file not found",
                "packagePath",
            ));
        }
        return path
            .canonicalize()
            .map_err(|_| AppError::validation("Package manifest file not found", "packagePath"));
    }
    let joined = safe_join_under(&export_root, package_path, "packagePath")?;
    if joined.exists() {
        ensure_path_within_root(&joined, &export_root, "packagePath")?;
    }
    Ok(joined)
}

fn idempotency_fiscal_year_mismatch() -> AppError {
    AppError::validation(
        "Idempotency key was already used for a different fiscal year",
        "idempotencyKey",
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdempotentAccountantExportPayload {
    fiscal_year: i32,
    package_path: String,
    manifest: AccountantPackageManifest,
}

async fn check_accountant_export_idempotency(
    pool: &SqlitePool,
    workspace_id: &str,
    idempotency_key: &str,
) -> Result<Option<IdempotentAccountantExportPayload>, AppError> {
    let payload: Option<String> = sqlx::query_scalar(
        r#"
        SELECT payload_json FROM local_jobs
        WHERE workspace_id = ?1 AND job_type = ?2 AND idempotency_key = ?3
        LIMIT 1
        "#,
    )
    .bind(workspace_id)
    .bind(JOB_ACCOUNTANT_EXPORT)
    .bind(idempotency_key)
    .fetch_optional(pool)
    .await?;

    let Some(json) = payload else {
        return Ok(None);
    };

    let parsed: IdempotentAccountantExportPayload =
        serde_json::from_str(&json).map_err(|e| AppError::internal(e.to_string()))?;
    Ok(Some(parsed))
}

async fn write_accountant_package_files(
    pool: &SqlitePool,
    workspace_id: &str,
    input: &AccountantPackageExportCreateInput,
    package_root: &Path,
    rel_package_path: &str,
) -> Result<AccountantPackageExportSummary, AppError> {
    let ledger = sie::render_workspace_ledger(pool, workspace_id, input.fiscal_year).await?;

    let (workspace_name, exports_path, database_path): (String, String, String) = sqlx::query_as(
        r#"
            SELECT name, exports_path, database_path FROM workspaces WHERE id = ?1 LIMIT 1
            "#,
    )
    .bind(workspace_id)
    .fetch_one(pool)
    .await?;

    let export_root = resolve_workspace_exports_dir(&exports_path, &database_path)?;
    let mut entries = Vec::new();

    let sie_dest = package_root.join("ledger.sie");
    fs::write(&sie_dest, ledger).map_err(AppError::from)?;
    let (sie_hash, sie_bytes) = hash_file(&sie_dest, None)?;
    entries.push(AccountantPackageEntry {
        relative_path: "ledger.sie".to_string(),
        sha256: sie_hash,
        bytes: sie_bytes,
        entry_type: "sie".to_string(),
    });

    if let Some(year_end) = year_end::year_end_package_find_by_fiscal_year(
        pool,
        workspace_id,
        &YearEndPackageFindInput {
            fiscal_year: input.fiscal_year,
        },
    )
    .await?
    {
        if let Some(export_path) = year_end.export_path {
            let src = export_root.join(&export_path);
            if src.exists() {
                let dest = package_root.join("year-end-package.json");
                fs::copy(&src, &dest).map_err(AppError::from)?;
                let (hash, bytes) = hash_file(&dest, None)?;
                entries.push(AccountantPackageEntry {
                    relative_path: "year-end-package.json".to_string(),
                    sha256: hash,
                    bytes,
                    entry_type: "year_end".to_string(),
                });
            }
        }
    }

    let evidence_index = serde_json::json!({
        "workspaceId": workspace_id,
        "fiscalYear": input.fiscal_year,
        "generatedAt": Utc::now().to_rfc3339(),
        "sieExportPath": "ledger.sie",
        "entries": entries,
    });
    let evidence_path = package_root.join("evidence-index.json");
    fs::write(
        &evidence_path,
        serde_json::to_string_pretty(&evidence_index)
            .map_err(|e| AppError::internal(e.to_string()))?,
    )
    .map_err(AppError::from)?;
    let (evidence_hash, evidence_bytes) = hash_file(&evidence_path, None)?;
    entries.push(AccountantPackageEntry {
        relative_path: "evidence-index.json".to_string(),
        sha256: evidence_hash,
        bytes: evidence_bytes,
        entry_type: "evidence_index".to_string(),
    });

    let manifest_body = serde_json::json!({
        "version": MANIFEST_VERSION,
        "workspaceId": workspace_id,
        "workspaceName": workspace_name,
        "fiscalYear": input.fiscal_year,
        "createdAt": Utc::now().to_rfc3339(),
        "entries": entries,
    });
    let manifest_sha256 = hash_string(&manifest_body.to_string());
    let manifest = AccountantPackageManifest {
        version: MANIFEST_VERSION,
        workspace_id: workspace_id.to_string(),
        workspace_name: workspace_name.clone(),
        fiscal_year: input.fiscal_year,
        created_at: manifest_body["createdAt"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        entries: entries.clone(),
        manifest_sha256: manifest_sha256.clone(),
    };

    let manifest_path = package_root.join("manifest.json");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).map_err(|e| AppError::internal(e.to_string()))?,
    )
    .map_err(AppError::from)?;

    Ok(AccountantPackageExportSummary {
        package_path: rel_package_path.to_string(),
        manifest,
    })
}

fn invalid_cached_package() -> AppError {
    AppError::validation(
        "Completed accountant package cannot be verified. Create a new accountant package.",
        "packagePath",
    )
}

// Check every component before opening a file: canonical containment alone would
// accept symlinks to other files or directories within the export root.
fn cached_regular_file(root: &Path, relative: &str) -> Result<PathBuf, AppError> {
    if relative.contains('\\')
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid_cached_package());
    }
    let path = safe_join_under(root, relative, "packagePath")?;
    let mut probe = root.to_path_buf();
    let mut parts = Path::new(relative).components().peekable();
    while let Some(part) = parts.next() {
        probe.push(part);
        let kind = fs::symlink_metadata(&probe)?.file_type();
        if kind.is_symlink()
            || (parts.peek().is_some() && !kind.is_dir())
            || (parts.peek().is_none() && !kind.is_file())
        {
            return Err(invalid_cached_package());
        }
    }
    ensure_path_within_root(&path, root, "packagePath")?;
    Ok(path)
}

fn verify_cached_package(
    export_root: &Path,
    workspace_id: &str,
    cached: &IdempotentAccountantExportPayload,
) -> Result<AccountantPackageExportSummary, AppError> {
    let expected = &cached.manifest;
    if expected.version != MANIFEST_VERSION
        || expected.workspace_id != workspace_id
        || expected.fiscal_year != cached.fiscal_year
    {
        return Err(invalid_cached_package());
    }

    // Preserve historical suffixes; do not derive a new location from today's
    // writer or adopt an absolute/aliased path from the job payload.
    let parts: Vec<_> = cached.package_path.split('/').collect();
    let year_prefix = format!("{}-", cached.fiscal_year);
    if parts.len() != 3
        || parts[0] != "accountant-packages"
        || !parts[1].starts_with(&year_prefix)
        || parts[1].len() == year_prefix.len()
        || parts[2] != "manifest.json"
    {
        return Err(invalid_cached_package());
    }

    let computed = hash_string(
        &serde_json::json!({
            "version": expected.version,
            "workspaceId": expected.workspace_id,
            "workspaceName": expected.workspace_name,
            "fiscalYear": expected.fiscal_year,
            "createdAt": expected.created_at,
            "entries": expected.entries,
        })
        .to_string(),
    );
    if computed != expected.manifest_sha256 {
        return Err(invalid_cached_package());
    }

    let mut seen = std::collections::HashSet::new();
    for entry in &expected.entries {
        let expected_type = match entry.relative_path.as_str() {
            "ledger.sie" => "sie",
            "evidence-index.json" => "evidence_index",
            "year-end-package.json" => "year_end",
            _ => return Err(invalid_cached_package()),
        };
        if entry.entry_type != expected_type || !seen.insert(entry.relative_path.as_str()) {
            return Err(invalid_cached_package());
        }
    }
    if !seen.contains("ledger.sie") || !seen.contains("evidence-index.json") {
        return Err(invalid_cached_package());
    }

    let manifest_path = cached_regular_file(export_root, &cached.package_path)?;
    let package_root = manifest_path.parent().ok_or_else(invalid_cached_package)?;
    verify_package_contents(package_root, expected)?;

    Ok(AccountantPackageExportSummary {
        package_path: cached.package_path.clone(),
        manifest: expected.clone(),
    })
}

fn verify_package_contents(
    package_root: &Path,
    expected: &AccountantPackageManifest,
) -> Result<(), AppError> {
    let kind = fs::symlink_metadata(package_root)?.file_type();
    if !kind.is_dir() || kind.is_symlink() {
        return Err(invalid_cached_package());
    }
    let manifest_path = cached_regular_file(package_root, "manifest.json")?;
    if fs::metadata(&manifest_path)?.len() > MAX_MANIFEST_BYTES {
        return Err(invalid_cached_package());
    }
    let mut manifest_bytes = Vec::new();
    fs::File::open(&manifest_path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut manifest_bytes)?;
    if manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(invalid_cached_package());
    }
    let on_disk: serde_json::Value =
        serde_json::from_slice(&manifest_bytes).map_err(|_| invalid_cached_package())?;
    let expected_value =
        serde_json::to_value(expected).map_err(|e| AppError::internal(e.to_string()))?;
    if on_disk != expected_value {
        return Err(invalid_cached_package());
    }

    for entry in &expected.entries {
        let path = cached_regular_file(package_root, &entry.relative_path)?;
        if fs::metadata(&path)?.len() != entry.bytes {
            return Err(invalid_cached_package());
        }
        let (hash, bytes) = hash_file(&path, Some(entry.bytes))?;
        if bytes != entry.bytes || hash != entry.sha256 {
            return Err(invalid_cached_package());
        }
    }

    Ok(())
}

async fn replay_accountant_package(
    pool: &SqlitePool,
    workspace_id: &str,
    input: &AccountantPackageExportCreateInput,
    cached: &IdempotentAccountantExportPayload,
) -> Result<AccountantPackageExportSummary, AppError> {
    let (exports_path, database_path): (String, String) = sqlx::query_as(
        r#"
        SELECT exports_path, database_path FROM workspaces WHERE id = ?1 LIMIT 1
        "#,
    )
    .bind(workspace_id)
    .fetch_one(pool)
    .await?;

    // The shared resolver creates a missing exports directory. Cached replay
    // must fail read-only instead, even when the entire exports tree is gone.
    let verify_exports_path = exports_path.clone();
    let verify_database_path = database_path.clone();
    let verify_workspace_id = workspace_id.to_owned();
    let cached = cached.clone();
    let summary = tokio::task::spawn_blocking(move || {
        if !fs::metadata(&verify_exports_path).is_ok_and(|metadata| metadata.is_dir()) {
            return Err(invalid_cached_package());
        }
        let export_root =
            resolve_workspace_exports_dir(&verify_exports_path, &verify_database_path)
                .map_err(|_| invalid_cached_package())?;
        verify_cached_package(&export_root, &verify_workspace_id, &cached)
            .map_err(|_| invalid_cached_package())
    })
    .await
    .map_err(crate::error::redacted_internal_from)??;

    // Unlike the general publication resolver, do not initialize settings while
    // replaying an old handoff. Pass any existing destination as an override.
    let destination = match input
        .export_directory
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(directory) => Some(directory.clone()),
        None => {
            let stored: Option<Option<String>> = sqlx::query_scalar(
                "SELECT default_export_directory FROM workspace_settings WHERE workspace_id = ?1",
            )
            .bind(workspace_id)
            .fetch_optional(pool)
            .await?;
            stored.flatten().filter(|value| !value.trim().is_empty())
        }
    };
    let Some(destination) = destination else {
        return Ok(summary);
    };
    publish_accountant_summary(
        pool,
        workspace_id,
        &exports_path,
        &database_path,
        summary,
        Some(&destination),
    )
    .await
}

fn package_directory_relative(manifest_rel: &str) -> String {
    Path::new(manifest_rel)
        .parent()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| manifest_rel.to_string())
}

async fn publish_accountant_summary(
    pool: &SqlitePool,
    workspace_id: &str,
    exports_path: &str,
    database_path: &str,
    summary: AccountantPackageExportSummary,
    export_directory: Option<&str>,
) -> Result<AccountantPackageExportSummary, AppError> {
    let Some(destination) =
        crate::paths::resolve_export_directory(pool, workspace_id, export_directory).await?
    else {
        return Ok(summary);
    };
    let export_root = resolve_workspace_exports_dir(exports_path, database_path)?;
    let workspace_id = workspace_id.to_owned();
    tokio::task::spawn_blocking(move || {
        publication::publish(&export_root, &workspace_id, summary, &destination)
    })
    .await
    .map_err(crate::error::redacted_internal_from)?
}

pub async fn accountant_package_export_create(
    pool: &SqlitePool,
    workspace_id: &str,
    input: &AccountantPackageExportCreateInput,
) -> Result<AccountantPackageExportSummary, AppError> {
    let idempotency_key = normalize_idempotency_key(&input.idempotency_key)?;

    if let Some(cached) =
        check_accountant_export_idempotency(pool, workspace_id, &idempotency_key).await?
    {
        if cached.fiscal_year != input.fiscal_year {
            return Err(idempotency_fiscal_year_mismatch());
        }
        return replay_accountant_package(pool, workspace_id, input, &cached).await;
    }

    let (exports_path, database_path): (String, String) = sqlx::query_as(
        r#"
        SELECT exports_path, database_path FROM workspaces WHERE id = ?1 LIMIT 1
        "#,
    )
    .bind(workspace_id)
    .fetch_one(pool)
    .await?;

    let export_root = resolve_workspace_exports_dir(&exports_path, &database_path)?;
    let package_dir = export_root.join("accountant-packages");
    match fs::create_dir(&package_dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    if !fs::symlink_metadata(&package_dir)?.file_type().is_dir() {
        return Err(AppError::storage("Invalid accountant package storage directory"));
    }

    // A package and its job share one collision-resistant identity. Never write
    // into the final directory, even if it already exists and looks identical.
    let job_id = Uuid::new_v4().to_string();
    let package_root = package_dir.join(format!("{}-{}", input.fiscal_year, job_id));
    let rel_package = format!(
        "accountant-packages/{}-{}/manifest.json",
        input.fiscal_year, job_id
    );
    let stage = tempfile::Builder::new()
        .prefix(".accountant-package-stage-")
        .tempdir_in(&package_dir)?;
    let summary = write_accountant_package_files(
        pool,
        workspace_id,
        input,
        stage.path(),
        &rel_package,
    )
    .await?;
    let staged_manifest = summary.manifest.clone();
    let stage = tokio::task::spawn_blocking(move || {
        publication::verify_exact_directory(stage.path(), &staged_manifest)?;
        Ok::<_, AppError>(stage)
    })
    .await
    .map_err(crate::error::redacted_internal_from)??;

    let payload = serde_json::to_string(&IdempotentAccountantExportPayload {
        fiscal_year: input.fiscal_year,
        package_path: summary.package_path.clone(),
        manifest: summary.manifest.clone(),
    })
    .map_err(|e| AppError::internal(e.to_string()))?;

    // Take the SQLite writer with the scoped insert as the first statement.
    // Only the winner may move its stage. Job and audit commit together.
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query(
        r#"
        INSERT INTO local_jobs (id, workspace_id, job_type, status, payload_json, idempotency_key)
        VALUES (?1, ?2, ?3, 'succeeded', ?4, ?5)
        ON CONFLICT (workspace_id, job_type, idempotency_key) WHERE idempotency_key IS NOT NULL
        DO NOTHING
        "#,
    )
    .bind(&job_id)
    .bind(workspace_id)
    .bind(JOB_ACCOUNTANT_EXPORT)
    .bind(&payload)
    .bind(&idempotency_key)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted == 0 {
        tx.rollback().await?;
        drop(stage);
        let cached = check_accountant_export_idempotency(pool, workspace_id, &idempotency_key)
            .await?
            .ok_or_else(invalid_cached_package)?;
        if cached.fiscal_year != input.fiscal_year {
            return Err(idempotency_fiscal_year_mismatch());
        }
        return replay_accountant_package(pool, workspace_id, input, &cached).await;
    }

    record_event_tx(
        &mut *tx,
        workspace_id,
        JOB_ACCOUNTANT_EXPORT,
        "accountant_package",
        Some(&job_id),
        &serde_json::json!({
            "packagePath": summary.package_path,
            "fiscalYear": input.fiscal_year,
            "idempotencyKey": idempotency_key,
        })
        .to_string(),
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        publication::rename_noreplace(stage.path(), &package_root).map_err(AppError::from)
    })
    .await
    .map_err(crate::error::redacted_internal_from)??;
    // A crash/failed commit after rename may leave a complete UUID orphan. Do
    // not delete or adopt it: no committed job means it is not replayable.
    tx.commit().await?;

    publish_accountant_summary(
        pool,
        workspace_id,
        &exports_path,
        &database_path,
        summary,
        input.export_directory.as_deref(),
    )
    .await
}

pub async fn accountant_package_import_validate(
    pool: &SqlitePool,
    workspace_id: &str,
    input: &AccountantPackageImportValidateInput,
) -> Result<AccountantPackageValidateSummary, AppError> {
    let (exports_path, database_path): (String, String) = sqlx::query_as(
        r#"
        SELECT exports_path, database_path FROM workspaces WHERE id = ?1 LIMIT 1
        "#,
    )
    .bind(workspace_id)
    .fetch_one(pool)
    .await?;

    let manifest_path = resolve_package_path(&input.package_path, &exports_path, &database_path)?;
    if !manifest_path.exists() {
        return Ok(AccountantPackageValidateSummary {
            valid: false,
            workspace_id: workspace_id.to_string(),
            workspace_name: String::new(),
            fiscal_year: 0,
            entry_count: 0,
            manual_fallback_hint:
                "Package manifest not found. Use SIE export or workspace backup for manual handoff."
                    .to_string(),
        });
    }

    let manifest_text = {
        let metadata = fs::metadata(&manifest_path).map_err(AppError::from)?;
        if metadata.len() > MAX_MANIFEST_BYTES {
            return Err(AppError::validation(
                "Package manifest exceeds size limit",
                "packagePath",
            ));
        }
        fs::read_to_string(&manifest_path).map_err(AppError::from)?
    };
    let manifest: AccountantPackageManifest = serde_json::from_str(&manifest_text)
        .map_err(|_| AppError::validation("Invalid accountant package manifest", "packagePath"))?;

    if manifest.version != MANIFEST_VERSION {
        return Ok(AccountantPackageValidateSummary {
            valid: false,
            workspace_id: manifest.workspace_id,
            workspace_name: manifest.workspace_name,
            fiscal_year: manifest.fiscal_year,
            entry_count: manifest.entries.len(),
            manual_fallback_hint:
                "Unsupported package version. Export a new accountant package from Settings."
                    .to_string(),
        });
    }

    let package_root = manifest_path
        .parent()
        .ok_or_else(|| AppError::validation("Invalid package path", "packagePath"))?;

    for entry in &manifest.entries {
        let file_path = safe_join_under(package_root, &entry.relative_path, "packagePath")?;
        if file_path.exists() {
            ensure_path_within_root(&file_path, package_root, "packagePath")?;
        }
        if !file_path.exists() {
            return Ok(AccountantPackageValidateSummary {
                valid: false,
                workspace_id: manifest.workspace_id.clone(),
                workspace_name: manifest.workspace_name.clone(),
                fiscal_year: manifest.fiscal_year,
                entry_count: manifest.entries.len(),
                manual_fallback_hint: format!(
                    "Missing entry {}. Re-export the accountant package or attach ledger.sie manually.",
                    entry.relative_path
                ),
            });
        }
        let (hash, _) = hash_file(&file_path, Some(MAX_VALIDATE_HASH_BYTES))?;
        if hash != entry.sha256 {
            return Ok(AccountantPackageValidateSummary {
                valid: false,
                workspace_id: manifest.workspace_id.clone(),
                workspace_name: manifest.workspace_name.clone(),
                fiscal_year: manifest.fiscal_year,
                entry_count: manifest.entries.len(),
                manual_fallback_hint: "Checksum mismatch. Re-export the package; import does not modify the live ledger.".to_string(),
            });
        }
    }

    let computed = hash_string(
        &serde_json::json!({
            "version": manifest.version,
            "workspaceId": manifest.workspace_id,
            "workspaceName": manifest.workspace_name,
            "fiscalYear": manifest.fiscal_year,
            "createdAt": manifest.created_at,
            "entries": manifest.entries,
        })
        .to_string(),
    );

    let valid = computed == manifest.manifest_sha256 && manifest.workspace_id == workspace_id;
    let workspace_mismatch = manifest.workspace_id != workspace_id;

    record_event(
        pool,
        workspace_id,
        "accountant_package_import_validate",
        "accountant_package",
        Some(&manifest.workspace_id),
        &serde_json::json!({ "valid": valid, "packagePath": input.package_path }).to_string(),
    )
    .await?;

    Ok(AccountantPackageValidateSummary {
        valid,
        workspace_id: manifest.workspace_id,
        workspace_name: manifest.workspace_name,
        fiscal_year: manifest.fiscal_year,
        entry_count: manifest.entries.len(),
        manual_fallback_hint: if valid {
            "Package validated. Review files manually; live ledger import is not performed in v1."
                .to_string()
        } else if workspace_mismatch {
            "Package belongs to a different workspace. Export a package from this workspace or open the source workspace.".to_string()
        } else {
            "Manifest checksum mismatch. Use SIE export for manual accountant handoff.".to_string()
        },
    })
}
