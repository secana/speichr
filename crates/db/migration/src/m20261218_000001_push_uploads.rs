//! What a push brought: `store_path.uploaded_by` names the device that uploaded an own path,
//! `store_path.push_id` the first push of that device whose closure holds it, and the push
//! keeps the number and NAR bytes of the paths it claimed. Rows from before stay null.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(crate) struct Migration;

#[derive(DeriveIden)]
enum StorePath {
    Table,
    UploadedBy,
    PushId,
}

#[derive(DeriveIden)]
enum Push {
    Table,
    UploadedPaths,
    UploadedNarBytes,
}

const UNCLAIMED_INDEX: &str = "idx_store_path_uploaded_by_push_id";
const PUSH_INDEX: &str = "idx_store_path_push_id";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // SQLite adds one column per statement
        for column in [StorePath::UploadedBy, StorePath::PushId] {
            manager
                .alter_table(
                    Table::alter()
                        .table(StorePath::Table)
                        .add_column(ColumnDef::new(column).big_integer())
                        .to_owned(),
                )
                .await?;
        }
        for column in [Push::UploadedPaths, Push::UploadedNarBytes] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Push::Table)
                        .add_column(ColumnDef::new(column).big_integer())
                        .to_owned(),
                )
                .await?;
        }
        // The uploads of a device that no push claimed yet
        manager
            .create_index(
                Index::create()
                    .name(UNCLAIMED_INDEX)
                    .table(StorePath::Table)
                    .col(StorePath::UploadedBy)
                    .col(StorePath::PushId)
                    .to_owned(),
            )
            .await?;
        // The paths a push claimed
        manager
            .create_index(
                Index::create()
                    .name(PUSH_INDEX)
                    .table(StorePath::Table)
                    .col(StorePath::PushId)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for index in [UNCLAIMED_INDEX, PUSH_INDEX] {
            manager
                .drop_index(Index::drop().name(index).table(StorePath::Table).to_owned())
                .await?;
        }
        for column in [StorePath::UploadedBy, StorePath::PushId] {
            manager
                .alter_table(
                    Table::alter()
                        .table(StorePath::Table)
                        .drop_column(column)
                        .to_owned(),
                )
                .await?;
        }
        for column in [Push::UploadedPaths, Push::UploadedNarBytes] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Push::Table)
                        .drop_column(column)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}
