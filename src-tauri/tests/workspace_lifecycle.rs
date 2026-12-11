//! Opt-in lifecycle tests; no desktop command registrations.
use oppenbokforing_desktop_lib::workspace::ownership::{
    WorkspaceActivationTarget, WorkspaceController,
};
use std::time::Duration;
use tokio::sync::oneshot;

const LIMIT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn adapter_creates_and_reopens_a_registered_workspace_with_a_new_generation() {
    use oppenbokforing_desktop_lib::workspace::lifecycle::WorkspaceLifecycle;

    let root = tempfile::tempdir().unwrap();
    let lifecycle = WorkspaceLifecycle::new(root.path().to_path_buf());
    let first = lifecycle
        .begin_create(lifecycle.selection().unwrap(), " Demo ")
        .unwrap()
        .wait()
        .await
        .unwrap();
    let (active, metadata) = lifecycle.active_snapshot().unwrap();
    assert_eq!(first, active);
    assert_eq!(metadata.name, "Demo");
    assert!(metadata.data_dir.join("documents").is_dir());
    assert!(metadata.data_dir.join("exports").is_dir());
    assert!(metadata.database_path.is_file());

    let stale = lifecycle.selection().unwrap();
    let reopened = lifecycle
        .begin_open(stale, metadata.database_path.clone())
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_ne!(first, reopened);
    let (active, reopened_metadata) = lifecycle.active_snapshot().unwrap();
    assert_eq!(active, reopened);
    assert_eq!(reopened_metadata, metadata);
    assert!(lifecycle.begin_open(stale, metadata.database_path).is_err());
    lifecycle
        .begin_close(reopened)
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(lifecycle.active_snapshot().is_none());
    assert!(lifecycle.selection().is_some());
}

#[tokio::test]
async fn initial_open_reserves_epoch_and_installs_metadata_without_a_waiter() {
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("workspace.sqlite");
    let unused = root.path().join("unused.sqlite");
    let controller = WorkspaceController::<String>::empty();
    let epoch = controller.vacancy().unwrap();
    let (started, entered) = oneshot::channel();
    let (release, proceed) = oneshot::channel();
    let receipt = controller
        .begin_initial_activation(
            epoch,
            WorkspaceActivationTarget::Create(first),
            move |_| async move {
                started.send(()).unwrap();
                proceed.await.unwrap();
                Ok("installed metadata".to_string())
            },
        )
        .unwrap();
    tokio::time::timeout(LIMIT, entered).await.unwrap().unwrap();
    assert_eq!(controller.active_snapshot(), None);
    assert_eq!(controller.vacancy(), None);
    assert!(controller
        .begin_initial_activation(
            epoch,
            WorkspaceActivationTarget::Create(unused.clone()),
            |_| async { panic!("a duplicate initial activation must not prepare a candidate") }
        )
        .is_err());
    assert!(!unused.exists());
    drop(receipt);
    release.send(()).unwrap();
    let (generation, metadata) = tokio::time::timeout(LIMIT, async {
        loop {
            if let Some(snapshot) = controller.active_snapshot() {
                break snapshot;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(metadata, "installed metadata");
    let drain = controller.begin_drain(generation).unwrap();
    tokio::time::timeout(LIMIT, drain.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(controller.active_snapshot(), None);
    assert_ne!(controller.vacancy().unwrap(), epoch);
    assert!(controller
        .begin_initial_activation(
            epoch,
            WorkspaceActivationTarget::Create(unused),
            |_| async { panic!("stale vacancy must not prepare a candidate") }
        )
        .is_err());
}
