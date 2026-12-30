//! Moves the token of a device into the table `device_token`, so a device can have tokens with a
//! scope. Every existing token becomes a `write` token, so the running agents keep working.

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, sqlx};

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

#[derive(DeriveIden)]
enum DeviceToken {
    Table,
    Id,
    DeviceId,
    Scope,
    Label,
    TokenHash,
    CreatedAt,
    LastUsedAt,
    RevokedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.get_database_backend() == DbBackend::Sqlite {
            return up_sqlite(manager).await;
        }
        for statement in statements(|s| s.build(PostgresQueryBuilder), drop_columns_postgres())? {
            manager
                .get_connection()
                .execute_unprepared(&statement)
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Migration(
            "the migration of the device tokens cannot be reversed: a device has several tokens, \
             but the old schema holds one"
                .to_string(),
        ))
    }
}

/// SQLite cannot drop a column that has a unique constraint, so the table `device` is built
/// again. The tables that refer to it must not react to the drop, so this runs on one connection
/// with foreign keys off (the pragma does nothing inside a transaction and is per connection),
/// in a transaction of its own that undoes everything on a failure.
async fn up_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let SchemaManagerConnection::Connection(db) = manager.get_connection() else {
        return Err(DbErr::Migration(
            "the migration of the device tokens needs a connection, not a transaction".to_string(),
        ));
    };
    // A run that committed but died before the migration was recorded is complete
    if manager.has_table("device_token").await?
        && !manager.has_column("device", "token_hash").await?
    {
        return Ok(());
    }
    let statements = statements(|s| s.build(SqliteQueryBuilder), rebuild_device_sqlite()?)?;
    rebuild_on_one_connection(db, &statements)
        .await
        .map_err(|e| DbErr::Migration(format!("cannot move the device tokens: {e}")))
}

async fn rebuild_on_one_connection(
    db: &DatabaseConnection,
    statements: &[String],
) -> Result<(), sqlx::Error> {
    let mut connection = db.get_sqlite_connection_pool().acquire().await?;
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *connection)
        .await?;
    let result = run_transaction(&mut connection, statements).await;
    // The connection goes back to the pool and must enforce foreign keys again
    let restored = sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *connection)
        .await;
    result?;
    restored.map(|_| ())
}

async fn run_transaction(
    connection: &mut sqlx::SqliteConnection,
    statements: &[String],
) -> Result<(), sqlx::Error> {
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *connection)
        .await?;
    match run_checked(connection, statements).await {
        Ok(()) => {
            sqlx::query("COMMIT").execute(&mut *connection).await?;
            Ok(())
        }
        Err(error) => {
            // The original error matters more than a failed rollback
            let _ = sqlx::query("ROLLBACK").execute(&mut *connection).await;
            Err(error)
        }
    }
}

async fn run_checked(
    connection: &mut sqlx::SqliteConnection,
    statements: &[String],
) -> Result<(), sqlx::Error> {
    for statement in statements {
        // The SQL text is built by sea-query from fixed identifiers and holds no input
        sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
            .execute(&mut *connection)
            .await?;
    }
    let violations = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&mut *connection)
        .await?;
    if violations.is_empty() {
        Ok(())
    } else {
        Err(sqlx::Error::Protocol(format!(
            "{} rows violate a foreign key after the rebuild of the table device",
            violations.len()
        )))
    }
}

/// The new table, its indexes, the copy of the tokens and the statements that remove the old
/// columns of `device`.
fn statements(
    build: impl Fn(&Step) -> String,
    drop_old_columns: Vec<Step>,
) -> Result<Vec<String>, DbErr> {
    let mut steps = vec![
        Step::Table(token_table()),
        Step::Index(token_device_index()),
        Step::Insert(copy_tokens()?),
    ];
    steps.extend(drop_old_columns);
    Ok(steps.iter().map(build).collect())
}

enum Step {
    Table(TableCreateStatement),
    Index(IndexCreateStatement),
    Insert(InsertStatement),
    Alter(TableAlterStatement),
    DropTable(TableDropStatement),
    Rename(TableRenameStatement),
}

impl Step {
    fn build<B: SchemaBuilder + QueryBuilder>(&self, builder: B) -> String {
        match self {
            Self::Table(s) => s.build(builder),
            Self::Index(s) => s.build(builder),
            Self::Insert(s) => s.to_string(builder),
            Self::Alter(s) => s.build(builder),
            Self::DropTable(s) => s.build(builder),
            Self::Rename(s) => s.build(builder),
        }
    }
}

fn token_table() -> TableCreateStatement {
    Table::create()
        .table(DeviceToken::Table)
        .col(
            ColumnDef::new(DeviceToken::Id)
                .big_integer()
                .not_null()
                .auto_increment()
                .primary_key(),
        )
        .col(
            ColumnDef::new(DeviceToken::DeviceId)
                .big_integer()
                .not_null(),
        )
        // `read` or `write`
        .col(ColumnDef::new(DeviceToken::Scope).string_len(8).not_null())
        .col(ColumnDef::new(DeviceToken::Label).string_len(64))
        // SHA-256 of the token as 64 hex characters; the token itself is never stored
        .col(
            ColumnDef::new(DeviceToken::TokenHash)
                .string_len(64)
                .not_null()
                .unique_key(),
        )
        .col(
            ColumnDef::new(DeviceToken::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(ColumnDef::new(DeviceToken::LastUsedAt).timestamp_with_time_zone())
        .col(ColumnDef::new(DeviceToken::RevokedAt).timestamp_with_time_zone())
        .foreign_key(
            ForeignKey::create()
                .name("device_token_device_fk")
                .from(DeviceToken::Table, DeviceToken::DeviceId)
                .to(Device::Table, Device::Id)
                .on_update(ForeignKeyAction::NoAction)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

fn token_device_index() -> IndexCreateStatement {
    Index::create()
        .name("idx_device_token_device_id")
        .table(DeviceToken::Table)
        .col(DeviceToken::DeviceId)
        .to_owned()
}

/// The token of a revoked device is revoked with it.
fn copy_tokens() -> Result<InsertStatement, DbErr> {
    let mut select = Query::select();
    select
        .column(Device::Id)
        .expr(Expr::val("write"))
        .columns([
            Device::TokenHash,
            Device::CreatedAt,
            Device::LastUsedAt,
            Device::RevokedAt,
        ])
        .from(Device::Table);
    let mut insert = Query::insert();
    insert
        .into_table(DeviceToken::Table)
        .columns([
            DeviceToken::DeviceId,
            DeviceToken::Scope,
            DeviceToken::TokenHash,
            DeviceToken::CreatedAt,
            DeviceToken::LastUsedAt,
            DeviceToken::RevokedAt,
        ])
        .select_from(select)
        .map_err(|e| DbErr::Migration(format!("cannot copy the device tokens: {e}")))?;
    Ok(insert.clone())
}

fn drop_columns_postgres() -> Vec<Step> {
    vec![Step::Alter(
        Table::alter()
            .table(Device::Table)
            .drop_column(Device::TokenHash)
            .drop_column(Device::LastUsedAt)
            .to_owned(),
    )]
}

#[derive(DeriveIden)]
enum DeviceNew {
    Table,
}

/// The table `device` without the two columns, with the same partial index on active names.
fn rebuild_device_sqlite() -> Result<Vec<Step>, DbErr> {
    let table = Table::create()
        .table(DeviceNew::Table)
        .col(
            ColumnDef::new(Device::Id)
                .big_integer()
                .not_null()
                .auto_increment()
                .primary_key(),
        )
        .col(ColumnDef::new(Device::Name).string_len(64).not_null())
        .col(
            ColumnDef::new(Device::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(ColumnDef::new(Device::RevokedAt).timestamp_with_time_zone())
        .to_owned();
    let mut copy = Query::select();
    copy.columns([
        Device::Id,
        Device::Name,
        Device::CreatedAt,
        Device::RevokedAt,
    ])
    .from(Device::Table);
    let mut insert = Query::insert();
    insert.into_table(DeviceNew::Table).columns([
        Device::Id,
        Device::Name,
        Device::CreatedAt,
        Device::RevokedAt,
    ]);
    insert
        .select_from(copy)
        .map_err(|e| DbErr::Migration(format!("cannot copy the devices: {e}")))?;
    Ok(vec![
        Step::Table(table),
        Step::Insert(insert.clone()),
        Step::DropTable(Table::drop().table(Device::Table).to_owned()),
        Step::Rename(
            Table::rename()
                .table(DeviceNew::Table, Device::Table)
                .to_owned(),
        ),
        Step::Index(
            Index::create()
                .name("idx_device_active_name")
                .table(Device::Table)
                .col(Device::Name)
                .unique()
                .and_where(Expr::col(Device::RevokedAt).is_null())
                .to_owned(),
        ),
    ])
}
