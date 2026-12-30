use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(crate) struct Migration;

#[derive(DeriveIden)]
enum Statistic {
    Table,
    Name,
    Device,
    Value,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.create_table(statistic_table()).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(Statistic::Table).to_owned())
            .await
    }
}

/// The totals the UI shows, kept across restarts: counters and Unix times, server-wide (an
/// empty `device`) or of one device.
fn statistic_table() -> TableCreateStatement {
    Table::create()
        .table(Statistic::Table)
        .col(ColumnDef::new(Statistic::Name).text().not_null())
        .col(ColumnDef::new(Statistic::Device).text().not_null())
        .col(ColumnDef::new(Statistic::Value).big_integer().not_null())
        .primary_key(Index::create().col(Statistic::Name).col(Statistic::Device))
        .to_owned()
}
