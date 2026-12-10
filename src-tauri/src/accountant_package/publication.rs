//! Accountant-only external publication. Never fall back to replacing rename or
//! recursive directory copy. The stage and destination share a parent/filesystem.
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

use super::{
    cached_regular_file, invalid_cached_package, package_directory_relative, verify_cached_package,
    verify_package_contents, AccountantPackageExportSummary, AccountantPackageManifest,
    IdempotentAccountantExportPayload, MAX_MANIFEST_BYTES,
};
use crate::error::AppError;

// A destination is replayable only when it has exactly the verified contract.
// In particular, never adopt an otherwise identical tree containing extra files.
pub(super) fn verify_exact_directory(
    root: &Path,
    manifest: &AccountantPackageManifest,
) -> Result<(), AppError> {
    verify_package_contents(root, manifest)?;
    let mut names = fs::read_dir(root)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<std::collections::HashSet<_>, _>>()?;
    if !names.remove(std::ffi::OsStr::new("manifest.json")) {
        return Err(invalid_cached_package());
    }
    for entry in &manifest.entries {
        if !names.remove(std::ffi::OsStr::new(&entry.relative_path)) {
            return Err(invalid_cached_package());
        }
    }
    if !names.is_empty() {
        return Err(invalid_cached_package());
    }
    Ok(())
}

fn copy_listed_file(
    source: &Path,
    stage: &Path,
    relative: &str,
    limit: u64,
) -> Result<(), AppError> {
    let source = cached_regular_file(source, relative)?;
    let mut input = fs::File::open(source)?.take(limit.saturating_add(1));
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(stage.join(relative))?;
    let copied = io::copy(&mut input, &mut output)?;
    if copied > limit {
        return Err(invalid_cached_package());
    }
    Ok(())
}

pub(super) fn publish(
    export_root: &Path,
    workspace_id: &str,
    summary: AccountantPackageExportSummary,
    destination_root: &Path,
) -> Result<AccountantPackageExportSummary, AppError> {
    // Also verify fresh exports before trusting their paths/entry contract.
    let cached = IdempotentAccountantExportPayload {
        fiscal_year: summary.manifest.fiscal_year,
        package_path: summary.package_path.clone(),
        manifest: summary.manifest.clone(),
    };
    verify_cached_package(export_root, workspace_id, &cached)?;
    let source = export_root.join(package_directory_relative(&summary.package_path));
    fs::create_dir_all(destination_root)?;
    let parent = destination_root.canonicalize()?;
    let destination = parent.join(source.file_name().ok_or_else(invalid_cached_package)?);

    match fs::symlink_metadata(&destination) {
        // Preflight is only a read-only replay optimization, not the no-clobber
        // guarantee: the final syscall must independently exclude late arrivals.
        Ok(_) => verify_exact_directory(&destination, &summary.manifest)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let stage = tempfile::Builder::new()
                .prefix(".accountant-package-stage-")
                .tempdir_in(&parent)?;
            copy_listed_file(&source, stage.path(), "manifest.json", MAX_MANIFEST_BYTES)?;
            for entry in &summary.manifest.entries {
                copy_listed_file(&source, stage.path(), &entry.relative_path, entry.bytes)?;
            }
            // Hash the staged bytes, not just the source. Unlisted source files
            // never enter the stage, including unlisted subdirectories/symlinks.
            verify_exact_directory(stage.path(), &summary.manifest)?;
            match rename_noreplace(stage.path(), &destination) {
                Ok(()) => {}
                Err(error) if is_collision(&error) => {
                    verify_exact_directory(&destination, &summary.manifest)?;
                }
                Err(error) => return Err(error.into()),
            }
            // TempDir removes only our private stage on failure/collision; after
            // a successful rename its old path is absent. Never remove destination.
        }
        Err(error) => return Err(error.into()),
    }

    Ok(AccountantPackageExportSummary {
        package_path: destination
            .join("manifest.json")
            .to_string_lossy()
            .replace('\\', "/"),
        manifest: summary.manifest,
    })
}

fn is_collision(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::AlreadyExists || error.raw_os_error() == Some(libc::ENOTEMPTY)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let source = CString::new(source.as_os_str().as_bytes())?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    // SAFETY: both pointers are live, NUL-terminated C strings. These OS
    // primitives atomically fail if *any* destination exists, even an empty dir.
    #[cfg(target_os = "macos")]
    let result =
        unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    fn exclusive_rename_rejects_even_empty_existing_directory() {
        let parent = tempfile::tempdir().unwrap();
        let source = parent.path().join("stage");
        let destination = parent.path().join("destination");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("entry"), b"new").unwrap();
        fs::create_dir(&destination).unwrap();
        let before = fs::metadata(&destination).unwrap().modified().unwrap();
        let error = rename_noreplace(&source, &destination).unwrap_err();
        assert!(is_collision(&error), "{error}");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
        assert_eq!(
            fs::metadata(&destination).unwrap().modified().unwrap(),
            before
        );
        assert_eq!(fs::read(source.join("entry")).unwrap(), b"new");
    }

    #[test]
    fn concurrent_exclusive_renames_have_exactly_one_winner_without_merging() {
        use std::sync::{Arc, Barrier};
        for _ in 0..16 {
            let parent = tempfile::tempdir().unwrap();
            let destination = parent.path().join("destination");
            let barrier = Arc::new(Barrier::new(2));
            let threads = ["first", "second"].map(|name| {
                let source = parent.path().join(name);
                fs::create_dir(&source).unwrap();
                fs::write(source.join(name), name).unwrap();
                let destination = destination.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    (source.clone(), rename_noreplace(&source, &destination))
                })
            });
            let results = threads.map(|thread| thread.join().unwrap());
            assert_eq!(
                results.iter().filter(|(_, result)| result.is_ok()).count(),
                1
            );
            let (loser, result) = results.iter().find(|(_, result)| result.is_err()).unwrap();
            assert!(is_collision(result.as_ref().unwrap_err()));
            assert!(loser.is_dir());
            let entries = fs::read_dir(&destination).unwrap().collect::<Vec<_>>();
            assert_eq!(entries.len(), 1);
            let entry = entries[0].as_ref().unwrap();
            assert_eq!(
                fs::read(entry.path()).unwrap(),
                entry.file_name().to_str().unwrap().as_bytes()
            );
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) fn rename_noreplace(_source: &Path, _destination: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Atomic no-replace accountant package publication is unsupported on this platform",
    ))
}
