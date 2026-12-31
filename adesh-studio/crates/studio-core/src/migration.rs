use crate::entities::{build_run, document, recovery, workspace};
use sea_orm::{DbBackend, Schema, sea_query::Expr};
use sea_orm_migration::prelude::*;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(Initial), Box::new(WorkspaceTrust), Box::new(BuildRuns)]
    }
}

struct BuildRuns;

impl MigrationName for BuildRuns {
    fn name(&self) -> &str { "m20261231_000003_build_runs" }
}

#[async_trait::async_trait]
impl MigrationTrait for BuildRuns {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table("build_runs").await? { return Ok(()); }
        let schema = Schema::new(DbBackend::Sqlite);
        let mut table = schema.create_table_from_entity(build_run::Entity);
        table.check(Expr::col(build_run::Column::WallDurationMs).gte(0.0));
        manager.create_table(table).await?;
        for index in schema.create_index_from_entity(build_run::Entity) {
            manager.create_index(index).await?;
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom("Downgrades are not supported; recovery data must not be deleted.".into()))
    }
}

struct WorkspaceTrust;

impl MigrationName for WorkspaceTrust {
    fn name(&self) -> &str { "m20261231_000002_workspace_trust" }
}

#[async_trait::async_trait]
impl MigrationTrait for WorkspaceTrust {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_column("workspaces", "trust_decision").await? { return Ok(()); }
        manager.alter_table(Table::alter().table(workspace::Entity)
            .add_column(ColumnDef::new(workspace::Column::TrustDecision).boolean().null()).to_owned()).await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom("Downgrades are not supported; recovery data must not be deleted.".into()))
    }
}

struct Initial;

impl MigrationName for Initial {
    fn name(&self) -> &str { "m20260801_000001_initial" }
}

#[async_trait::async_trait]
impl MigrationTrait for Initial {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let schema = Schema::new(DbBackend::Sqlite);
        manager.create_table(schema.create_table_from_entity(workspace::Entity)).await?;
        let mut documents = schema.create_table_from_entity(document::Entity);
        documents
            .check(Expr::col(document::Column::Encoding).is_in(["utf-8", "utf-8-bom"]))
            .check(Expr::col(document::Column::Newline).is_in(["lf", "crlf"]))
            .check(Expr::col(document::Column::SavedVersion).gte(0));
        manager.create_table(documents).await?;
        for index in schema.create_index_from_entity(document::Entity) {
            manager.create_index(index).await?;
        }
        let mut snapshots = schema.create_table_from_entity(recovery::Entity);
        snapshots
            .check(Expr::col(recovery::Column::Version).gte(0))
            .check(Expr::col(recovery::Column::ContentBytes).gte(0));
        manager.create_table(snapshots).await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom("Downgrades are not supported; recovery data must not be deleted.".into()))
    }
}
