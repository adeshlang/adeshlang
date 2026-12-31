use crate::entities::{document, recovery, workspace};
use sea_orm::{DbBackend, Schema, sea_query::Expr};
use sea_orm_migration::prelude::*;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(Initial), Box::new(WorkspaceTrust)]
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
