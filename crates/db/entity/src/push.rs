use sea_orm::entity::prelude::*;

/// A root path that a device pushed with a complete closure.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "push")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub device_id: i64,
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub root_hash: String,
    pub pushed_at: DateTimeUtc,
    /// The paths this push claimed of what its device uploaded; null before they were counted
    pub uploaded_paths: Option<i64>,
    pub uploaded_nar_bytes: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
