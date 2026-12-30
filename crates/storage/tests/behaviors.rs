//! The behaviors of `Storage`, run on every backend: in memory, on the local disk and in S3
//! (rustfs in a container, needs Docker).

use std::num::NonZeroUsize;
use std::ops::Range;
use std::time::Duration;

use bytes::Bytes;
use futures::TryStreamExt;
use speichr_rustfs_testcontainer::RustFsContainer;
use speichr_settings::S3;
use speichr_storage::{ByteRange, ObjectKey, PartSize, Storage, StorageError};

/// S3 does not take parts below 5 MiB (the last part excepted).
const S3_PART_SIZE: usize = 5 * 1024 * 1024;
const SMALL_PART_SIZE: usize = 16;

fn object_key(name: &str) -> ObjectKey {
    ObjectKey::new(name).expect("the test keys are valid")
}

fn part_size(bytes: usize) -> PartSize {
    PartSize::new(NonZeroUsize::new(bytes).expect("the test part sizes are not zero"))
}

/// One full part and a few bytes more, so every upload has at least two parts.
fn data_for(part_size: usize) -> Vec<u8> {
    (0..part_size + 5).map(|i| (i % 251) as u8).collect()
}

async fn put(storage: &Storage, key: &ObjectKey, data: &[u8]) -> u64 {
    let mut writer = storage.put(key).await.expect("start the upload");
    for chunk in data.chunks(chunk_size(data)) {
        writer
            .write(Bytes::copy_from_slice(chunk))
            .await
            .expect("write a chunk");
    }
    writer.complete().await.expect("complete the upload")
}

/// Chunks that do not line up with the parts.
fn chunk_size(data: &[u8]) -> usize {
    (data.len() / 3).max(1)
}

/// The total size, the served range and the bytes.
async fn read(
    storage: &Storage,
    key: &ObjectKey,
    range: Option<ByteRange>,
) -> (u64, Range<u64>, Vec<u8>) {
    let object = storage.get(key, range).await.expect("get the object");
    let chunks: Vec<Bytes> = object.stream.try_collect().await.expect("read the stream");
    (object.size, object.range, chunks.concat())
}

async fn run_all(storage: &Storage, part_size: usize) {
    let data = data_for(part_size);
    a_stream_of_several_parts_round_trips(storage, &data).await;
    an_empty_object_can_be_written(storage).await;
    range_reads_return_the_range_and_the_total_size(storage, &data).await;
    a_range_must_start_inside_the_object(storage, &data).await;
    a_range_of_an_empty_object_is_not_satisfiable(storage).await;
    a_prefix_of_a_key_is_no_object(storage, &data).await;
    nothing_is_visible_before_complete(storage, &data).await;
    an_aborted_or_dropped_writer_leaves_no_object(storage, &data).await;
    a_missing_object_is_none_for_head_and_not_found_for_get(storage).await;
    a_reachable_storage_passes_the_check_of_an_empty_prefix(storage).await;
    delete_removes_the_object_and_accepts_a_missing_one(storage, &data).await;
    list_returns_the_keys_below_the_prefix_with_their_sizes(storage, &data).await;
}

async fn a_stream_of_several_parts_round_trips(storage: &Storage, data: &[u8]) {
    let key = object_key("round-trip/object");

    let written = put(storage, &key, data).await;

    assert_eq!(written, data.len() as u64);
    assert_eq!(
        storage.head(&key).await.unwrap().map(|meta| meta.size),
        Some(data.len() as u64)
    );
    assert_eq!(
        read(storage, &key, None).await,
        (data.len() as u64, 0..data.len() as u64, data.to_vec())
    );
}

async fn an_empty_object_can_be_written(storage: &Storage) {
    let key = object_key("empty/object");

    let written = put(storage, &key, &[]).await;

    assert_eq!(written, 0);
    assert_eq!(read(storage, &key, None).await, (0, 0..0, Vec::new()));
}

async fn range_reads_return_the_range_and_the_total_size(storage: &Storage, data: &[u8]) {
    let key = object_key("ranges/object");
    put(storage, &key, data).await;
    let len = data.len() as u64;
    let rows: [(&str, ByteRange, Range<usize>); 4] = [
        ("bounded", (3..10).into(), 3..10),
        ("open end", (5..).into(), 5..data.len()),
        (
            "end beyond the object",
            (len - 2..len + 100).into(),
            data.len() - 2..data.len(),
        ),
        (
            "across the first part",
            (2..len - 1).into(),
            2..data.len() - 1,
        ),
    ];

    for (name, range, expected) in rows {
        let (size, served, bytes) = read(storage, &key, Some(range)).await;

        assert_eq!(size, len, "{name}: total size");
        assert_eq!(
            served,
            expected.start as u64..expected.end as u64,
            "{name}: range"
        );
        assert_eq!(bytes, data[expected], "{name}: bytes");
    }
}

async fn a_range_must_start_inside_the_object(storage: &Storage, data: &[u8]) {
    let key = object_key("ranges/short");
    put(storage, &key, data).await;
    let len = data.len() as u64;

    let beyond = storage.get(&key, Some((len..).into())).await;
    let empty = storage.get(&key, Some((4..4).into())).await;

    assert!(
        matches!(beyond, Err(StorageError::RangeNotSatisfiable { start, size, .. }) if start == len && size == len),
        "beyond the end"
    );
    assert!(
        matches!(empty, Err(StorageError::EmptyRange { .. })),
        "empty"
    );
}

/// An empty object has no byte to serve: every range of it starts beyond its end. Reading it
/// without a range stays an empty answer, which `an_empty_object_can_be_written` covers.
async fn a_range_of_an_empty_object_is_not_satisfiable(storage: &Storage) {
    let key = object_key("empty-range/object");
    put(storage, &key, &[]).await;
    let rows: [(&str, ByteRange, u64); 2] = [
        ("open end", (5..).into(), 5),
        ("bounded", (0..10).into(), 0),
    ];

    for (name, range, expected_start) in rows {
        let result = storage.get(&key, Some(range)).await;

        assert!(
            matches!(result, Err(StorageError::RangeNotSatisfiable { start, size, .. })
                if start == expected_start && size == 0),
            "{name}: {:?}",
            result.map(|object| object.range)
        );
    }
}

/// The prefix of a key names no object, although the local disk has a directory there.
async fn a_prefix_of_a_key_is_no_object(storage: &Storage, data: &[u8]) {
    let prefix = object_key("prefix/below");
    put(storage, &object_key("prefix/below/object"), data).await;

    let result = storage.get(&prefix, None).await;

    assert!(
        matches!(&result, Err(StorageError::NotFound { key }) if *key == prefix),
        "{:?}",
        result.map(|object| object.range)
    );
}

async fn nothing_is_visible_before_complete(storage: &Storage, data: &[u8]) {
    let key = object_key("pending/object");
    let mut writer = storage.put(&key).await.unwrap();
    writer.write(Bytes::copy_from_slice(data)).await.unwrap();

    assert_eq!(storage.head(&key).await.unwrap(), None, "head");
    assert!(
        matches!(
            storage.get(&key, None).await,
            Err(StorageError::NotFound { .. })
        ),
        "get"
    );
    let listed: Vec<_> = storage
        .list(Some(&object_key("pending")))
        .try_collect()
        .await
        .unwrap();
    assert!(listed.is_empty(), "list");

    writer.complete().await.unwrap();
    assert!(
        storage.head(&key).await.unwrap().is_some(),
        "after complete"
    );
}

/// A dropped writer is aborted on the runtime without waiting: what is guaranteed on every
/// backend is that the object never becomes visible.
async fn an_aborted_or_dropped_writer_leaves_no_object(storage: &Storage, data: &[u8]) {
    let aborted = object_key("discarded/aborted");
    let dropped = object_key("discarded/dropped");
    let mut writer = storage.put(&aborted).await.unwrap();
    writer.write(Bytes::copy_from_slice(data)).await.unwrap();
    writer.abort().await.unwrap();
    let mut writer = storage.put(&dropped).await.unwrap();
    writer.write(Bytes::copy_from_slice(data)).await.unwrap();
    drop(writer);

    assert_eq!(storage.head(&aborted).await.unwrap(), None, "aborted");
    assert_eq!(storage.head(&dropped).await.unwrap(), None, "dropped");
    let listed: Vec<_> = storage
        .list(Some(&object_key("discarded")))
        .try_collect()
        .await
        .unwrap();
    assert!(listed.is_empty(), "list");
}

async fn a_missing_object_is_none_for_head_and_not_found_for_get(storage: &Storage) {
    let key = object_key("missing/object");

    assert_eq!(storage.head(&key).await.unwrap(), None);
    assert!(matches!(
        storage.get(&key, None).await,
        Err(StorageError::NotFound { key: missing }) if missing == key
    ));
}

async fn a_reachable_storage_passes_the_check_of_an_empty_prefix(storage: &Storage) {
    storage.check(&object_key("health-probe")).await.unwrap();
}

async fn delete_removes_the_object_and_accepts_a_missing_one(storage: &Storage, data: &[u8]) {
    let key = object_key("deleted/object");
    put(storage, &key, data).await;

    storage.delete(&key).await.unwrap();
    let again = storage.delete(&key).await;

    assert_eq!(storage.head(&key).await.unwrap(), None);
    assert!(again.is_ok(), "deleting a missing object");
}

async fn list_returns_the_keys_below_the_prefix_with_their_sizes(storage: &Storage, data: &[u8]) {
    for (name, len) in [
        ("listing/a/one", 1),
        ("listing/a/two", 2),
        ("listing/b/three", 3),
        ("listing-other/four", 4),
    ] {
        put(storage, &object_key(name), &data[..len]).await;
    }
    let sorted = |mut entries: Vec<(String, u64)>| {
        entries.sort();
        entries
    };
    let list = |prefix: &str| {
        let prefix = object_key(prefix);
        async move {
            let entries: Vec<_> = storage.list(Some(&prefix)).try_collect().await.unwrap();
            sorted(
                entries
                    .into_iter()
                    .map(|entry| (entry.key.to_string(), entry.size))
                    .collect(),
            )
        }
    };

    assert_eq!(
        list("listing/a").await,
        [
            ("listing/a/one".to_owned(), 1),
            ("listing/a/two".to_owned(), 2)
        ]
    );
    assert_eq!(
        list("listing").await,
        [
            ("listing/a/one".to_owned(), 1),
            ("listing/a/two".to_owned(), 2),
            ("listing/b/three".to_owned(), 3),
        ]
    );
    assert!(list("listing/none").await.is_empty());
    let everything: Vec<_> = storage.list(None).try_collect().await.unwrap();
    assert!(
        everything
            .iter()
            .any(|entry| entry.key.as_str() == "listing-other/four" && entry.size == 4),
        "without a prefix"
    );
}

#[tokio::test]
async fn behaviors_hold_in_memory() {
    run_all(
        &Storage::in_memory(part_size(SMALL_PART_SIZE)),
        SMALL_PART_SIZE,
    )
    .await;
}

#[tokio::test]
async fn behaviors_hold_on_the_local_disk() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::local(&dir.path().join("storage"), part_size(SMALL_PART_SIZE)).unwrap();

    run_all(&storage, SMALL_PART_SIZE).await;
}

#[tokio::test]
async fn behaviors_hold_in_s3() {
    let rustfs = RustFsContainer::start().await.unwrap();
    let settings: S3 = toml::from_str(&rustfs.s3_toml()).unwrap();
    let storage = Storage::s3(&settings, part_size(S3_PART_SIZE)).unwrap();

    run_all(&storage, S3_PART_SIZE).await;
}

/// Only the local disk can lose bytes under a reader: the stream must end with an error that
/// names the object, never wait for bytes that will not come.
#[tokio::test]
async fn an_object_that_shrinks_while_it_is_read_fails_and_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("storage");
    let storage = Storage::local(&root, part_size(1024 * 1024)).unwrap();
    let key = object_key("shrinking/object");
    put(&storage, &key, &vec![7u8; 2 * 1024 * 1024]).await;
    let object = storage.get(&key, None).await.unwrap();

    std::fs::write(root.join("shrinking/object"), b"short").unwrap();
    let read = tokio::time::timeout(
        Duration::from_secs(10),
        object.stream.try_collect::<Vec<Bytes>>(),
    )
    .await
    .expect("the stream ends instead of waiting for bytes that will not come");

    let error = read.unwrap_err();
    assert!(
        matches!(error, StorageError::Io { .. }) && error.to_string().contains("shrinking/object"),
        "{error}"
    );
}

#[tokio::test]
async fn a_file_that_is_not_an_object_key_makes_list_fail_and_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::local(dir.path(), part_size(SMALL_PART_SIZE)).unwrap();
    std::fs::write(dir.path().join("a b"), b"x").unwrap();

    let result: Result<Vec<_>, _> = storage.list(None).try_collect().await;

    let error = result.unwrap_err();
    assert!(
        matches!(error, StorageError::ForeignName { .. }) && error.to_string().contains("a b"),
        "{error}"
    );
}
