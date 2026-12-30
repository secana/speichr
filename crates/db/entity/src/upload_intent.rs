use sea_orm::entity::prelude::*;

/// What a device announced for a path that it is about to upload.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "upload_intent")]
pub struct Model {
    #[sea_orm(
        primary_key,
        auto_increment = false,
        column_type = "String(StringLen::N(32))"
    )]
    pub store_hash: String,
    /// The name part of the store path
    #[sea_orm(column_type = "Text")]
    pub name: String,
    pub device_id: i64,
    /// `sha256:<nix base32>`
    #[sea_orm(column_type = "Text")]
    pub nar_hash: String,
    pub nar_size: i64,
    /// Basenames, one per line
    #[sea_orm(column_type = "Text")]
    pub references: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub deriver: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub ca: Option<String>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
