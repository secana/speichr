use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(crate) struct Migration;

#[derive(DeriveIden)]
enum UserAccount {
    Table,
    Id,
    Issuer,
    Subject,
    Name,
    DisplayName,
    Email,
    Admin,
    CreatedAt,
    LastLoginAt,
}

#[derive(DeriveIden)]
enum Session {
    Table,
    IdHash,
    UserId,
    CreatedAt,
    ExpiresAt,
    IdToken,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.create_table(user_account_table()).await?;
        manager.create_index(identity_index()).await?;
        manager.create_table(session_table()).await?;
        manager.create_index(session_expiry_index()).await?;
        manager.create_index(session_user_index()).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(Session::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(UserAccount::Table).to_owned())
            .await
    }
}

/// `user` is a reserved word in PostgreSQL, hence `user_account`.
fn user_account_table() -> TableCreateStatement {
    Table::create()
        .table(UserAccount::Table)
        .col(
            ColumnDef::new(UserAccount::Id)
                .big_integer()
                .not_null()
                .auto_increment()
                .primary_key(),
        )
        .col(ColumnDef::new(UserAccount::Issuer).text().not_null())
        .col(ColumnDef::new(UserAccount::Subject).text().not_null())
        .col(
            ColumnDef::new(UserAccount::Name)
                .string_len(255)
                .not_null()
                .unique_key(),
        )
        .col(ColumnDef::new(UserAccount::DisplayName).text())
        .col(ColumnDef::new(UserAccount::Email).text())
        .col(
            ColumnDef::new(UserAccount::Admin)
                .boolean()
                .not_null()
                .default(false),
        )
        .col(
            ColumnDef::new(UserAccount::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(UserAccount::LastLoginAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .to_owned()
}

fn identity_index() -> IndexCreateStatement {
    Index::create()
        .name("idx_user_account_identity")
        .table(UserAccount::Table)
        .col(UserAccount::Issuer)
        .col(UserAccount::Subject)
        .unique()
        .to_owned()
}

fn session_table() -> TableCreateStatement {
    Table::create()
        .table(Session::Table)
        .col(
            // SHA-256 of the session id as 64 hex characters; the id itself is never stored
            ColumnDef::new(Session::IdHash)
                .string_len(64)
                .not_null()
                .primary_key(),
        )
        .col(ColumnDef::new(Session::UserId).big_integer().not_null())
        .col(
            ColumnDef::new(Session::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(Session::ExpiresAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(ColumnDef::new(Session::IdToken).text())
        .foreign_key(
            ForeignKey::create()
                .name("session_user_account_fk")
                .from(Session::Table, Session::UserId)
                .to(UserAccount::Table, UserAccount::Id)
                .on_update(ForeignKeyAction::NoAction)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

fn session_expiry_index() -> IndexCreateStatement {
    Index::create()
        .name("idx_session_expires_at")
        .table(Session::Table)
        .col(Session::ExpiresAt)
        .to_owned()
}

fn session_user_index() -> IndexCreateStatement {
    Index::create()
        .name("idx_session_user_id")
        .table(Session::Table)
        .col(Session::UserId)
        .to_owned()
}
