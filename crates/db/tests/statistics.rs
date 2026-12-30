use speichr_db::{DbError, Statistic};
use speichr_db_testcontainer::db_test;
use speichr_test_db::TestDb;

fn statistic(name: &str, device: Option<&str>, value: i64) -> Statistic {
    Statistic {
        name: name.to_string(),
        device: device.map(str::to_string),
        value,
    }
}

#[db_test]
async fn saved_statistics_replace_the_values_of_the_same_name_and_device(db: &TestDb) {
    db.save_statistics(&[
        statistic("requests", None, 1),
        statistic("requests", Some("laptop"), 2),
        statistic("since", None, 1_800_000_000),
    ])
    .await
    .unwrap();

    db.save_statistics(&[
        statistic("requests", None, 5),
        statistic("requests", Some("desktop"), 3),
    ])
    .await
    .unwrap();

    assert_eq!(
        db.load_statistics().await.unwrap(),
        [
            statistic("requests", None, 5),
            statistic("requests", Some("desktop"), 3),
            statistic("requests", Some("laptop"), 2),
            statistic("since", None, 1_800_000_000),
        ]
    );
}

#[db_test]
async fn a_statistic_with_an_empty_device_name_is_refused_and_nothing_is_saved(db: &TestDb) {
    let error = db
        .save_statistics(&[
            statistic("requests", None, 1),
            statistic("uploads", Some(""), 2),
        ])
        .await
        .unwrap_err();

    assert!(
        matches!(error, DbError::EmptyStatisticDevice { ref name } if name == "uploads"),
        "{error}"
    );
    assert_eq!(db.load_statistics().await.unwrap(), []);
}
