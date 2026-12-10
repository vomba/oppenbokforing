//! Task #47 first slice: completed handoffs are immutable, not repair inputs.
use oppenbokforing_desktop_lib::{
    accountant_package::{
        accountant_package_export_create, AccountantPackageExportCreateInput,
        AccountantPackageExportSummary,
    },
    db::connect_workspace,
    workspace::bootstrap_accounting_defaults,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};
use tempfile::{tempdir, TempDir};
use uuid::Uuid;

struct Fixture {
    _dir: TempDir,
    pool: SqlitePool,
    workspace: String,
    exports: PathBuf,
}

fn input() -> AccountantPackageExportCreateInput {
    AccountantPackageExportCreateInput {
        fiscal_year: 2026,
        idempotency_key: "completed-handoff".into(),
        export_directory: None,
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn rehash(manifest: &mut Value) {
    manifest.as_object_mut().unwrap().remove("manifestSha256");
    manifest["manifestSha256"] = digest(manifest.to_string().as_bytes()).into();
}

// Include bytes and modification times, not access times (verification reads files).
fn tree_state(root: &Path) -> Vec<(PathBuf, String, u64, SystemTime, Vec<u8>)> {
    if !root.exists() {
        return Vec::new();
    }
    let mut state = Vec::new();
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        let entry = entry.unwrap();
        let metadata = fs::symlink_metadata(entry.path()).unwrap();
        let kind = if metadata.is_symlink() {
            "symlink"
        } else if metadata.is_file() {
            "file"
        } else {
            "dir"
        };
        let bytes = if metadata.is_file() && metadata.len() <= 1_048_576 {
            fs::read(entry.path()).unwrap()
        } else if metadata.is_symlink() {
            fs::read_link(entry.path())
                .unwrap()
                .to_string_lossy()
                .as_bytes()
                .to_vec()
        } else {
            Vec::new()
        };
        state.push((
            entry.path().strip_prefix(root).unwrap().to_owned(),
            kind.into(),
            metadata.len(),
            metadata.modified().unwrap(),
            bytes,
        ));
    }
    state.sort_by(|a, b| a.0.cmp(&b.0));
    state
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempdir().unwrap();
        let exports = dir.path().join("exports");
        fs::create_dir(&exports).unwrap();
        let database = dir.path().join("workspace.sqlite");
        let pool = connect_workspace(&database).await.unwrap();
        let workspace = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO workspaces (id,name,database_path,documents_path,exports_path) VALUES (?1,'Replay fixture',?2,?3,?4)")
            .bind(&workspace).bind(database.to_string_lossy().as_ref())
            .bind(dir.path().join("documents").to_string_lossy().as_ref())
            .bind(exports.to_string_lossy().as_ref()).execute(&pool).await.unwrap();
        bootstrap_accounting_defaults(&pool, &workspace, 2026)
            .await
            .unwrap();
        Self {
            _dir: dir,
            pool,
            workspace,
            exports,
        }
    }

    async fn create(
        &self,
    ) -> Result<AccountantPackageExportSummary, oppenbokforing_desktop_lib::error::AppError> {
        accountant_package_export_create(&self.pool, &self.workspace, &input()).await
    }

    async fn durable_state(&self) -> Vec<(String, Vec<String>)> {
        let tables: Vec<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
                .fetch_all(&self.pool)
                .await
                .unwrap();
        let mut state = Vec::new();
        for table in tables {
            let columns: Vec<String> = sqlx::query_scalar(&format!(
                "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
            ))
            .fetch_all(&self.pool)
            .await
            .unwrap();
            let columns = columns
                .iter()
                .map(|c| format!("json_array(typeof(\"{c}\"),hex(\"{c}\"))"))
                .collect::<Vec<_>>()
                .join(",");
            let rows = sqlx::query_scalar(&format!(
                "SELECT json_array({columns}) FROM \"{table}\" ORDER BY 1"
            ))
            .fetch_all(&self.pool)
            .await
            .unwrap();
            state.push((table, rows));
        }
        state
    }

    // Independent pre-slice v1 disk/job fixture, not a call to the current writer.
    async fn seed_legacy(&self) -> AccountantPackageExportSummary {
        let path = "accountant-packages/2026-legacy01/manifest.json";
        let root = self.exports.join(path).parent().unwrap().to_path_buf();
        fs::create_dir_all(&root).unwrap();
        let mut entries = Vec::new();
        for (name, kind, bytes) in [
            ("ledger.sie", "sie", "#SIETYP 4\r\n"),
            (
                "evidence-index.json",
                "evidence_index",
                "{\"historical\":true}",
            ),
            ("year-end-package.json", "year_end", "{\"prepared\":false}"),
        ] {
            fs::write(root.join(name), bytes).unwrap();
            entries.push(json!({"relativePath":name,"entryType":kind,"bytes":bytes.len(),"sha256":digest(bytes.as_bytes())}));
        }
        let mut manifest = json!({
            "version":1,"workspaceId":self.workspace,"workspaceName":"Historical name",
            "fiscalYear":2026,"createdAt":"2026-07-01T10:00:00Z","entries":entries,
        });
        rehash(&mut manifest);
        fs::write(
            self.exports.join(path),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        sqlx::query("INSERT INTO local_jobs (id,workspace_id,job_type,status,payload_json,idempotency_key) VALUES (?1,?2,'accountant_package_export_create','succeeded',?3,'completed-handoff')")
            .bind(Uuid::new_v4().to_string()).bind(&self.workspace)
            .bind(json!({"fiscalYear":2026,"packagePath":path,"manifest":manifest}).to_string())
            .execute(&self.pool).await.unwrap();
        AccountantPackageExportSummary {
            package_path: path.into(),
            manifest: serde_json::from_value(manifest).unwrap(),
        }
    }

    async fn payload(&self) -> Value {
        let payload: String = sqlx::query_scalar(
            "SELECT payload_json FROM local_jobs WHERE job_type='accountant_package_export_create'",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap();
        serde_json::from_str(&payload).unwrap()
    }

    async fn set_payload(&self, payload: Value) {
        sqlx::query("UPDATE local_jobs SET payload_json=?1 WHERE job_type='accountant_package_export_create'")
            .bind(payload.to_string()).execute(&self.pool).await.unwrap();
    }

    async fn assert_rejected_read_only(&self, case: &str) {
        let before = self.durable_state().await;
        let files = tree_state(&self.exports);
        let mut request = input();
        let destination = self._dir.path().join("must-not-publish");
        request.export_directory = Some(destination.to_string_lossy().into_owned());
        let result = accountant_package_export_create(&self.pool, &self.workspace, &request).await;
        assert!(
            result.is_err(),
            "{case}: must reject, not replay/adopt/repair: {result:?}"
        );
        assert!(
            !destination.exists(),
            "{case}: no publication before verification"
        );
        assert_eq!(
            self.durable_state().await,
            before,
            "{case}: no database writes"
        );
        assert_eq!(
            tree_state(&self.exports),
            files,
            "{case}: no package writes"
        );
    }
}

#[tokio::test]
async fn missing_completed_manifest_is_rejected_without_regeneration() {
    let fixture = Fixture::new().await;
    let first = fixture.create().await.expect("initial export");
    let manifest = fixture.exports.join(&first.package_path);
    fs::remove_file(&manifest).unwrap();
    fixture.assert_rejected_read_only("missing manifest").await;
    assert!(!manifest.exists());
}

#[tokio::test]
async fn tampered_completed_entry_is_rejected_without_replay_or_repair() {
    let fixture = Fixture::new().await;
    let first = fixture.create().await.expect("initial export");
    let ledger = fixture
        .exports
        .join(&first.package_path)
        .parent()
        .unwrap()
        .join("ledger.sie");
    fs::write(&ledger, b"tampered handoff").unwrap();
    fixture.assert_rejected_read_only("tampered ledger").await;
    assert_eq!(fs::read(&ledger).unwrap(), b"tampered handoff");
}

#[tokio::test]
async fn new_and_legacy_successful_replay_is_read_only() {
    for legacy in [false, true] {
        let fixture = Fixture::new().await;
        let first = if legacy {
            fixture.seed_legacy().await
        } else {
            fixture.create().await.unwrap()
        };
        // Current workspace metadata is not authority for the old immutable name.
        sqlx::query("UPDATE workspaces SET name='Renamed' WHERE id=?1")
            .bind(&fixture.workspace)
            .execute(&fixture.pool)
            .await
            .unwrap();
        let before = fixture.durable_state().await;
        let files = tree_state(&fixture.exports);
        let mut request = input();
        request.idempotency_key = " completed-handoff ".into();
        let replay = accountant_package_export_create(&fixture.pool, &fixture.workspace, &request)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(replay).unwrap(),
            serde_json::to_value(first).unwrap()
        );
        assert_eq!(fixture.durable_state().await, before);
        assert_eq!(tree_state(&fixture.exports), files);
    }
}

#[tokio::test]
async fn replays_valid_legacy_entry_above_the_import_validation_limit() {
    let fixture = Fixture::new().await;
    let original = fixture.seed_legacy().await;
    let manifest = fixture.exports.join(&original.package_path);
    let bytes = vec![b'X'; 52_428_801];
    fs::write(manifest.with_file_name("ledger.sie"), &bytes).unwrap();
    let mut payload = fixture.payload().await;
    payload["manifest"]["entries"][0]["sha256"] = digest(&bytes).into();
    payload["manifest"]["entries"][0]["bytes"] = bytes.len().into();
    rehash(&mut payload["manifest"]);
    fs::write(
        &manifest,
        serde_json::to_vec_pretty(&payload["manifest"]).unwrap(),
    )
    .unwrap();
    fixture.set_payload(payload.clone()).await;
    let result = fixture
        .create()
        .await
        .expect("valid original remains replayable");
    assert_eq!(result.package_path, original.package_path);
    assert_eq!(fixture.payload().await, payload);
}

#[tokio::test]
async fn completed_manifest_is_not_adopted_even_if_rehashed_and_self_consistent() {
    for legacy in [false, true] {
        for field in [
            "workspaceName",
            "createdAt",
            "workspaceId",
            "fiscalYear",
            "version",
            "entries",
        ] {
            let fixture = Fixture::new().await;
            let first = if legacy {
                fixture.seed_legacy().await
            } else {
                fixture.create().await.unwrap()
            };
            let path = fixture.exports.join(&first.package_path);
            let mut manifest = serde_json::to_value(first.manifest).unwrap();
            match field {
                "fiscalYear" => manifest[field] = 2025.into(),
                "version" => manifest[field] = 2.into(),
                "entries" => {
                    fs::write(path.parent().unwrap().join("ledger.sie"), b"replacement").unwrap();
                    manifest[field][0]["sha256"] = digest(b"replacement").into();
                    manifest[field][0]["bytes"] = 11.into();
                }
                _ => manifest[field] = "replacement".into(),
            }
            rehash(&mut manifest);
            fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
            fixture.assert_rejected_read_only(field).await;
        }
    }
}

#[tokio::test]
async fn completed_package_corruption_and_bounds_fail_closed() {
    for case in [
        "missing directory",
        "missing ledger",
        "missing evidence",
        "missing year end",
        "corrupt manifest",
        "large manifest",
        "directory entry",
        "oversized entry",
    ] {
        let fixture = Fixture::new().await;
        let first = fixture.seed_legacy().await;
        let path = fixture.exports.join(&first.package_path);
        let root = path.parent().unwrap();
        match case {
            "missing directory" => fs::remove_dir_all(root).unwrap(),
            "missing ledger" => fs::remove_file(root.join("ledger.sie")).unwrap(),
            "missing evidence" => fs::remove_file(root.join("evidence-index.json")).unwrap(),
            "missing year end" => fs::remove_file(root.join("year-end-package.json")).unwrap(),
            "corrupt manifest" => fs::write(&path, b"not json").unwrap(),
            "large manifest" => fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(1_048_577)
                .unwrap(),
            "directory entry" => {
                fs::remove_file(root.join("ledger.sie")).unwrap();
                fs::create_dir(root.join("ledger.sie")).unwrap();
            }
            "oversized entry" => fs::OpenOptions::new()
                .write(true)
                .open(root.join("ledger.sie"))
                .unwrap()
                .set_len(52_428_801)
                .unwrap(),
            _ => unreachable!(),
        }
        fixture.assert_rejected_read_only(case).await;
    }
}

#[tokio::test]
async fn invalid_persisted_identity_is_not_repaired_or_adopted() {
    for case in [
        "workspace",
        "year",
        "checksum",
        "length",
        "entry type",
        "duplicate",
        "empty",
        "traversal",
        "absolute",
        "aliased path",
        "missing identity",
    ] {
        let fixture = Fixture::new().await;
        let first = fixture.seed_legacy().await;
        let mut payload = fixture.payload().await;
        match case {
            "workspace" => payload["manifest"]["workspaceId"] = "foreign-workspace".into(),
            "year" => payload["manifest"]["fiscalYear"] = 2025.into(),
            "checksum" => payload["manifest"]["manifestSha256"] = "bad".into(),
            "length" => payload["manifest"]["entries"][0]["bytes"] = 999.into(),
            "entry type" => payload["manifest"]["entries"][0]["entryType"] = "unknown".into(),
            "duplicate" => {
                let entry = payload["manifest"]["entries"][0].clone();
                payload["manifest"]["entries"]
                    .as_array_mut()
                    .unwrap()
                    .push(entry);
            }
            "empty" => payload["manifest"]["entries"] = json!([]),
            "traversal" => payload["packagePath"] = "../exports/manifest.json".into(),
            "absolute" => {
                payload["packagePath"] = fixture
                    .exports
                    .join(&first.package_path)
                    .to_string_lossy()
                    .to_string()
                    .into()
            }
            "aliased path" => {
                payload["packagePath"] = first
                    .package_path
                    .replace("/manifest", "/./manifest")
                    .into()
            }
            "missing identity" => {
                payload.as_object_mut().unwrap().remove("manifest");
            }
            _ => unreachable!(),
        }
        // For structural/length tests both authorities agree and checksum is valid.
        // Verification must still reject an invalid expected-entry contract.
        if [
            "workspace",
            "year",
            "length",
            "entry type",
            "duplicate",
            "empty",
        ]
        .contains(&case)
        {
            rehash(&mut payload["manifest"]);
            fs::write(
                fixture.exports.join(&first.package_path),
                serde_json::to_vec(&payload["manifest"]).unwrap(),
            )
            .unwrap();
        }
        fixture.set_payload(payload).await;
        fixture.assert_rejected_read_only(case).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_and_special_files_are_rejected_before_opening() {
    use std::os::unix::fs::symlink;
    for case in [
        "manifest symlink",
        "entry symlink",
        "directory symlink",
        "internal directory alias",
        "fifo",
    ] {
        let fixture = Fixture::new().await;
        let first = fixture.seed_legacy().await;
        let path = fixture.exports.join(&first.package_path);
        let root = path.parent().unwrap();
        let outside = fixture._dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        match case {
            "manifest symlink" | "entry symlink" => {
                let file = if case == "manifest symlink" {
                    path.clone()
                } else {
                    root.join("ledger.sie")
                };
                let target = outside.join("original");
                fs::rename(&file, &target).unwrap();
                symlink(target, file).unwrap();
            }
            "directory symlink" | "internal directory alias" => {
                let target = if case == "directory symlink" {
                    outside.join("package")
                } else {
                    fixture.exports.join("other-package")
                };
                fs::rename(root, &target).unwrap();
                symlink(target, root).unwrap();
            }
            "fifo" => {
                let file = root.join("ledger.sie");
                fs::remove_file(&file).unwrap();
                let file = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(file.as_ptr(), 0o600) }, 0);
            }
            _ => unreachable!(),
        }
        let outside_before = tree_state(&outside);
        fixture.assert_rejected_read_only(case).await;
        assert_eq!(tree_state(&outside), outside_before);
    }
}
