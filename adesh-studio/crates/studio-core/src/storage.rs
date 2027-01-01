use crate::{
    StudioError, StudioResult,
    contracts::{BuildRunRecord, MAX_DOCUMENT_BYTES, RecentWorkspace},
    entities::{build_run, document, recovery, workspace},
    migration::Migrator,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectOptions, Database, DatabaseConnection, DbErr,
    EntityTrait, IntoActiveModel, QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};
use sea_orm_migration::MigratorTrait;
use sqlx::sqlite::{SqliteJournalMode, SqliteSynchronous};
use std::{path::PathBuf, sync::mpsc, thread, time::Duration};

const RECOVERY_QUOTA: i64 = 64 * 1024 * 1024;

struct Worker {
    database: DatabaseConnection,
    runtime: tokio::runtime::Runtime,
    recovery_quota: i64,
}

enum Message {
    Call(Box<dyn FnOnce(&mut Worker) + Send>),
    Stop,
}

pub struct Storage {
    sender: mpsc::SyncSender<Message>,
    worker: Option<thread::JoinHandle<()>>,
}

pub struct StoredDocument {
    pub id: String,
    pub version: u32,
    pub recovery: Option<String>,
}

pub struct NewBuildRun {
    pub workspace_id: String,
    pub document_path: String,
    pub mode: String,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub timed_out: bool,
    pub wall_duration_ms: f64,
}

fn db_error(_: DbErr) -> StudioError {
    StudioError::new("storage_error", "Local metadata or recovery could not be stored.")
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

impl Storage {
    pub fn open(path: PathBuf) -> StudioResult<Self> {
        Self::open_with_quota(path, RECOVERY_QUOTA)
    }

    fn open_with_quota(path: PathBuf, recovery_quota: i64) -> StudioResult<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Message>(32);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new().name("studio-storage".into()).spawn(move || {
            let initialized = (|| -> StudioResult<Worker> {
                if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                let database = runtime.block_on(async move {
                    let mut options = ConnectOptions::new("sqlite://studio.sqlite3?mode=rwc");
                    // The driver is used only for typed connection settings; all queries use SeaORM.
                    options.max_connections(1).min_connections(1).sqlx_logging(false)
                        .connect_timeout(Duration::from_secs(3))
                        .acquire_timeout(Duration::from_secs(3))
                        .map_sqlx_sqlite_opts(move |options| options.filename(&path)
                            .foreign_keys(true)
                            .journal_mode(SqliteJournalMode::Wal)
                            .synchronous(SqliteSynchronous::Full)
                            .busy_timeout(Duration::from_secs(3)));
                    let database = Database::connect(options).await.map_err(db_error)?;
                    let transaction = database.begin().await.map_err(db_error)?;
                    Migrator::install(&transaction).await.map_err(db_error)?;
                    let applied = Migrator::get_migration_models(&transaction).await.map_err(db_error)?;
                    let supported = Migrator::migrations();
                    if applied.iter().any(|old| !supported.iter().any(|known| known.name() == old.version)) {
                        return Err(StudioError::new("storage_error", "This database was created by a newer or unsupported Studio version."));
                    }
                    Migrator::up(&transaction, None).await.map_err(db_error)?;
                    transaction.commit().await.map_err(db_error)?;
                    Ok(database)
                })?;
                Ok(Worker { database, runtime, recovery_quota })
            })();
            match initialized {
                Ok(mut state) => {
                    if ready_tx.send(Ok(())).is_ok() {
                        while let Ok(message) = receiver.recv() {
                            match message { Message::Call(operation) => operation(&mut state), Message::Stop => break }
                        }
                    }
                    let _ = state.runtime.block_on(state.database.close());
                }
                Err(error) => { let _ = ready_tx.send(Err(error)); }
            }
        })?;
        let ready = ready_rx.recv().map_err(|_| StudioError::new("storage_error", "Storage worker stopped.")).and_then(|r| r);
        if let Err(error) = ready {
            let _ = worker.join();
            return Err(error);
        }
        Ok(Self { sender, worker: Some(worker) })
    }

    fn call<T: Send + 'static>(&self, f: impl FnOnce(&mut Worker) -> StudioResult<T> + Send + 'static) -> StudioResult<T> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.sender.send(Message::Call(Box::new(move |state| { let _ = tx.send(f(state)); })))
            .map_err(|_| StudioError::new("storage_error", "Storage worker stopped."))?;
        rx.recv().map_err(|_| StudioError::new("storage_error", "Storage operation was interrupted."))?
    }

    pub fn remember_workspace(&self, root: String, name: String) -> StudioResult<String> {
        self.call(move |state| state.runtime.block_on(async {
            let existing = workspace::Entity::find().filter(workspace::Column::CanonicalRoot.eq(&root))
                .one(&state.database).await.map_err(db_error)?;
            let model = if let Some(existing) = existing {
                let mut model = existing.into_active_model();
                model.display_name = Set(name);
                model.opened_at_ms = Set(now());
                model.update(&state.database).await.map_err(db_error)?
            } else {
                workspace::ActiveModel {
                    id: Set(uuid::Uuid::new_v4().to_string()), canonical_root: Set(root),
                    display_name: Set(name), opened_at_ms: Set(now()), trust_decision: Set(None),
                }.insert(&state.database).await.map_err(db_error)?
            };
            Ok(model.id)
        }))
    }

    /// `None` means the user has not been asked yet for this folder.
    pub fn trust_decision(&self, id: String) -> StudioResult<Option<bool>> {
        self.call(move |state| state.runtime.block_on(async {
            Ok(workspace::Entity::find_by_id(id).one(&state.database).await.map_err(db_error)?.and_then(|w| w.trust_decision))
        }))
    }

    pub fn set_trust_decision(&self, id: String, trusted: bool) -> StudioResult<()> {
        self.call(move |state| state.runtime.block_on(async {
            let existing = workspace::Entity::find_by_id(id).one(&state.database).await.map_err(db_error)?
                .ok_or_else(|| StudioError::new("storage_error", "Workspace metadata was not found."))?;
            let mut model = existing.into_active_model();
            model.trust_decision = Set(Some(trusted));
            model.update(&state.database).await.map_err(db_error)?;
            Ok(())
        }))
    }

    pub fn check_entry_recovery(&self, workspace_id: String, path: String) -> StudioResult<()> {
        self.call(move |state| state.runtime.block_on(async {
            let documents = document::Entity::find().filter(document::Column::WorkspaceId.eq(workspace_id))
                .all(&state.database).await.map_err(db_error)?;
            let prefix = format!("{path}/");
            for document in documents.into_iter().filter(|d| d.relative_path == path || d.relative_path.starts_with(&prefix)) {
                if recovery::Entity::find().filter(recovery::Column::DocumentId.eq(document.id)).one(&state.database).await.map_err(db_error)?.is_some() {
                    return Err(StudioError::new("unsaved_changes", "This entry contains recovery edits. Open the file and restore or discard recovery first."));
                }
            }
            Ok(())
        }))
    }

    pub fn rename_entry(&self, workspace_id: String, source: String, target: String) -> StudioResult<()> {
        self.call(move |state| state.runtime.block_on(async {
            let transaction = state.database.begin().await.map_err(db_error)?;
            let documents = document::Entity::find().filter(document::Column::WorkspaceId.eq(workspace_id))
                .all(&transaction).await.map_err(db_error)?;
            let prefix = format!("{source}/");
            for document in documents {
                let next = if document.relative_path == source { target.clone() }
                    else if let Some(suffix) = document.relative_path.strip_prefix(&prefix) { format!("{target}/{suffix}") }
                    else { continue; };
                let mut model = document.into_active_model();
                model.relative_path = Set(next);
                model.update(&transaction).await.map_err(db_error)?;
            }
            transaction.commit().await.map_err(db_error)?;
            Ok(())
        }))
    }

    pub fn recents(&self) -> StudioResult<Vec<RecentWorkspace>> {
        self.call(|state| state.runtime.block_on(async {
            Ok(workspace::Entity::find().order_by_desc(workspace::Column::OpenedAtMs).limit(8)
                .all(&state.database).await.map_err(db_error)?.into_iter()
                .map(|w| RecentWorkspace { id: w.id, name: w.display_name, root: w.canonical_root }).collect())
        }))
    }

    pub fn register_document(&self, workspace_id: String, relative_path: String, encoding: String, newline: String) -> StudioResult<StoredDocument> {
        self.call(move |state| state.runtime.block_on(async {
            let transaction = state.database.begin().await.map_err(db_error)?;
            let existing = document::Entity::find().filter(document::Column::WorkspaceId.eq(&workspace_id))
                .filter(document::Column::RelativePath.eq(&relative_path)).one(&transaction).await.map_err(db_error)?;
            let model = match existing {
                Some(model) => model,
                None => document::ActiveModel {
                    id: Set(uuid::Uuid::new_v4().to_string()), workspace_id: Set(workspace_id),
                    relative_path: Set(relative_path), encoding: Set(encoding), newline: Set(newline),
                    saved_fingerprint: Set(None), saved_version: Set(0), updated_at_ms: Set(now()),
                }.insert(&transaction).await.map_err(db_error)?,
            };
            let snapshot = recovery::Entity::find().filter(recovery::Column::DocumentId.eq(&model.id))
                .order_by_desc(recovery::Column::Version).one(&transaction).await.map_err(db_error)?;
            let latest = model.saved_version.max(snapshot.as_ref().map(|s| s.version).unwrap_or(0));
            let version = u32::try_from(latest).ok().and_then(|v| v.checked_add(1))
                .ok_or_else(|| StudioError::new("resource_limit", "Document version limit reached."))?;
            let recovery = snapshot.map(|s| String::from_utf8(s.content)).transpose()
                .map_err(|_| StudioError::new("storage_error", "Recovery content is invalid UTF-8."))?;
            transaction.commit().await.map_err(db_error)?;
            Ok(StoredDocument { id: model.id, version, recovery })
        }))
    }

    pub fn journal(&self, id: String, version: u32, base: String, text: String) -> StudioResult<()> {
        if text.len() > MAX_DOCUMENT_BYTES {
            return Err(StudioError::new("file_too_large", "Recovery content exceeds the document size limit."));
        }
        self.call(move |state| state.runtime.block_on(async {
            let transaction = state.database.begin().await.map_err(db_error)?;
            let latest = recovery::Entity::find().filter(recovery::Column::DocumentId.eq(&id))
                .order_by_desc(recovery::Column::Version).one(&transaction).await.map_err(db_error)?;
            if version == 0 || latest.as_ref().is_some_and(|s| s.version >= i64::from(version)) {
                return Err(StudioError::new("version_conflict", "Recovery version must increase."));
            }
            let lengths = recovery::Entity::find().select_only().column(recovery::Column::ContentBytes)
                .filter(recovery::Column::DocumentId.ne(&id)).into_tuple::<i64>()
                .all(&transaction).await.map_err(db_error)?;
            let total = lengths.into_iter().try_fold(0i64, |sum, n| sum.checked_add(n).filter(|_| n >= 0))
                .and_then(|sum| sum.checked_add(latest.as_ref().map(|s| s.content_bytes).unwrap_or(0)))
                .and_then(|sum| sum.checked_add(text.len() as i64));
            // Both retained versions count, including the previous snapshot of this document.
            if total.is_none_or(|n| n > state.recovery_quota) {
                return Err(StudioError::new("resource_limit", "Recovery storage is full. Save or explicitly discard existing recovered files."));
            }
            recovery::ActiveModel {
                document_id: Set(id.clone()), version: Set(i64::from(version)), base_fingerprint: Set(base),
                content_bytes: Set(text.len() as i64), content: Set(text.into_bytes()), created_at_ms: Set(now()),
            }.insert(&transaction).await.map_err(db_error)?;
            let mut older = recovery::Entity::delete_many().filter(recovery::Column::DocumentId.eq(&id));
            if let Some(previous) = latest {
                older = older.filter(recovery::Column::Version.lt(previous.version));
            } else {
                older = older.filter(recovery::Column::Version.lt(i64::from(version)));
            }
            older.exec(&transaction).await.map_err(db_error)?;
            transaction.commit().await.map_err(db_error)
        }))
    }

    pub fn saved(&self, id: String, version: u32, fingerprint: String) -> StudioResult<()> {
        self.call(move |state| state.runtime.block_on(async {
            let transaction = state.database.begin().await.map_err(db_error)?;
            let existing = document::Entity::find_by_id(&id).one(&transaction).await.map_err(db_error)?
                .ok_or_else(|| StudioError::new("storage_error", "Document metadata was not found."))?;
            if existing.saved_version > i64::from(version) {
                return Err(StudioError::new("version_conflict", "Saved document version must not decrease."));
            }
            let mut model = existing.into_active_model();
            model.saved_version = Set(i64::from(version));
            model.saved_fingerprint = Set(Some(fingerprint));
            model.updated_at_ms = Set(now());
            model.update(&transaction).await.map_err(db_error)?;
            recovery::Entity::delete_many().filter(recovery::Column::DocumentId.eq(&id))
                .filter(recovery::Column::Version.lte(i64::from(version))).exec(&transaction).await.map_err(db_error)?;
            transaction.commit().await.map_err(db_error)
        }))
    }

    pub fn discard(&self, id: String) -> StudioResult<()> {
        self.call(move |state| state.runtime.block_on(async {
            recovery::Entity::delete_many().filter(recovery::Column::DocumentId.eq(id))
                .exec(&state.database).await.map_err(db_error)?;
            Ok(())
        }))
    }

    pub fn record_build_run(&self, run: NewBuildRun) -> StudioResult<String> {
        const MAX_BUILD_HISTORY_PER_WORKSPACE: u64 = 200;
        let run_id = uuid::Uuid::new_v4().to_string();
        let inserted_id = run_id.clone();
        self.call(move |state| state.runtime.block_on(async {
            let transaction = state.database.begin().await.map_err(db_error)?;
            let workspace_id = run.workspace_id;
            build_run::ActiveModel {
                id: Set(inserted_id),
                workspace_id: Set(workspace_id.clone()),
                document_path: Set(run.document_path.chars().take(512).collect()),
                mode: Set(run.mode.chars().take(64).collect()),
                exit_code: Set(run.exit_code),
                cancelled: Set(run.cancelled),
                timed_out: Set(run.timed_out),
                wall_duration_ms: Set(run.wall_duration_ms.max(0.0)),
                started_at_ms: Set(now()),
            }.insert(&transaction).await.map_err(db_error)?;
            let extra = build_run::Entity::find()
                .filter(build_run::Column::WorkspaceId.eq(&workspace_id))
                .order_by_desc(build_run::Column::StartedAtMs)
                .offset(MAX_BUILD_HISTORY_PER_WORKSPACE)
                .limit(10_000)
                .all(&transaction)
                .await
                .map_err(db_error)?;
            for old in extra {
                build_run::Entity::delete_by_id(old.id).exec(&transaction).await.map_err(db_error)?;
            }
            transaction.commit().await.map_err(db_error)
        }))?;
        Ok(run_id)
    }

    pub fn build_history(&self, workspace_id: String, limit: u32) -> StudioResult<Vec<BuildRunRecord>> {
        let clamped = u64::from(limit.clamp(1, 200));
        self.call(move |state| state.runtime.block_on(async {
            let rows = build_run::Entity::find()
                .filter(build_run::Column::WorkspaceId.eq(workspace_id))
                .order_by_desc(build_run::Column::StartedAtMs)
                .limit(clamped)
                .all(&state.database)
                .await
                .map_err(db_error)?;
            Ok(rows.into_iter().map(|r| BuildRunRecord {
                id: r.id,
                document_path: r.document_path,
                mode: r.mode,
                exit_code: r.exit_code,
                cancelled: r.cancelled,
                timed_out: r.timed_out,
                wall_duration_ms: r.wall_duration_ms,
                started_at_ms: r.started_at_ms,
            }).collect())
        }))
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        let _ = self.sender.send(Message::Stop);
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
