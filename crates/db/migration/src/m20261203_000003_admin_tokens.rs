//! The tokens of admins, for scripts and the CLI: `admin_token` belongs to a user and is valid
//! while the owner is an admin.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(crate) struct Migration;

#[derive(DeriveIden)]
enum UserAccount {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum AdminToken {
    Table,
    Id,
    UserId,
    Label,
    TokenHash,
    CreatedAt,
    LastUsedAt,
    RevokedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.create_table(admin_token_table()).await?;
        manager.create_index(user_index()).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(AdminToken::Table).to_owned())
            .await
    }
}

fn admin_token_table() -> TableCreateStatement {
    Table::create()
        .table(AdminToken::Table)
        .col(
            ColumnDef::new(AdminToken::Id)
                .big_integer()
                .not_null()
                .auto_increment()
                .primary_key(),
        )
        .col(ColumnDef::new(AdminToken::UserId).big_integer().not_null())
        .col(ColumnDef::new(AdminToken::Label).string_len(64))
        // SHA-256 of the token as 64 hex characters; the token itself is never stored
        .col(
            ColumnDef::new(AdminToken::TokenHash)
                .string_len(64)
                .not_null()
                .unique_key(),
        )
        .col(
            ColumnDef::new(AdminToken::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(ColumnDef::new(AdminToken::LastUsedAt).timestamp_with_time_zone())
        .col(ColumnDef::new(AdminToken::RevokedAt).timestamp_with_time_zone())
        .foreign_key(
            ForeignKey::create()
                .name("admin_token_user_account_fk")
                .from(AdminToken::Table, AdminToken::UserId)
                .to(UserAccount::Table, UserAccount::Id)
                .on_update(ForeignKeyAction::NoAction)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

fn user_index() -> IndexCreateStatement {
    Index::create()
        .name("idx_admin_token_user_id")
        .table(AdminToken::Table)
        .col(AdminToken::UserId)
        .to_owned()
}
