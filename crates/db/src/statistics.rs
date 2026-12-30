//! The totals the UI shows, kept across restarts (`statistic`). The server writes absolute
//! values, so writing the same values again changes nothing.

use sea_orm::sea_query::OnConflict;
use sea_orm::{EntityTrait, QueryOrder, Set};
use speichr_entity::statistic;

use crate::{Database, DbError};

/// A stored total: a counter or a Unix time, server-wide or of one device. The server gives
/// the names their meaning; the database stores them as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statistic {
    pub name: String,
    /// The name of the device, `None` for a server-wide total
    pub device: Option<String>,
    pub value: i64,
}

/// The `device` column of a server-wide total: a primary key column cannot be `NULL`.
const SERVER_WIDE: &str = "";

impl Database {
    /// Every stored total, sorted by name and device.
    pub async fn load_statistics(&self) -> Result<Vec<Statistic>, DbError> {
        let rows = statistic::Entity::find()
            .order_by_asc(statistic::Column::Name)
            .order_by_asc(statistic::Column::Device)
            .all(&self.con)
            .await
            .map_err(|e| DbError::query("load", "the statistics", e))?;
        Ok(rows.into_iter().map(Statistic::from_model).collect())
    }

    /// Writes the totals in one statement, replacing the stored values of the same name and
    /// device; totals that are not named stay as they are.
    /// An empty device name is refused: it marks a server-wide total.
    pub async fn save_statistics(&self, statistics: &[Statistic]) -> Result<(), DbError> {
        if statistics.is_empty() {
            return Ok(());
        }
        if let Some(statistic) = statistics
            .iter()
            .find(|statistic| statistic.device.as_deref() == Some(SERVER_WIDE))
        {
            return Err(DbError::EmptyStatisticDevice {
                name: statistic.name.clone(),
            });
        }
        let rows = statistics.iter().map(|statistic| statistic::ActiveModel {
            name: Set(statistic.name.clone()),
            device: Set(statistic
                .device
                .clone()
                .unwrap_or_else(|| SERVER_WIDE.to_string())),
            value: Set(statistic.value),
        });
        statistic::Entity::insert_many(rows)
            .on_conflict(
                OnConflict::columns([statistic::Column::Name, statistic::Column::Device])
                    .update_column(statistic::Column::Value)
                    .to_owned(),
            )
            .exec_without_returning(&self.con)
            .await
            .map_err(|e| DbError::query("save", "the statistics", e))?;
        Ok(())
    }
}

impl Statistic {
    fn from_model(model: statistic::Model) -> Self {
        Self {
            name: model.name,
            device: (model.device != SERVER_WIDE).then_some(model.device),
            value: model.value,
        }
    }
}
