use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "store_path")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(column_type = "String(StringLen::N(32))", unique)]
    pub hash: String,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    /// `own` or `upstream`
    #[sea_orm(column_type = "Text")]
    pub origin: String,
    /// `sha256:<nix base32>`
    #[sea_orm(column_type = "Text")]
    pub nar_hash: String,
    pub nar_size: i64,
    #[sea_orm(column_type = "Text")]
    pub compression: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub file_hash: Option<String>,
    pub file_size: Option<i64>,
    #[sea_orm(column_type = "Text", nullable)]
    pub deriver: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub ca: Option<String>,
    /// One signature per line
    #[sea_orm(column_type = "Text")]
    pub signatures: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub object_key: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub upstream_url: Option<String>,
    pub created_at: DateTimeUtc,
    pub last_access_at: DateTimeUtc,
    /// The device that uploaded an own path
    pub uploaded_by: Option<i64>,
    /// The first push of `uploaded_by` whose closure holds the path
    pub push_id: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::path_reference::Entity")]
    PathReference,
}

impl Related<super::path_reference::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PathReference.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
