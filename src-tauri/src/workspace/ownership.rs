//! Opt-in advisory ownership for local workspaces in trusted directories.
//! Network filesystems and hostile path/inode replacement are outside this boundary.
//! Never unlink the sidecar: replacing its inode would split ownership. One
//! sidecar protects the whole physical directory, not each database filename.
use std::{
    fs::{File, OpenOptions, TryLockError},
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use sqlx::SqlitePool;
use tokio::sync::{oneshot, watch};

use crate::error::AppError;

pub const OWNER_SIDECAR: &str = ".oppenbokforing-owner.lock";

/// The kernel releases this lock when the descriptor closes or the process dies.
/// No PID, workspace name, or user path is written to the sidecar.
struct WorkspaceOwner {
    _file: File,
}

impl WorkspaceOwner {
    fn acquire(database_path: &Path, create: bool) -> Result<(Self, PathBuf), AppError> {
        // symlink_metadata distinguishes a new file from a dangling symlink.
        // Use the physical path for BOTH ownership and SQLite, including aliases.
        let physical_database = match std::fs::symlink_metadata(database_path) {
            Ok(_) => {
                let physical = database_path.canonicalize()?;
                validate_regular_file(&physical.metadata()?, "Invalid workspace database file")?;
                physical
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Err(AppError::validation(
                        "Workspace database not found",
                        "databasePath",
                    ));
                }
                let parent = database_path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                parent.canonicalize()?.join(
                    database_path
                        .file_name()
                        .ok_or_else(|| AppError::storage("Invalid workspace database path"))?,
                )
            }
            Err(error) => return Err(error.into()),
        };
        if physical_database.file_name() == Some(std::ffi::OsStr::new(OWNER_SIDECAR)) {
            return Err(AppError::storage("Reserved workspace database filename"));
        }
        let sidecar = physical_database
            .parent()
            .ok_or_else(|| AppError::storage("Invalid workspace database path"))?
            .join(OWNER_SIDECAR);
        match std::fs::symlink_metadata(&sidecar) {
            Ok(metadata) => validate_regular_file(&metadata, "Invalid workspace ownership file")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
        }
        let file = options.open(sidecar)?;
        validate_regular_file(&file.metadata()?, "Invalid workspace ownership file")?;
        match file.try_lock() {
            Ok(()) => Ok((Self { _file: file }, physical_database)),
            Err(TryLockError::WouldBlock) => Err(AppError::workspace_in_use()),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

fn validate_regular_file(metadata: &std::fs::Metadata, message: &str) -> Result<(), AppError> {
    if !metadata.file_type().is_file() {
        return Err(AppError::storage(message));
    }
    // Hard-linked databases could otherwise have sidecars in different roots.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(AppError::storage(
                "Hard-linked workspace files are not supported",
            ));
        }
    }
    Ok(())
}

/// A session, not a dereferenceable raw pool. Clone it for commands/jobs and use
/// `run` for database work. The final session/job drop requests shutdown;
/// ownership is released only AFTER SQLite closes.
#[derive(Clone, Debug)]
pub struct OwnedWorkspacePool {
    pool: SqlitePool,
    _keepalive: Arc<oneshot::Sender<()>>,
    closed: watch::Receiver<bool>,
    runtime: tokio::runtime::Handle,
}

impl OwnedWorkspacePool {
    /// Execute work on the ownership runtime, keeping the session alive until it
    /// finishes even if the caller is cancelled or its runtime shuts down.
    ///
    /// Keep all pool/connection/transaction use inside this future. Never return,
    /// detach, or spawn caller-runtime tasks with raw SQLx handles. Background
    /// jobs should clone the session and call `run` instead. Cancelling the
    /// caller does NOT cancel accepted work; avoid unbounded jobs here.
    pub async fn run<T, F, Fut>(&self, work: F) -> Result<T, AppError>
    where
        T: Send + 'static,
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, AppError>> + Send + 'static,
    {
        self.submit(work).await
    }

    // Spawn synchronously; the returned future is only a receipt. Do not expose
    // a JoinHandle: its abort method would let callers cancel accepted work.
    fn submit<T, F, Fut>(
        &self,
        work: F,
    ) -> impl Future<Output = Result<T, AppError>> + Send + 'static
    where
        T: Send + 'static,
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, AppError>> + Send + 'static,
    {
        let session = self.clone();
        let task = self.runtime.spawn(async move {
            let result = work(session.pool.clone()).await;
            drop(session);
            result
        });
        async move { task.await.map_err(crate::error::redacted_internal_from)? }
    }

    /// Wait for safe teardown. Other command/job clones must finish first.
    pub async fn close(self) {
        let mut closed = self.closed.clone();
        drop(self);
        while !*closed.borrow_and_update() {
            if closed.changed().await.is_err() {
                break;
            }
        }
    }
}

/// An activation identity, not a path or a workspace database ID. Reopening the
/// same database (even in another controller) always creates a fresh identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceGeneration(uuid::Uuid);

/// A specific inactive state, distinct from an active session identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceVacancy(uuid::Uuid);

#[derive(Clone, Copy)]
enum ActivationSource {
    Vacant(WorkspaceVacancy),
    Active(WorkspaceGeneration),
}

#[derive(Debug)]
enum Admission<M> {
    Vacant(WorkspaceVacancy),
    Active {
        generation: WorkspaceGeneration,
        metadata: M,
        owner: OwnedWorkspacePool,
    },
    Draining {
        generation: WorkspaceGeneration,
        vacancy: WorkspaceVacancy,
        closed: watch::Receiver<bool>,
    },
    Transitioning(uuid::Uuid),
    Failed(WorkspaceVacancy),
}

/// Opt-in command/session boundary for future desktop adaptation. Move the owned
/// session here; do not retain bypass clones or let raw SQLx handles escape work.
/// Cloning this controller does NOT grant an unrevocable session lease.
///
/// `submit` and `begin_drain` linearize under one synchronous admission mutex.
/// No asynchronous lock or caller-polled future sits between validation and
/// spawning accepted work on the ownership runtime. Closing admission therefore
/// cannot miss a command which has already been accepted.
#[derive(Clone, Debug)]
pub struct WorkspaceController<M = ()> {
    admission: Arc<Mutex<Admission<M>>>,
}

impl WorkspaceController<()> {
    pub fn new(owner: OwnedWorkspacePool) -> Self {
        Self {
            admission: Arc::new(Mutex::new(Admission::Active {
                generation: WorkspaceGeneration(uuid::Uuid::new_v4()),
                metadata: (),
                owner,
            })),
        }
    }
}

impl<M: Clone + Send + 'static> WorkspaceController<M> {
    /// Metadata must be pool-free and cheap to clone/drop under admission.
    pub fn empty() -> Self {
        Self {
            admission: Arc::new(Mutex::new(Admission::Vacant(WorkspaceVacancy(
                uuid::Uuid::new_v4(),
            )))),
        }
    }

    /// A snapshot of one completed activation, not permission to publish it later.
    pub fn active_snapshot(&self) -> Option<(WorkspaceGeneration, M)> {
        match &*self.admission.lock().expect("workspace admission poisoned") {
            Admission::Active {
                generation,
                metadata,
                ..
            } => Some((*generation, metadata.clone())),
            _ => None,
        }
    }

    /// Capture once for an explicit open, reopen, or retry after a finished failure.
    pub fn vacancy(&self) -> Option<WorkspaceVacancy> {
        Self::vacancy_for(&self.admission.lock().expect("workspace admission poisoned"))
    }

    fn vacancy_for(admission: &Admission<M>) -> Option<WorkspaceVacancy> {
        match admission {
            Admission::Vacant(vacancy) | Admission::Failed(vacancy) => Some(*vacancy),
            Admission::Draining {
                vacancy, closed, ..
            } if *closed.borrow() => Some(*vacancy),
            _ => None,
        }
    }

    /// Capture this identity with a command request, not after awaiting its work.
    pub fn generation(&self) -> Option<WorkspaceGeneration> {
        match &*self.admission.lock().expect("workspace admission poisoned") {
            Admission::Active { generation, .. } => Some(*generation),
            _ => None,
        }
    }

    /// Atomically validate and accept work before returning. Dropping or never
    /// polling the result receipt cannot cancel it. The `run` rules about raw
    /// handles and bounded work also apply here. User work runs outside the mutex.
    pub fn submit<T, F, Fut>(
        &self,
        expected: WorkspaceGeneration,
        work: F,
    ) -> Result<impl Future<Output = Result<T, AppError>> + Send + 'static, AppError>
    where
        T: Send + 'static,
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, AppError>> + Send + 'static,
    {
        let admission = self.admission.lock().expect("workspace admission poisoned");
        match &*admission {
            Admission::Active {
                generation, owner, ..
            } if *generation == expected => Ok(owner.submit(work)),
            _ => Err(AppError::workspace_not_open(
                "Workspace session is no longer active",
            )),
        }
    }

    /// Synchronously close admission before waiting for accepted work, SQLx pool
    /// closure AND ownership-runtime teardown. This irrevocable transition does
    /// not depend on polling the drain receipt. A stale transition is a no-op.
    pub fn begin_drain(&self, expected: WorkspaceGeneration) -> Result<WorkspaceDrain, AppError> {
        let mut admission = self.admission.lock().expect("workspace admission poisoned");
        let closed = match &*admission {
            Admission::Active {
                generation, owner, ..
            } if *generation == expected => owner.closed.clone(),
            _ => {
                return Err(AppError::workspace_not_open(
                    "Workspace session is no longer active",
                ))
            }
        };
        // Revoke admission before dropping the controller's session lease. Each
        // accepted task already owns its own lease, including unpolled receipts.
        let previous = std::mem::replace(
            &mut *admission,
            Admission::Draining {
                generation: expected,
                vacancy: WorkspaceVacancy(uuid::Uuid::new_v4()),
                closed: closed.clone(),
            },
        );
        drop(previous);
        Ok(WorkspaceDrain { closed })
    }

    /// Reserve a replacement after its independent supervisor is ready. Thread
    /// or runtime startup failure leaves the old session active. No database or
    /// caller work runs while the admission mutex is held.
    ///
    /// Once accepted, drain the old session, open the target under ownership,
    /// and prepare it without exposing its owner. On preparation failure or
    /// panic, await candidate teardown before reporting a terminal failure.
    /// Dropping the receipt or stopping the caller runtime does not cancel it.
    /// Preparation must not return or detach raw SQLx handles.
    pub fn begin_activation<F, Fut>(
        &self,
        expected: WorkspaceGeneration,
        target: WorkspaceActivationTarget,
        prepare: F,
    ) -> Result<WorkspaceActivation, AppError>
    where
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = Result<M, AppError>> + Send + 'static,
    {
        self.begin_activation_with_runtime(
            ActivationSource::Active(expected),
            target,
            prepare,
            transition_runtime,
        )
    }

    /// Activate from a captured inactive state. A concurrent or stale request
    /// cannot reserve it twice. Failed candidates never become active.
    pub fn begin_initial_activation<F, Fut>(
        &self,
        expected: WorkspaceVacancy,
        target: WorkspaceActivationTarget,
        prepare: F,
    ) -> Result<WorkspaceActivation, AppError>
    where
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = Result<M, AppError>> + Send + 'static,
    {
        self.begin_activation_with_runtime(
            ActivationSource::Vacant(expected),
            target,
            prepare,
            transition_runtime,
        )
    }

    fn begin_activation_with_runtime<F, Fut>(
        &self,
        source: ActivationSource,
        target: WorkspaceActivationTarget,
        prepare: F,
        build_runtime: impl FnOnce() -> std::io::Result<tokio::runtime::Runtime> + Send + 'static,
    ) -> Result<WorkspaceActivation, AppError>
    where
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = Result<M, AppError>> + Send + 'static,
    {
        let mut admission = self.admission.lock().expect("workspace admission poisoned");
        let drain = match (source, &*admission) {
            (
                ActivationSource::Active(expected),
                Admission::Active {
                    generation, owner, ..
                },
            ) if *generation == expected => Some(WorkspaceDrain {
                closed: owner.closed.clone(),
            }),
            (ActivationSource::Vacant(expected), state)
                if Self::vacancy_for(state) == Some(expected) =>
            {
                None
            }
            _ => {
                return Err(AppError::workspace_not_open(
                    "Workspace selection changed; try again",
                ))
            }
        };
        let transition_id = uuid::Uuid::new_v4();
        let controller = self.clone();
        let (ready, readiness) = std::sync::mpsc::sync_channel(0);
        let (start, go) = std::sync::mpsc::channel::<Option<WorkspaceDrain>>();
        let (reply, result) = oneshot::channel();
        std::thread::Builder::new()
            .name("workspace-transition".into())
            .spawn(move || {
                let runtime = match build_runtime() {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready.send(Err(AppError::from(error)));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                let Ok(drain) = go.recv() else { return };
                let opened = runtime.block_on(async move {
                    if let Some(drain) = drain {
                        drain.wait().await?;
                    }
                    let (path, create) = match target {
                        WorkspaceActivationTarget::Create(path) => (path, true),
                        WorkspaceActivationTarget::CreateInNewDirectory(path) => {
                            let directory = path.parent().ok_or_else(|| {
                                AppError::storage("Invalid workspace database path")
                            })?;
                            let parent = directory
                                .parent()
                                .ok_or_else(|| AppError::storage("Invalid workspace directory"))?;
                            std::fs::create_dir_all(parent)?;
                            std::fs::create_dir(directory)?;
                            (path, true)
                        }
                        WorkspaceActivationTarget::OpenExisting(path) => (path, false),
                    };
                    let candidate = open(&path, create).await?;
                    match candidate.run(prepare).await {
                        Ok(metadata) => Ok((candidate, metadata)),
                        Err(error) => {
                            let teardown = WorkspaceDrain {
                                closed: candidate.closed.clone(),
                            };
                            drop(candidate);
                            teardown.wait().await?;
                            Err(error)
                        }
                    }
                });
                drop(runtime);
                let outcome = controller.finish_activation(transition_id, opened);
                let _ = reply.send(outcome);
            })?;
        readiness
            .recv()
            .map_err(crate::error::redacted_internal_from)??;
        // Transfer the barrier before revocation. The worker cannot pass it
        // while the active owner is still present under this mutex.
        start
            .send(drain)
            .map_err(crate::error::redacted_internal_from)?;
        let previous = std::mem::replace(&mut *admission, Admission::Transitioning(transition_id));
        drop(previous);
        Ok(WorkspaceActivation { result })
    }

    fn finish_activation(
        &self,
        expected: uuid::Uuid,
        opened: Result<(OwnedWorkspacePool, M), AppError>,
    ) -> Result<WorkspaceGeneration, AppError> {
        let mut admission = self.admission.lock().expect("workspace admission poisoned");
        match &*admission {
            Admission::Transitioning(transition_id) if *transition_id == expected => {}
            _ => {
                return Err(AppError::workspace_not_open(
                    "Workspace transition is no longer active",
                ))
            }
        }
        match opened {
            Ok((owner, metadata)) => {
                let generation = WorkspaceGeneration(uuid::Uuid::new_v4());
                *admission = Admission::Active {
                    generation,
                    metadata,
                    owner,
                };
                Ok(generation)
            }
            Err(error) => {
                *admission = Admission::Failed(WorkspaceVacancy(uuid::Uuid::new_v4()));
                Err(error)
            }
        }
    }
}

impl WorkspaceController<()> {
    /// Low-level manual installation; prefer `begin_activation` for replacement
    /// workflows requiring serialized opening and fail-closed activation errors.
    /// Install only after the drain of the expected generation has completed.
    /// Keep that generation with the replacement request so a delayed result
    /// cannot install into a subsequent transition. The caller should
    /// await the drain before opening the replacement (especially the same DB).
    /// A rejected session is dropped safely, not installed. No implicit switching
    /// or rollback to the old generation occurs on caller cancellation.
    pub fn install(
        &self,
        expected: WorkspaceGeneration,
        owner: OwnedWorkspacePool,
    ) -> Result<WorkspaceGeneration, AppError> {
        let mut admission = self.admission.lock().expect("workspace admission poisoned");
        match &*admission {
            Admission::Draining {
                generation, closed, ..
            } if *generation == expected && *closed.borrow() => {}
            _ => {
                return Err(AppError::workspace_not_open(
                    "Workspace transition is not complete",
                ))
            }
        }
        let generation = WorkspaceGeneration(uuid::Uuid::new_v4());
        *admission = Admission::Active {
            generation,
            owner,
            metadata: (),
        };
        Ok(generation)
    }
}

fn transition_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

#[cfg(test)]
mod activation_tests {
    use super::*;

    #[tokio::test]
    async fn failed_owner_runtime_start_returns_with_sidecar_released() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("workspace.sqlite");
        let err = open_with_runtime(&path, true, || {
            Err(std::io::Error::other(
                "injected owner runtime startup failure",
            ))
        })
        .await
        .unwrap_err();
        assert_eq!(err.code, "storage_error");
        assert!(
            !path.exists(),
            "failed owner startup must not create the database"
        );
        open(&path, true).await.unwrap().close().await;
    }

    #[tokio::test]
    async fn runtime_start_failure_leaves_old_admission_in_place() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("workspace.sqlite");
        let controller = WorkspaceController::new(open(&path, true).await.unwrap());
        let old = controller.generation().unwrap();
        let (entered, started) = oneshot::channel();
        let (finish, release) = oneshot::channel();
        let accepted = controller
            .submit(old, |_| async {
                entered.send(()).unwrap();
                let _ = release.await;
                Ok(())
            })
            .unwrap();
        started.await.unwrap();
        let err = match controller.begin_activation_with_runtime(
            ActivationSource::Active(old),
            WorkspaceActivationTarget::Create(path.clone()),
            |_| async { panic!("preparation cannot run if the runtime failed to start") },
            || Err(std::io::Error::other("injected runtime startup failure")),
        ) {
            Ok(receipt) => receipt.wait().await.unwrap_err(),
            Err(err) => err,
        };
        let active = controller.generation();
        finish.send(()).unwrap();
        accepted.await.unwrap();
        assert_eq!(err.code, "storage_error");
        assert_eq!(
            active,
            Some(old),
            "startup failure must not revoke old admission"
        );
        controller.begin_drain(old).unwrap().wait().await.unwrap();
    }
}

/// The owned opening operation to perform after the old workspace drains.
#[derive(Debug)]
pub enum WorkspaceActivationTarget {
    Create(PathBuf),
    /// Create a fresh empty parent directory before acquiring its sidecar.
    CreateInNewDirectory(PathBuf),
    OpenExisting(PathBuf),
}

/// A result receipt only. Dropping it does not cancel the activation supervisor.
#[derive(Debug)]
pub struct WorkspaceActivation {
    result: oneshot::Receiver<Result<WorkspaceGeneration, AppError>>,
}

impl WorkspaceActivation {
    pub async fn wait(self) -> Result<WorkspaceGeneration, AppError> {
        self.result
            .await
            .map_err(|_| AppError::internal("Workspace transition service stopped"))?
    }
}

/// An observer, not the owner of the transition. Dropping/cancelling any or all
/// observers leaves admission closed and teardown supervised. A stuck operation
/// can delay completion indefinitely; a timeout must never release the lock.
#[derive(Clone, Debug)]
pub struct WorkspaceDrain {
    closed: watch::Receiver<bool>,
}

impl WorkspaceDrain {
    pub async fn wait(mut self) -> Result<(), AppError> {
        while !*self.closed.borrow_and_update() {
            self.closed.changed().await.map_err(|_| {
                AppError::internal("Workspace ownership service stopped before teardown completed")
            })?;
        }
        Ok(())
    }
}

/// A dedicated supervisor owns startup and teardown independently of the caller's
/// runtime. Cancelling an open or a command, or shutting down the GUI runtime,
/// cannot drop the lock ahead of SQLx's SQLite worker. This also avoids relying on
/// async work scheduled from Drop on a runtime that may already be stopping.
pub(crate) async fn open(
    database_path: &Path,
    create: bool,
) -> Result<OwnedWorkspacePool, AppError> {
    open_with_runtime(database_path, create, || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    })
    .await
}

async fn open_with_runtime(
    database_path: &Path,
    create: bool,
    build_runtime: impl FnOnce() -> std::io::Result<tokio::runtime::Runtime> + Send + 'static,
) -> Result<OwnedWorkspacePool, AppError> {
    let (owner, physical_database) = WorkspaceOwner::acquire(database_path, create)?;
    let database_path: PathBuf = database_path.into();
    let (reply, result) = oneshot::channel();
    std::thread::Builder::new()
        .name("workspace-owner".into())
        .spawn(move || {
            let runtime = match build_runtime() {
                Ok(runtime) => runtime,
                Err(error) => {
                    // Report failed open only after releasing the target sidecar.
                    drop(owner);
                    let _ = reply.send(Err(error.into()));
                    return;
                }
            };
            let (closed, failure) = runtime.block_on(async move {
                // Construct lazily so even a failed/cancelled initial SQL operation
                // has a pool we can explicitly close before releasing ownership.
                let pool = crate::db::workspace_pool(&physical_database, create);
                let (shutdown, shutdown_requested) = oneshot::channel();
                let (closed, closed_receiver) = watch::channel(false);
                let initialized =
                    crate::db::initialize_workspace(&pool, &database_path, create).await;
                match initialized {
                    Ok(()) => {
                        let owned = OwnedWorkspacePool {
                            pool: pool.clone(),
                            _keepalive: Arc::new(shutdown),
                            closed: closed_receiver,
                            runtime: tokio::runtime::Handle::current(),
                        };
                        // A cancelled receiver drops the returned wrapper and
                        // requests shutdown just like a normal final clone drop.
                        let _ = reply.send(Ok(owned));
                        let _ = shutdown_requested.await;
                        pool.close().await;
                        (Some(closed), None)
                    }
                    Err(error) => {
                        pool.close().await;
                        (None, Some((reply, error)))
                    }
                }
            });
            // Runtime teardown also joins accepted spawn_blocking work. A
            // panicking async operation may have dropped its join handle while
            // its filesystem work is still running. Keep ownership until BOTH
            // SQLx closes and the supervisor runtime has fully stopped.
            drop(runtime);
            drop(owner);
            if let Some(closed) = closed {
                let _ = closed.send(true);
            }
            if let Some((reply, error)) = failure {
                let _ = reply.send(Err(error));
            }
        })?;
    result
        .await
        .map_err(|_| AppError::internal("Workspace ownership service stopped"))?
}
