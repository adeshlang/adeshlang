pub mod workspace {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "workspaces")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: String,
        #[sea_orm(unique)]
        pub canonical_root: String,
        pub display_name: String,
        pub opened_at_ms: i64,
        pub trust_decision: Option<bool>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod document {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "documents")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: String,
        #[sea_orm(indexed, unique_key = "workspace_path")]
        pub workspace_id: String,
        #[sea_orm(unique_key = "workspace_path")]
        pub relative_path: String,
        pub encoding: String,
        pub newline: String,
        pub saved_fingerprint: Option<String>,
        pub saved_version: i64,
        pub updated_at_ms: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::workspace::Entity",
            from = "Column::WorkspaceId",
            to = "super::workspace::Column::Id",
            on_delete = "Cascade"
        )]
        Workspace,
    }

    impl Related<super::workspace::Entity> for Entity {
        fn to() -> RelationDef { Relation::Workspace.def() }
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod recovery {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "recovery_snapshots")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub document_id: String,
        #[sea_orm(primary_key, auto_increment = false)]
        pub version: i64,
        pub base_fingerprint: String,
        pub content: Vec<u8>,
        pub content_bytes: i64,
        pub created_at_ms: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::document::Entity",
            from = "Column::DocumentId",
            to = "super::document::Column::Id",
            on_delete = "Cascade"
        )]
        Document,
    }

    impl Related<super::document::Entity> for Entity {
        fn to() -> RelationDef { Relation::Document.def() }
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod build_run {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "build_runs")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: String,
        #[sea_orm(indexed)]
        pub workspace_id: String,
        pub document_path: String,
        pub mode: String,
        pub exit_code: Option<i32>,
        pub cancelled: bool,
        pub timed_out: bool,
        pub wall_duration_ms: f64,
        pub started_at_ms: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::workspace::Entity",
            from = "Column::WorkspaceId",
            to = "super::workspace::Column::Id",
            on_delete = "Cascade"
        )]
        Workspace,
    }

    impl Related<super::workspace::Entity> for Entity {
        fn to() -> RelationDef { Relation::Workspace.def() }
    }

    impl ActiveModelBehavior for ActiveModel {}
}
