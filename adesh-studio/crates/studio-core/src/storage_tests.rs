use super::*;
use sea_orm::PaginatorTrait;
use sea_orm_migration::{SchemaManager, seaql_migrations};

fn setup(quota: i64) -> (tempfile::TempDir, Storage, String, String) {
    let temp = tempfile::tempdir().unwrap();
    let storage = Storage::open_with_quota(temp.path().join("studio.sqlite3"), quota).unwrap();
    let workspace = storage.remember_workspace("C:/例/😀".into(), "Project".into()).unwrap();
    let document = storage.register_document(workspace.clone(), "main.adesh".into(), "utf-8".into(), "lf".into()).unwrap().id;
    (temp, storage, workspace, document)
}

#[test]
fn fresh_migration_is_idempotent_and_recents_keep_stable_ids() {
    let (temp, storage, workspace, document) = setup(1024);
    storage.journal(document, 2, "base".into(), "日本語 😀".into()).unwrap();
    drop(storage);
    let storage = Storage::open(temp.path().join("studio.sqlite3")).unwrap();
    assert_eq!(storage.remember_workspace("C:/例/😀".into(), "Renamed".into()).unwrap(), workspace);
    let recents = storage.recents().unwrap();
    assert_eq!(recents.len(), 1);
    assert_eq!(recents[0].name, "Renamed");
    let recovered = storage.register_document(workspace, "main.adesh".into(), "utf-8".into(), "lf".into()).unwrap();
    assert_eq!(recovered.version, 3);
    assert_eq!(recovered.recovery.as_deref(), Some("日本語 😀"));
    storage.call(|state| state.runtime.block_on(async {
        let manager = SchemaManager::new(&state.database);
        assert!(manager.has_table("seaql_migrations").await.unwrap());
        assert!(manager.has_table("workspaces").await.unwrap());
        assert!(manager.has_table("documents").await.unwrap());
        assert!(manager.has_table("recovery_snapshots").await.unwrap());
        assert!(manager.has_table("build_runs").await.unwrap());
        assert_eq!(Migrator::get_applied_migrations(&state.database).await.unwrap().len(), 3);
        Ok(())
    })).unwrap();
}

#[test]
fn upgrades_existing_metadata_without_losing_recovery() {
    let (temp, storage, workspace, document) = setup(1024);
    storage.journal(document.clone(), 2, "base".into(), "keep edits".into()).unwrap();
    storage.call(|state| state.runtime.block_on(async {
        use sea_orm_migration::prelude::*;
        SchemaManager::new(&state.database).alter_table(Table::alter().table(workspace::Entity)
            .drop_column(workspace::Column::TrustDecision).to_owned()).await.unwrap();
        seaql_migrations::Entity::delete_by_id("m20261231_000002_workspace_trust").exec(&state.database).await.unwrap();
        Ok(())
    })).unwrap();
    drop(storage);
    let storage = Storage::open(temp.path().join("studio.sqlite3")).unwrap();
    assert_eq!(storage.trust_decision(workspace.clone()).unwrap(), None);
    let recovered = storage.register_document(workspace, "main.adesh".into(), "utf-8".into(), "lf".into()).unwrap();
    assert_eq!(recovered.id, document);
    assert_eq!(recovered.recovery.as_deref(), Some("keep edits"));
}

#[test]
fn quota_counts_both_retained_versions_and_failed_write_rolls_back() {
    let (_temp, storage, workspace, id) = setup(10);
    storage.journal(id.clone(), 2, "base".into(), "123456".into()).unwrap();
    let error = storage.journal(id.clone(), 3, "base".into(), "abcde".into()).unwrap_err();
    assert_eq!(error.code, "resource_limit");
    let recovered = storage.register_document(workspace, "main.adesh".into(), "utf-8".into(), "lf".into()).unwrap();
    assert_eq!(recovered.recovery.as_deref(), Some("123456"));
    storage.journal(id, 3, "base".into(), "abcd".into()).unwrap();
}

#[test]
fn pruning_and_save_only_remove_the_intended_versions() {
    let (_temp, storage, _, id) = setup(1024);
    for version in 2..6 {
        storage.journal(id.clone(), version, "base".into(), format!("edit {version}")).unwrap();
    }
    let query_id = id.clone();
    storage.call(move |state| state.runtime.block_on(async {
        let versions = recovery::Entity::find().select_only().column(recovery::Column::Version)
            .filter(recovery::Column::DocumentId.eq(query_id)).order_by_asc(recovery::Column::Version)
            .into_tuple::<i64>().all(&state.database).await.unwrap();
        assert_eq!(versions, [4, 5]);
        Ok(())
    })).unwrap();
    storage.saved(id.clone(), 4, "saved".into()).unwrap();
    let query_id = id.clone();
    storage.call(move |state| state.runtime.block_on(async {
        assert_eq!(recovery::Entity::find().filter(recovery::Column::DocumentId.eq(query_id)).count(&state.database).await.unwrap(), 1);
        Ok(())
    })).unwrap();
    assert_eq!(storage.saved(id.clone(), 3, "old".into()).unwrap_err().code, "version_conflict");
    storage.discard(id.clone()).unwrap();
    storage.call(move |state| state.runtime.block_on(async {
        assert_eq!(recovery::Entity::find().filter(recovery::Column::DocumentId.eq(id)).count(&state.database).await.unwrap(), 0);
        Ok(())
    })).unwrap();
}

#[test]
fn typed_queries_treat_metacharacters_as_data_and_foreign_keys_are_enabled() {
    let (_temp, storage, workspace, _) = setup(1024);
    let name = "x'); DROP TABLE documents;--.adesh";
    let doc = storage.register_document(workspace.clone(), name.into(), "utf-8".into(), "lf".into()).unwrap();
    storage.journal(doc.id, 2, "base".into(), "safe".into()).unwrap();
    assert!(storage.register_document(workspace, "bad.adesh".into(), "latin-1".into(), "lf".into()).is_err());
    assert!(storage.journal("missing".into(), 2, "base".into(), "orphan".into()).is_err());
    assert_eq!(storage.recents().unwrap().len(), 1);
}

#[test]
fn future_migration_is_refused_without_deleting_recovery() {
    let (temp, storage, workspace, id) = setup(1024);
    storage.journal(id, 2, "base".into(), "keep me".into()).unwrap();
    storage.call(|state| state.runtime.block_on(async {
        seaql_migrations::ActiveModel { version: Set("m20990101_000001_future".into()), applied_at: Set(0) }
            .insert(&state.database).await.unwrap();
        Ok(())
    })).unwrap();
    drop(storage);
    assert!(Storage::open(temp.path().join("studio.sqlite3")).is_err());
    // Use the ORM independently to verify refusal left user data intact.
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let mut options = ConnectOptions::new("sqlite://studio.sqlite3?mode=rw");
        let path = temp.path().join("studio.sqlite3");
        options.sqlx_logging(false).map_sqlx_sqlite_opts(move |o| o.filename(&path));
        let database = Database::connect(options).await.unwrap();
        assert!(database.ping().await.is_ok());
        assert_eq!(workspace::Entity::find_by_id(workspace).count(&database).await.unwrap(), 1);
        assert_eq!(recovery::Entity::find().one(&database).await.unwrap().unwrap().content, b"keep me");
        database.close().await.unwrap();
    });
}

#[test]
fn records_and_queries_build_history_with_clamped_limit() {
    let (_temp, storage, workspace, _) = setup(1024);
    storage.record_build_run(NewBuildRun {
        workspace_id: workspace.clone(),
        document_path: "a.adesh".into(),
        mode: "interpreter".into(),
        exit_code: Some(0),
        cancelled: false,
        timed_out: false,
        wall_duration_ms: 12.5,
    }).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    storage.record_build_run(NewBuildRun {
        workspace_id: workspace.clone(),
        document_path: "b.adesh".into(),
        mode: "build_dev".into(),
        exit_code: Some(1),
        cancelled: false,
        timed_out: false,
        wall_duration_ms: 45.0,
    }).unwrap();
    let all = storage.build_history(workspace.clone(), 50).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].document_path, "b.adesh");
    assert_eq!(all[0].exit_code, Some(1));
    assert_eq!(all[1].document_path, "a.adesh");
    assert_eq!(all[1].exit_code, Some(0));
    let one = storage.build_history(workspace, 0).unwrap();
    assert_eq!(one.len(), 1);
}
