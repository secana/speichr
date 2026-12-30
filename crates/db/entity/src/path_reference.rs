use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "path_reference")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub path_id: i64,
    /// The referenced path need not be stored
    #[sea_orm(
        primary_key,
        auto_increment = false,
        column_type = "String(StringLen::N(32))"
    )]
    pub reference_hash: String,
    /// The name part of the referenced path: its basename is `<reference_hash>-<reference_name>`
    #[sea_orm(column_type = "Text")]
    pub reference_name: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::store_path::Entity",
        from = "Column::PathId",
        to = "super::store_path::Column::Id",
        on_update = "NoAction",
        on_delete = "Cascade"
    )]
    StorePath,
}

impl Related<super::store_path::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::StorePath.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
