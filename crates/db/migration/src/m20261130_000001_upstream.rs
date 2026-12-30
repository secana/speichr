use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(crate) struct Migration;

#[derive(DeriveIden)]
enum PendingObject {
    Table,
    ObjectKey,
    StoreHash,
    CreatedAt,
}

#[derive(DeriveIden)]
enum UpstreamMiss {
    Table,
    StoreHash,
    CheckedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.create_table(pending_object_table()).await?;
        manager
            .create_index(
                // Garbage collection lists the leftovers older than its grace period
                Index::create()
                    .name("idx_pending_object_created_at")
                    .table(PendingObject::Table)
                    .col(PendingObject::CreatedAt)
                    .to_owned(),
            )
            .await?;
        manager.create_table(upstream_miss_table()).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(UpstreamMiss::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(PendingObject::Table).to_owned())
            .await
    }
}

/// A row is written before an object and removed when the object is committed or discarded.
fn pending_object_table() -> TableCreateStatement {
    Table::create()
        .table(PendingObject::Table)
        .col(
            ColumnDef::new(PendingObject::ObjectKey)
                .text()
                .not_null()
                .primary_key(),
        )
        .col(
            ColumnDef::new(PendingObject::StoreHash)
                .string_len(32)
                .not_null(),
        )
        .col(
            ColumnDef::new(PendingObject::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .to_owned()
}

/// Negative answers of the upstreams, shared by pull-through and the upload filter.
fn upstream_miss_table() -> TableCreateStatement {
    Table::create()
        .table(UpstreamMiss::Table)
        .col(
            ColumnDef::new(UpstreamMiss::StoreHash)
                .string_len(32)
                .not_null()
                .primary_key(),
        )
        .col(
            ColumnDef::new(UpstreamMiss::CheckedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .to_owned()
}
