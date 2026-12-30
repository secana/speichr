pub use sea_orm_migration::prelude::*;

mod m20261129_000001_store_paths;
mod m20261130_000001_upstream;
mod m20261130_000002_devices;
mod m20261201_000001_uploads;
mod m20261202_000001_statistics;
mod m20261203_000001_auth;
mod m20261203_000002_device_tokens;
mod m20261203_000003_admin_tokens;
mod m20261218_000001_push_uploads;
mod m20261230_000001_token_sessions;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261129_000001_store_paths::Migration),
            Box::new(m20261130_000001_upstream::Migration),
            Box::new(m20261130_000002_devices::Migration),
            Box::new(m20261201_000001_uploads::Migration),
            Box::new(m20261202_000001_statistics::Migration),
            Box::new(m20261203_000001_auth::Migration),
            Box::new(m20261203_000002_device_tokens::Migration),
            Box::new(m20261203_000003_admin_tokens::Migration),
            Box::new(m20261218_000001_push_uploads::Migration),
            Box::new(m20261230_000001_token_sessions::Migration),
        ]
    }
}
