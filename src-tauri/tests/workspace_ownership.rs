//! First-slice ownership boundary; desktop integration deliberately remains pending.
use oppenbokforing_desktop_lib::{
    db::{connect_owned_workspace, open_owned_existing_workspace},
    error::AppError,
    workspace::ownership::{OwnedWorkspacePool, WorkspaceActivationTarget, WorkspaceController},
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

const DEADLINE: Duration = Duration::from_secs(10);

async fn register(owner: &OwnedWorkspacePool, database: &Path) {
    let database = database.to_path_buf();
    owner.run(move |pool| async move {
        let root = database.parent().unwrap();
        sqlx::query("INSERT INTO workspaces(id,name,database_path,documents_path,exports_path) VALUES('owned-test','private-name',?1,?2,?3)")
            .bind(database.to_string_lossy().as_ref())
            .bind(root.join("documents").to_string_lossy().as_ref())
            .bind(root.join("exports").to_string_lossy().as_ref())
            .execute(&pool).await?;
        Ok(())
    }).await.unwrap();
}

async fn close(owner: OwnedWorkspacePool) {
    tokio::time::timeout(DEADLINE, owner.close())
        .await
        .expect("bounded teardown");
}

async fn reopen(database: &Path) -> OwnedWorkspacePool {
    tokio::time::timeout(DEADLINE, async {
        loop {
            match connect_owned_workspace(database).await {
                Ok(owner) => return owner,
                Err(error) if error.code == "workspace_in_use" => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("unexpected reopen failure: {error:?}"),
            }
        }
    })
    .await
    .expect("ownership released before deadline")
}

#[tokio::test]
async fn owned_boundary_denies_same_workspace_and_permits_different_workspaces() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let database = first.path().join("workspace.sqlite");
    let owner = connect_owned_workspace(&database).await.unwrap();
    register(&owner, &database).await;
    let other = connect_owned_workspace(&second.path().join("workspace.sqlite"))
        .await
        .unwrap();

    for create in [true, false] {
        let result = if create {
            connect_owned_workspace(&database).await
        } else {
            open_owned_existing_workspace(&database).await
        };
        let error = result.expect_err("a second writable open must be refused");
        assert_eq!(error.code, "workspace_in_use");
        let public = serde_json::to_string(&error).unwrap();
        assert!(!public.contains(first.path().to_str().unwrap()));
        assert!(!public.contains("private-name"));
        assert!(!public.contains("workspace.sqlite"));
    }
    close(other).await;
    close(owner).await;
    close(open_owned_existing_workspace(&database).await.unwrap()).await;
}

#[cfg(unix)]
#[tokio::test]
async fn owned_boundary_denies_directory_and_database_symlink_aliases() {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let database = real.join("workspace.sqlite");
    let owner = connect_owned_workspace(&database).await.unwrap();
    std::os::unix::fs::symlink(&real, root.path().join("alias")).unwrap();
    std::os::unix::fs::symlink(&database, root.path().join("alias.sqlite")).unwrap();
    for alias in [
        root.path().join("alias/workspace.sqlite"),
        root.path().join("alias.sqlite"),
    ] {
        let error = connect_owned_workspace(&alias)
            .await
            .expect_err("physical alias");
        assert_eq!(error.code, "workspace_in_use");
    }
    close(owner).await;
    close(
        connect_owned_workspace(&root.path().join("alias.sqlite"))
            .await
            .unwrap(),
    )
    .await;
}

#[tokio::test]
async fn cancelled_caller_does_not_unlock_while_accepted_work_finishes() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let owner = connect_owned_workspace(&database).await.unwrap();
    let operation = owner.clone();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (continue_work, release) = tokio::sync::oneshot::channel();
    let caller = tokio::spawn(async move {
        operation
            .run(move |pool| async move {
                let mut tx = pool.begin().await?;
                sqlx::query("CREATE TABLE accepted_work (value INTEGER NOT NULL)")
                    .execute(&mut *tx)
                    .await?;
                started
                    .send(())
                    .expect("caller still waiting for the barrier");
                release.await.expect("test releases accepted work");
                sqlx::query("INSERT INTO accepted_work VALUES (42)")
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                Ok(())
            })
            .await
    });
    tokio::time::timeout(DEADLINE, entered)
        .await
        .unwrap()
        .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    drop(owner);
    let error = connect_owned_workspace(&database)
        .await
        .expect_err("work is still active");
    assert_eq!(error.code, "workspace_in_use");
    continue_work.send(()).unwrap();

    let reopened = reopen(&database).await;
    let value = reopened
        .run(|pool| async move {
            Ok(
                sqlx::query_scalar::<_, i64>("SELECT value FROM accepted_work")
                    .fetch_one(&pool)
                    .await?,
            )
        })
        .await
        .unwrap();
    assert_eq!(value, 42);
    close(reopened).await;
}

#[test]
fn caller_runtime_shutdown_does_not_cancel_supervised_work_or_unlock() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let caller_runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let owner = caller_runtime
        .block_on(connect_owned_workspace(&database))
        .unwrap();
    let operation = owner.clone();
    let (started, entered) = std::sync::mpsc::channel();
    let (continue_work, release) = tokio::sync::oneshot::channel();
    caller_runtime.spawn(async move {
        operation
            .run(move |pool| async move {
                let mut tx = pool.begin().await?;
                sqlx::query("CREATE TABLE survived_runtime (value INTEGER)")
                    .execute(&mut *tx)
                    .await?;
                started.send(()).unwrap();
                release.await.unwrap();
                sqlx::query("INSERT INTO survived_runtime VALUES (42)")
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                Ok(())
            })
            .await
            .unwrap();
    });
    caller_runtime.block_on(async {
        tokio::time::timeout(DEADLINE, async {
            while entered.try_recv().is_err() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("supervised work starts before deadline");
    });
    drop(caller_runtime);
    drop(owner);
    let verifier = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    verifier.block_on(async {
        assert_eq!(
            connect_owned_workspace(&database).await.unwrap_err().code,
            "workspace_in_use"
        );
        continue_work.send(()).unwrap();
        let owner = reopen(&database).await;
        let value = owner
            .run(|pool| async move {
                Ok(
                    sqlx::query_scalar::<_, i64>("SELECT value FROM survived_runtime")
                        .fetch_one(&pool)
                        .await?,
                )
            })
            .await
            .unwrap();
        assert_eq!(value, 42);
        close(owner).await;
    });
}

#[tokio::test]
async fn panicking_work_rolls_back_before_ownership_can_be_reacquired() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let owner = connect_owned_workspace(&database).await.unwrap();
    let error = owner
        .run(|pool| async move {
            let mut tx = pool.begin().await?;
            sqlx::query("CREATE TABLE must_rollback (value INTEGER)")
                .execute(&mut *tx)
                .await?;
            panic!("test supervised failure");
            #[allow(unreachable_code)]
            Ok::<(), oppenbokforing_desktop_lib::error::AppError>(())
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, "internal_error");
    close(owner).await;
    let owner = reopen(&database).await;
    let exists = owner
        .run(|pool| async move {
            Ok(sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM sqlite_master WHERE name='must_rollback'",
            )
            .fetch_one(&pool)
            .await?)
        })
        .await
        .unwrap();
    assert_eq!(exists, 0);
    close(owner).await;
}

#[tokio::test]
async fn ownership_outlives_detached_blocking_work_during_supervisor_teardown() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let owner = connect_owned_workspace(&database).await.unwrap();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (continue_work, release) = std::sync::mpsc::channel();
    owner
        .run(move |_pool| async move {
            // Model SIE filesystem work whose async join handle is lost on panic.
            tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                release.recv_timeout(DEADLINE).unwrap();
            });
            Ok(())
        })
        .await
        .unwrap();
    tokio::time::timeout(DEADLINE, entered)
        .await
        .unwrap()
        .unwrap();
    let closing = tokio::spawn(owner.close());
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !closing.is_finished(),
        "close must join blocking work before acknowledging teardown"
    );
    assert_eq!(
        connect_owned_workspace(&database).await.unwrap_err().code,
        "workspace_in_use"
    );
    continue_work.send(()).unwrap();
    tokio::time::timeout(DEADLINE, closing)
        .await
        .unwrap()
        .unwrap();
    close(reopen(&database).await).await;
}

#[tokio::test]
async fn controller_admits_synchronously_and_cancelled_waiters_cannot_cancel_drain() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let controller = WorkspaceController::new(connect_owned_workspace(&database).await.unwrap());
    let generation = controller.generation().unwrap();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (continue_work, release) = tokio::sync::oneshot::channel();
    let receipt = controller
        .submit(generation, move |pool| async move {
            let mut tx = pool.begin().await?;
            sqlx::query("CREATE TABLE controller_work (value INTEGER)")
                .execute(&mut *tx)
                .await?;
            started.send(()).unwrap();
            release.await.unwrap();
            sqlx::query("INSERT INTO controller_work VALUES (42)")
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(())
        })
        .unwrap();
    // Never poll the receipt: successful submit itself must own the operation.
    drop(receipt);
    let drain = controller.begin_drain(generation).unwrap();
    assert_eq!(controller.generation(), None);
    let (ran, not_run) = tokio::sync::oneshot::channel();
    assert!(controller
        .submit(generation, move |_| async move {
            let _ = ran.send(());
            Ok(())
        })
        .is_err());
    assert!(
        not_run.await.is_err(),
        "closed admission must not invoke work"
    );
    tokio::time::timeout(DEADLINE, entered)
        .await
        .unwrap()
        .unwrap();
    let waiting = tokio::spawn(drain.clone().wait());
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    assert_eq!(
        connect_owned_workspace(&database).await.unwrap_err().code,
        "workspace_in_use"
    );
    // Even losing the entire controller must not cancel accepted work or drain.
    drop(controller);
    continue_work.send(()).unwrap();
    tokio::time::timeout(DEADLINE, drain.wait())
        .await
        .unwrap()
        .unwrap();
    let reopened = connect_owned_workspace(&database).await.unwrap();
    let value = reopened
        .run(|pool| async move {
            Ok(
                sqlx::query_scalar::<_, i64>("SELECT value FROM controller_work")
                    .fetch_one(&pool)
                    .await?,
            )
        })
        .await
        .unwrap();
    assert_eq!(value, 42);
    close(reopened).await;
}

#[test]
fn controller_submission_and_drain_survive_caller_runtime_shutdown() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let caller = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let controller =
        WorkspaceController::new(caller.block_on(connect_owned_workspace(&database)).unwrap());
    let generation = controller.generation().unwrap();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (continue_work, release) = tokio::sync::oneshot::channel();
    // Submit outside any entered runtime and never poll the receipt.
    drop(
        controller
            .submit(generation, move |pool| async move {
                let mut tx = pool.begin().await?;
                sqlx::query("CREATE TABLE controller_survived_runtime (value INTEGER)")
                    .execute(&mut *tx)
                    .await?;
                started.send(()).unwrap();
                release.await.unwrap();
                sqlx::query("INSERT INTO controller_survived_runtime VALUES (42)")
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                Ok(())
            })
            .unwrap(),
    );
    let drain = controller.begin_drain(generation).unwrap();
    drop(controller);
    drop(caller);
    let verifier = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    verifier.block_on(async {
        tokio::time::timeout(DEADLINE, entered)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            connect_owned_workspace(&database).await.unwrap_err().code,
            "workspace_in_use"
        );
        continue_work.send(()).unwrap();
        tokio::time::timeout(DEADLINE, drain.wait())
            .await
            .unwrap()
            .unwrap();
        let reopened = connect_owned_workspace(&database).await.unwrap();
        let value = reopened
            .run(|pool| async move {
                Ok(
                    sqlx::query_scalar::<_, i64>("SELECT value FROM controller_survived_runtime")
                        .fetch_one(&pool)
                        .await?,
                )
            })
            .await
            .unwrap();
        assert_eq!(value, 42);
        close(reopened).await;
    });
}

#[tokio::test]
async fn controller_rejects_delayed_generation_after_same_database_reopens() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let controller = WorkspaceController::new(connect_owned_workspace(&database).await.unwrap());
    let old = controller.generation().unwrap();
    let delayed = controller.clone();
    let (captured, ready) = tokio::sync::oneshot::channel();
    let (resume, gate) = tokio::sync::oneshot::channel();
    let (ran, not_run) = tokio::sync::oneshot::channel();
    let request = tokio::spawn(async move {
        captured.send(()).unwrap();
        gate.await.unwrap();
        match delayed.submit(old, move |_| async move {
            let _ = ran.send(());
            Ok(())
        }) {
            Err(error) => error,
            Ok(receipt) => {
                receipt.await.unwrap();
                panic!("stale request was admitted")
            }
        }
    });
    tokio::time::timeout(DEADLINE, ready)
        .await
        .unwrap()
        .unwrap();
    let drain = controller.begin_drain(old).unwrap();
    tokio::time::timeout(DEADLINE, drain.wait())
        .await
        .unwrap()
        .unwrap();
    let current = controller
        .install(old, connect_owned_workspace(&database).await.unwrap())
        .unwrap();
    assert_ne!(
        old, current,
        "reopening the same path creates a new generation"
    );
    resume.send(()).unwrap();
    let error = tokio::time::timeout(DEADLINE, request)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(error.code, "workspace_not_open");
    assert!(tokio::time::timeout(DEADLINE, not_run)
        .await
        .unwrap()
        .is_err());
    assert!(
        controller.begin_drain(old).is_err(),
        "stale transition cannot close new admission"
    );
    assert_eq!(controller.generation(), Some(current));
    controller
        .submit(current, |pool| async move {
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT 42")
                    .fetch_one(&pool)
                    .await?,
                42
            );
            Ok(())
        })
        .unwrap()
        .await
        .unwrap();
    tokio::time::timeout(DEADLINE, controller.begin_drain(current).unwrap().wait())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn controller_keeps_admission_closed_through_runtime_teardown() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let controller = WorkspaceController::new(connect_owned_workspace(&database).await.unwrap());
    let generation = controller.generation().unwrap();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (continue_work, release) = std::sync::mpsc::channel();
    controller
        .submit(generation, move |_| async move {
            tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                release.recv_timeout(DEADLINE).unwrap();
            });
            Ok(())
        })
        .unwrap()
        .await
        .unwrap();
    tokio::time::timeout(DEADLINE, entered)
        .await
        .unwrap()
        .unwrap();
    let drain = controller.begin_drain(generation).unwrap();
    let replacement = connect_owned_workspace(&other.path().join("workspace.sqlite"))
        .await
        .unwrap();
    assert!(
        controller.install(generation, replacement.clone()).is_err(),
        "cannot install during old runtime teardown"
    );
    close(replacement).await;
    assert!(controller.submit(generation, |_| async { Ok(()) }).is_err());
    assert_eq!(
        connect_owned_workspace(&database).await.unwrap_err().code,
        "workspace_in_use"
    );
    continue_work.send(()).unwrap();
    tokio::time::timeout(DEADLINE, drain.wait())
        .await
        .unwrap()
        .unwrap();
    let current = controller
        .install(
            generation,
            connect_owned_workspace(&database).await.unwrap(),
        )
        .unwrap();
    tokio::time::timeout(DEADLINE, controller.begin_drain(current).unwrap().wait())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn delayed_replacement_cannot_install_after_an_intervening_activation_drains() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let delayed = tempfile::tempdir().unwrap();
    let controller = WorkspaceController::new(
        connect_owned_workspace(&first.path().join("workspace.sqlite"))
            .await
            .unwrap(),
    );
    let old = controller.generation().unwrap();
    tokio::time::timeout(DEADLINE, controller.begin_drain(old).unwrap().wait())
        .await
        .unwrap()
        .unwrap();
    let delayed_owner = connect_owned_workspace(&delayed.path().join("workspace.sqlite"))
        .await
        .unwrap();
    let current = controller
        .install(
            old,
            connect_owned_workspace(&second.path().join("workspace.sqlite"))
                .await
                .unwrap(),
        )
        .unwrap();
    tokio::time::timeout(DEADLINE, controller.begin_drain(current).unwrap().wait())
        .await
        .unwrap()
        .unwrap();
    assert!(
        controller.install(old, delayed_owner).is_err(),
        "first transition cannot complete the second one"
    );
    assert_eq!(controller.generation(), None);
}

#[tokio::test]
async fn controller_generation_is_not_interchangeable_between_controllers() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let controller = WorkspaceController::new(
        connect_owned_workspace(&first.path().join("workspace.sqlite"))
            .await
            .unwrap(),
    );
    let other = WorkspaceController::new(
        connect_owned_workspace(&second.path().join("workspace.sqlite"))
            .await
            .unwrap(),
    );
    let generation = controller.generation().unwrap();
    let foreign = other.generation().unwrap();
    assert_ne!(generation, foreign);
    assert!(controller.submit(foreign, |_| async { Ok(()) }).is_err());
    assert!(controller.begin_drain(foreign).is_err());
    let third = tempfile::tempdir().unwrap();
    let replacement = connect_owned_workspace(&third.path().join("workspace.sqlite"))
        .await
        .unwrap();
    assert!(
        controller.install(generation, replacement.clone()).is_err(),
        "active session requires explicit drain"
    );
    close(replacement).await;
    tokio::time::timeout(DEADLINE, controller.begin_drain(generation).unwrap().wait())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(DEADLINE, other.begin_drain(foreign).unwrap().wait())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn activation_reserves_install_until_the_supervised_factory_finishes() {
    let root = tempfile::tempdir().unwrap();
    let replacement_root = tempfile::tempdir().unwrap();
    let controller = WorkspaceController::new(
        connect_owned_workspace(&root.path().join("workspace.sqlite"))
            .await
            .unwrap(),
    );
    let old = controller.generation().unwrap();
    let replacement_path = replacement_root.path().join("workspace.sqlite");
    let (started, entered) = tokio::sync::oneshot::channel();
    let (continue_open, release) = tokio::sync::oneshot::channel();
    let activation = controller
        .begin_activation(
            old,
            WorkspaceActivationTarget::Create(replacement_path),
            move |_| async move {
                started.send(()).unwrap();
                release.await.unwrap();
                Ok(())
            },
        )
        .unwrap();
    // Admission and factory execution must not depend on polling this receipt.
    tokio::time::timeout(DEADLINE, entered)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(controller.generation(), None);
    let (called, not_called) = tokio::sync::oneshot::channel();
    assert!(controller
        .begin_activation(
            old,
            WorkspaceActivationTarget::Create(root.path().join("unused.sqlite")),
            move |_| async move {
                let _ = called.send(());
                panic!("a duplicate activation must never run");
            }
        )
        .is_err());
    assert!(not_called.await.is_err());
    assert!(controller.submit(old, |_| async { Ok(()) }).is_err());
    assert!(controller.begin_drain(old).is_err());

    let unrelated_root = tempfile::tempdir().unwrap();
    let unrelated = connect_owned_workspace(&unrelated_root.path().join("workspace.sqlite"))
        .await
        .unwrap();
    let bypass = controller.install(old, unrelated.clone());
    // Always release the barrier, including the RED case.
    continue_open.send(()).unwrap();
    let outcome = tokio::time::timeout(DEADLINE, activation.wait())
        .await
        .unwrap();
    let observed = controller.generation();
    let drain = observed.map(|current| controller.begin_drain(current).unwrap());
    close(unrelated).await;
    if let Some(drain) = drain {
        tokio::time::timeout(DEADLINE, drain.wait())
            .await
            .unwrap()
            .unwrap();
    }
    assert!(
        bypass.is_err(),
        "manual install bypassed a reserved activation"
    );
    let current = outcome.unwrap();
    assert_ne!(old, current);
    assert_eq!(observed, Some(current));
}

#[tokio::test]
async fn failed_activation_is_terminal_and_cannot_be_completed_by_a_stale_install() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let controller = WorkspaceController::new(connect_owned_workspace(&database).await.unwrap());
    let old = controller.generation().unwrap();
    let missing = root.path().join("missing.sqlite");
    let activation = controller
        .begin_activation(
            old,
            WorkspaceActivationTarget::OpenExisting(missing),
            |_| async { Ok(()) },
        )
        .unwrap();
    let error = tokio::time::timeout(DEADLINE, activation.wait())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code, "validation_error");
    assert_eq!(controller.generation(), None);
    assert!(controller.submit(old, |_| async { Ok(()) }).is_err());
    assert!(controller.begin_drain(old).is_err());
    // The failed factory must not leave the old drain token usable for install.
    let reopened = connect_owned_workspace(&database).await.unwrap();
    let bypass = controller.install(old, reopened.clone());
    if let Ok(current) = bypass.as_ref() {
        let drain = controller.begin_drain(*current).unwrap();
        close(reopened).await;
        tokio::time::timeout(DEADLINE, drain.wait())
            .await
            .unwrap()
            .unwrap();
    } else {
        close(reopened).await;
    }
    assert!(
        bypass.is_err(),
        "failed activation left a reusable install token"
    );
    assert!(controller
        .begin_activation(
            old,
            WorkspaceActivationTarget::Create(database),
            |_| async { panic!("a failed controller requires explicit reconstruction") }
        )
        .is_err());
}

#[tokio::test]
async fn failed_replacement_waits_for_candidate_teardown_before_reporting_error() {
    for (panic, code) in [(false, "validation_error"), (true, "internal_error")] {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let target_db = target.path().join("workspace.sqlite");
        let controller = WorkspaceController::new(
            connect_owned_workspace(&source.path().join("workspace.sqlite"))
                .await
                .unwrap(),
        );
        let (started, entered) = tokio::sync::oneshot::channel();
        let (release, finish) = std::sync::mpsc::channel();
        let activation = controller
            .begin_activation(
                controller.generation().unwrap(),
                WorkspaceActivationTarget::Create(target_db.clone()),
                move |_| async move {
                    tokio::task::spawn_blocking(move || {
                        started.send(()).unwrap();
                        let _ = finish.recv_timeout(DEADLINE);
                    });
                    assert!(!panic, "injected panic in candidate preparation");
                    Err(AppError::validation(
                        "Replacement preparation failed",
                        "databasePath",
                    ))
                },
            )
            .unwrap();
        tokio::time::timeout(DEADLINE, entered)
            .await
            .unwrap()
            .unwrap();
        let mut result = std::pin::pin!(activation.wait());
        let early = tokio::time::timeout(Duration::from_millis(100), &mut result).await;
        release.send(()).unwrap();
        assert!(
            early.is_err(),
            "activation reported failure before candidate teardown"
        );
        let err = tokio::time::timeout(DEADLINE, result)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, code);
        assert_eq!(controller.generation(), None);
        close(connect_owned_workspace(&target_db).await.unwrap()).await;
    }
}

#[tokio::test]
async fn replacement_survives_dropped_receipt_and_caller_runtime_shutdown() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let target_db = target.path().join("workspace.sqlite");
    let controller = WorkspaceController::new(
        connect_owned_workspace(&source.path().join("workspace.sqlite"))
            .await
            .unwrap(),
    );
    let old = controller.generation().unwrap();
    let (begin, entered) = tokio::sync::oneshot::channel();
    let (continue_preparation, release) = tokio::sync::oneshot::channel();
    let caller_controller = controller.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            drop(
                caller_controller
                    .begin_activation(
                        old,
                        WorkspaceActivationTarget::Create(target_db),
                        |_| async move {
                            begin.send(()).unwrap();
                            release.await.unwrap();
                            Ok(())
                        },
                    )
                    .unwrap(),
            );
        });
    })
    .join()
    .unwrap();

    tokio::time::timeout(DEADLINE, entered)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(controller.generation(), None);
    continue_preparation.send(()).unwrap();
    let current = tokio::time::timeout(DEADLINE, async {
        loop {
            if let Some(current) = controller.generation() {
                break current;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_ne!(old, current);
    tokio::time::timeout(DEADLINE, controller.begin_drain(current).unwrap().wait())
        .await
        .unwrap()
        .unwrap();
}

struct OwnerChild(Child, Option<std::thread::JoinHandle<()>>);
impl Drop for OwnerChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        if let Some(reader) = self.1.take() {
            let _ = reader.join();
        }
    }
}
fn child(database: &Path) -> OwnerChild {
    // Install cleanup before waiting for readiness, including on timeout/panic.
    let mut child = OwnerChild(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ownership_child", "--nocapture"])
            .env("WORKSPACE_OWNERSHIP_TEST_DATABASE", database)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
        None,
    );
    let output = child.0.stdout.take().unwrap();
    let (ready, receiver) = std::sync::mpsc::channel();
    child.1 = Some(std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let Ok(line) = line else {
                break;
            };
            if line.contains("OWNER_READY") {
                let _ = ready.send(());
            }
        }
    }));
    receiver
        .recv_timeout(DEADLINE)
        .expect("child ownership readiness");
    child
}

#[test]
fn ownership_child() {
    let Some(database) = std::env::var_os("WORKSPACE_OWNERSHIP_TEST_DATABASE") else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let owner = runtime
        .block_on(connect_owned_workspace(Path::new(&database)))
        .unwrap();
    println!("OWNER_READY");
    std::io::stdout().flush().unwrap();
    let mut byte = [0];
    let _ = std::io::stdin().read(&mut byte);
    runtime.block_on(close(owner));
}

#[tokio::test]
async fn owned_boundary_denies_other_process_then_releases_on_process_exit() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("workspace.sqlite");
    let mut owner = child(&database);
    let error = connect_owned_workspace(&database)
        .await
        .expect_err("other process owns workspace");
    assert_eq!(error.code, "workspace_in_use");
    owner.0.kill().unwrap();
    owner.0.wait().unwrap();
    close(connect_owned_workspace(&database).await.unwrap()).await;
}
