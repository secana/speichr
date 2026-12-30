//! `init_storage` picks the backend from the settings.

use std::num::NonZeroUsize;

use bytes::Bytes;
use speichr_rustfs_testcontainer::RustFsContainer;
use speichr_settings::{S3, Settings};
use speichr_storage::{ObjectKey, PartSize, Storage, StorageError, init_storage};

async fn store_one_byte(storage: &Storage, key: &ObjectKey) {
    let mut writer = storage.put(key).await.unwrap();
    writer.write(Bytes::from_static(b"x")).await.unwrap();
    writer.complete().await.unwrap();
}

#[tokio::test]
async fn the_local_disk_below_the_data_dir_is_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let settings: Settings = toml::from_str(&format!(
        "[local]\ndata_dir = {:?}",
        dir.path().to_str().unwrap()
    ))
    .unwrap();
    let key = ObjectKey::new("nar/one").unwrap();

    let storage = init_storage(&settings).unwrap();
    store_one_byte(&storage, &key).await;

    assert_eq!(
        std::fs::read(dir.path().join("storage/nar/one")).unwrap(),
        b"x"
    );
}

#[tokio::test]
async fn s3_is_used_when_enabled() {
    let rustfs = RustFsContainer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let settings: Settings = toml::from_str(&format!(
        "[local]\ndata_dir = {:?}\n\n[s3]\n{}",
        dir.path().to_str().unwrap(),
        rustfs.s3_toml()
    ))
    .unwrap();
    let key = ObjectKey::new("nar/one").unwrap();

    let storage = init_storage(&settings).unwrap();
    store_one_byte(&storage, &key).await;

    assert!(storage.head(&key).await.unwrap().is_some());
    assert!(!dir.path().join("storage").exists());
}

#[test]
fn s3_without_credentials_fails_at_startup() {
    let settings: Settings = toml::from_str("[s3]\nenabled = true\naccess_key = \"id\"").unwrap();

    let error = init_storage(&settings).unwrap_err();

    assert!(
        matches!(&error, StorageError::Setup { .. }) && error.to_string().contains("s3.secret_key"),
        "{error}"
    );
}

#[test]
fn s3_rejects_parts_below_its_minimum() {
    let settings: S3 = toml::from_str("access_key = \"id\"\nsecret_key = \"secret\"").unwrap();

    let error =
        Storage::s3(&settings, PartSize::new(NonZeroUsize::new(1024).unwrap())).unwrap_err();

    assert!(
        matches!(&error, StorageError::Setup { .. }) && error.to_string().contains("1024"),
        "{error}"
    );
}
