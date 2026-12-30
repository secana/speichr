use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(crate) struct Migration;

#[derive(DeriveIden)]
enum Device {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum UploadIntent {
    Table,
    StoreHash,
    Name,
    DeviceId,
    NarHash,
    NarSize,
    References,
    Deriver,
    Ca,
    CreatedAt,
}

#[derive(DeriveIden)]
enum Push {
    Table,
    Id,
    DeviceId,
    RootHash,
    PushedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.create_table(upload_intent_table()).await?;
        manager
            .create_index(
                // Garbage collection lists the intents older than its grace period
                Index::create()
                    .name("idx_upload_intent_created_at")
                    .table(UploadIntent::Table)
                    .col(UploadIntent::CreatedAt)
                    .to_owned(),
            )
            .await?;
        manager.create_table(push_table()).await?;
        for index in push_indexes() {
            manager.create_index(index).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(Push::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(UploadIntent::Table).to_owned())
            .await
    }
}

/// What a device announced for a path that it is about to upload, checked against the NAR.
fn upload_intent_table() -> TableCreateStatement {
    Table::create()
        .table(UploadIntent::Table)
        .col(
            ColumnDef::new(UploadIntent::StoreHash)
                .string_len(32)
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(UploadIntent::Name).text().not_null())
        .col(
            ColumnDef::new(UploadIntent::DeviceId)
                .big_integer()
                .not_null(),
        )
        .col(ColumnDef::new(UploadIntent::NarHash).text().not_null())
        .col(
            ColumnDef::new(UploadIntent::NarSize)
                .big_integer()
                .not_null(),
        )
        // Basenames, one per line
        .col(ColumnDef::new(UploadIntent::References).text().not_null())
        .col(ColumnDef::new(UploadIntent::Deriver).text())
        .col(ColumnDef::new(UploadIntent::Ca).text())
        .col(
            ColumnDef::new(UploadIntent::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .foreign_key(
            ForeignKey::create()
                .name("upload_intent_device_fk")
                .from(UploadIntent::Table, UploadIntent::DeviceId)
                .to(Device::Table, Device::Id)
                .on_update(ForeignKeyAction::NoAction)
                .on_delete(ForeignKeyAction::NoAction),
        )
        .to_owned()
}

/// A root path that a device pushed with a complete closure; the roots of the garbage collection.
fn push_table() -> TableCreateStatement {
    Table::create()
        .table(Push::Table)
        .col(
            ColumnDef::new(Push::Id)
                .big_integer()
                .not_null()
                .auto_increment()
                .primary_key(),
        )
        .col(ColumnDef::new(Push::DeviceId).big_integer().not_null())
        .col(ColumnDef::new(Push::RootHash).string_len(32).not_null())
        .col(
            ColumnDef::new(Push::PushedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .foreign_key(
            ForeignKey::create()
                .name("push_device_fk")
                .from(Push::Table, Push::DeviceId)
                .to(Device::Table, Device::Id)
                .on_update(ForeignKeyAction::NoAction)
                .on_delete(ForeignKeyAction::NoAction),
        )
        .to_owned()
}

fn push_indexes() -> Vec<IndexCreateStatement> {
    vec![
        // Which pushes keep a path alive
        Index::create()
            .name("idx_push_root_hash")
            .table(Push::Table)
            .col(Push::RootHash)
            .to_owned(),
        // The live roots are the pushes younger than the retention
        Index::create()
            .name("idx_push_pushed_at")
            .table(Push::Table)
            .col(Push::PushedAt)
            .to_owned(),
    ]
}
