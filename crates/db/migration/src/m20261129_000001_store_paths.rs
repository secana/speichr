use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(crate) struct Migration;

#[derive(DeriveIden)]
enum StorePath {
    Table,
    Id,
    Hash,
    Name,
    Origin,
    NarHash,
    NarSize,
    Compression,
    FileHash,
    FileSize,
    Deriver,
    Ca,
    Signatures,
    ObjectKey,
    UpstreamUrl,
    CreatedAt,
    LastAccessAt,
}

#[derive(DeriveIden)]
enum PathReference {
    Table,
    PathId,
    ReferenceHash,
    ReferenceName,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.create_table(store_path_table()).await?;
        manager.create_table(path_reference_table()).await?;
        for index in indexes() {
            manager.create_index(index).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(PathReference::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(StorePath::Table).to_owned())
            .await
    }
}

fn store_path_table() -> TableCreateStatement {
    Table::create()
        .table(StorePath::Table)
        .col(
            ColumnDef::new(StorePath::Id)
                .big_integer()
                .not_null()
                .auto_increment()
                .primary_key(),
        )
        .col(
            ColumnDef::new(StorePath::Hash)
                .string_len(32)
                .not_null()
                .unique_key(),
        )
        .col(ColumnDef::new(StorePath::Name).text().not_null())
        // `own` or `upstream`
        .col(ColumnDef::new(StorePath::Origin).text().not_null())
        .col(ColumnDef::new(StorePath::NarHash).text().not_null())
        .col(ColumnDef::new(StorePath::NarSize).big_integer().not_null())
        .col(ColumnDef::new(StorePath::Compression).text().not_null())
        .col(ColumnDef::new(StorePath::FileHash).text())
        .col(ColumnDef::new(StorePath::FileSize).big_integer())
        .col(ColumnDef::new(StorePath::Deriver).text())
        .col(ColumnDef::new(StorePath::Ca).text())
        .col(ColumnDef::new(StorePath::Signatures).text().not_null())
        // Empty for an upstream NAR that is not stored yet
        .col(ColumnDef::new(StorePath::ObjectKey).text())
        .col(ColumnDef::new(StorePath::UpstreamUrl).text())
        .col(
            ColumnDef::new(StorePath::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(StorePath::LastAccessAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .to_owned()
}

fn path_reference_table() -> TableCreateStatement {
    Table::create()
        .table(PathReference::Table)
        .col(
            ColumnDef::new(PathReference::PathId)
                .big_integer()
                .not_null(),
        )
        // The referenced path need not be stored, so the row carries what a narinfo
        // prints: the basename is `<reference_hash>-<reference_name>`. The hash stays
        // a column of its own for the index and the joins with `store_path.hash`.
        .col(
            ColumnDef::new(PathReference::ReferenceHash)
                .string_len(32)
                .not_null(),
        )
        .col(
            ColumnDef::new(PathReference::ReferenceName)
                .text()
                .not_null(),
        )
        .primary_key(
            Index::create()
                .col(PathReference::PathId)
                .col(PathReference::ReferenceHash),
        )
        .foreign_key(
            ForeignKey::create()
                .name("path_reference_path_fk")
                .from(PathReference::Table, PathReference::PathId)
                .to(StorePath::Table, StorePath::Id)
                .on_update(ForeignKeyAction::NoAction)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

fn indexes() -> Vec<IndexCreateStatement> {
    vec![
        // Which paths refer to a hash (garbage collection)
        Index::create()
            .name("idx_path_reference_reference_hash")
            .table(PathReference::Table)
            .col(PathReference::ReferenceHash)
            .to_owned(),
        // Stored bytes per origin, eviction of the least recently used paths
        Index::create()
            .name("idx_store_path_origin_last_access_at")
            .table(StorePath::Table)
            .col(StorePath::Origin)
            .col(StorePath::LastAccessAt)
            .to_owned(),
        Index::create()
            .name("idx_store_path_object_key")
            .table(StorePath::Table)
            .col(StorePath::ObjectKey)
            .to_owned(),
    ]
}
