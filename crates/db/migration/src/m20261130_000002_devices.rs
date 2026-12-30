use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(crate) struct Migration;

#[derive(DeriveIden)]
enum Device {
    Table,
    Id,
    Name,
    TokenHash,
    CreatedAt,
    LastUsedAt,
    RevokedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.create_table(device_table()).await?;
        manager.create_index(active_name_index()).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(Device::Table).to_owned())
            .await
    }
}

fn device_table() -> TableCreateStatement {
    Table::create()
        .table(Device::Table)
        .col(
            ColumnDef::new(Device::Id)
                .big_integer()
                .not_null()
                .auto_increment()
                .primary_key(),
        )
        .col(ColumnDef::new(Device::Name).string_len(64).not_null())
        // SHA-256 of the token as 64 hex characters; the token itself is never stored
        .col(
            ColumnDef::new(Device::TokenHash)
                .string_len(64)
                .not_null()
                .unique_key(),
        )
        .col(
            ColumnDef::new(Device::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(ColumnDef::new(Device::LastUsedAt).timestamp_with_time_zone())
        .col(ColumnDef::new(Device::RevokedAt).timestamp_with_time_zone())
        .to_owned()
}

/// A name belongs to one active device at a time; a revoked device keeps its name, so the
/// name can be added again.
fn active_name_index() -> IndexCreateStatement {
    Index::create()
        .name("idx_device_active_name")
        .table(Device::Table)
        .col(Device::Name)
        .unique()
        .and_where(Expr::col(Device::RevokedAt).is_null())
        .to_owned()
}
