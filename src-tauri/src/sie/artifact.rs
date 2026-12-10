use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::{error::AppError, workspace::resolve_workspace_exports_dir};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Integrity {
    bytes: u64,
    sha256: String,
}

impl Integrity {
    pub(super) fn of(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(bytes)),
        }
    }

    fn read_verified(&self, path: &Path) -> Option<Vec<u8>> {
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() != self.bytes {
            return None;
        }
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(self.bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .ok()?;
        (Self::of(&bytes) == *self).then_some(bytes)
    }
}

pub(super) fn unverified() -> AppError {
    let mut error =
        AppError::storage("The original SIE export cannot be verified. Create a new SIE export.");
    error.code = "sie_export_unverified".into();
    error
}

pub(super) fn filename(fiscal_year: i32, id: Uuid) -> String {
    format!("sie-{fiscal_year}-{id}.se")
}

pub(super) fn relative_path(fiscal_year: i32, id: Uuid) -> String {
    format!("sie/{}", filename(fiscal_year, id))
}

pub(super) fn workspace_directory(
    exports_path: &str,
    database_path: &str,
    create: bool,
) -> Result<PathBuf, AppError> {
    if !create && !Path::new(exports_path).is_dir() {
        return Err(unverified());
    }
    let root = resolve_workspace_exports_dir(exports_path, database_path)?;
    let directory = root.join("sie");
    if create {
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    // Never use a symlink as the workspace's SIE directory.
    if !fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(unverified());
    }
    Ok(directory)
}

pub(super) async fn run_io<T: Send + 'static>(
    op: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(op)
        .await
        .map_err(crate::error::redacted_internal_from)?
}

pub(super) fn stage(directory: &Path, bytes: &[u8]) -> Result<NamedTempFile, AppError> {
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

pub(super) fn persist(staged: NamedTempFile, target: &Path) -> io::Result<()> {
    staged
        .persist_noclobber(target)
        .map(|_| ())
        .map_err(|error| error.error)
}

pub(super) fn publish_verified(
    workspace_directory: &Path,
    relative_path: &str,
    integrity: &Integrity,
    destination: Option<&Path>,
) -> Result<String, AppError> {
    let filename = relative_path.strip_prefix("sie/").ok_or_else(unverified)?;
    let bytes = integrity
        .read_verified(&workspace_directory.join(filename))
        .ok_or_else(unverified)?;
    let Some(directory) = destination else {
        return Ok(relative_path.to_string());
    };
    fs::create_dir_all(directory).map_err(|_| destination_unavailable())?;
    let target = directory.join(filename);
    if fs::symlink_metadata(&target).is_ok() {
        return verify_destination(&target, integrity);
    }
    // Copy the verified bytes, not a second read of the source path, and never
    // publish a partially written file or replace the winner of a concurrent copy.
    let staged = stage(directory, &bytes).map_err(|_| destination_unavailable())?;
    match persist(staged, &target) {
        Ok(()) => Ok(target.to_string_lossy().into_owned()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            verify_destination(&target, integrity)
        }
        Err(_) => Err(destination_unavailable()),
    }
}

fn destination_unavailable() -> AppError {
    let mut error = AppError::storage("Could not copy the SIE export. The workspace original was retained. Choose another directory and retry.");
    error.code = "sie_export_destination_unavailable".into();
    error
}

fn verify_destination(target: &Path, integrity: &Integrity) -> Result<String, AppError> {
    integrity
        .read_verified(target)
        .map(|_| target.to_string_lossy().into_owned())
        .ok_or_else(|| {
            let mut error = AppError::storage("The SIE export destination already contains a different file. Choose another directory.");
            error.code = "sie_export_destination_conflict".into();
            error
        })
}
