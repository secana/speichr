use chrono::{DateTime, TimeZone, Utc};
use speichr_db::{
    Database, DbError, DeviceId, DeviceName, NewDeviceTokens, NewToken, TokenHash, TokenId,
    TokenLabel, TokenScope,
};
use speichr_db_testcontainer::db_test;
use speichr_test_db::TestDb;

fn time(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

fn name(name: &str) -> DeviceName {
    name.parse().unwrap()
}

fn token_hash(n: u8) -> TokenHash {
    TokenHash::from_bytes([n; 32])
}

fn tokens(write: u8) -> NewDeviceTokens {
    NewDeviceTokens {
        read: token_hash(write + 100),
        write: Some(token_hash(write)),
    }
}

async fn device_of(db: &Database, token: u8) -> Option<DeviceId> {
    db.find_device_by_token(&token_hash(token))
        .await
        .unwrap()
        .map(|owner| owner.device)
}

async fn add_read_token(db: &Database, device: DeviceId, n: u8, label: Option<&str>) -> TokenId {
    db.add_token_to_active_device(&NewToken {
        device,
        scope: TokenScope::Read,
        label,
        token_hash: &token_hash(n),
        created_at: time(1),
    })
    .await
    .unwrap()
}

#[test]
fn a_device_name_is_one_to_64_characters_of_letters_digits_dot_underscore_and_hyphen() {
    let too_long = "a".repeat(65);
    let longest = "a".repeat(64);
    let valid = ["a", "laptop-1", "build.host_2", "A-Z.0_9", longest.as_str()];
    let invalid = [
        ("empty", ""),
        ("too long", too_long.as_str()),
        ("a space", "my laptop"),
        ("a slash", "a/b"),
        ("a non-ASCII letter", "h\u{e4}user"),
        ("a line break", "a\nb"),
        ("a colon", "a:b"),
    ];

    for input in valid {
        assert_eq!(input.parse::<DeviceName>().unwrap().as_str(), input);
    }
    for (row, input) in invalid {
        let error = input.parse::<DeviceName>().expect_err(row);
        assert!(
            error.to_string().contains(&format!("`{input}`")),
            "{row}: {error}"
        );
    }
}

#[db_test]
async fn a_second_active_device_with_the_same_name_is_refused(db: &TestDb) {
    db.add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap();

    let error = db
        .add_device(&name("laptop"), &tokens(2), time(1))
        .await
        .unwrap_err();

    assert!(
        matches!(&error, DbError::DeviceExists { name, .. } if name == "laptop"),
        "{error:?}"
    );
    assert!(error.to_string().contains("laptop"), "{error}");
    assert!(
        !error.to_string().contains("rotate"),
        "no CLI hint: {error}"
    );
    assert_eq!(db.list_devices().await.unwrap().len(), 1);
    assert_eq!(device_of(db, 2).await, None);
}

#[db_test]
async fn a_revoked_device_is_no_longer_found_and_stays_listed(db: &TestDb) {
    let laptop = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    db.add_device(&name("server"), &tokens(2), time(0))
        .await
        .unwrap();

    db.revoke_device_by_id(laptop, time(10)).await.unwrap();

    assert_eq!(device_of(db, 1).await, None);
    assert!(device_of(db, 2).await.is_some());
    let listed = db.list_devices().await.unwrap();
    assert_eq!(listed[0].name, name("laptop"));
    assert_eq!(listed[0].revoked_at, Some(time(10)));
    assert_eq!(listed[1].revoked_at, None);
}

#[db_test]
async fn a_name_can_be_added_again_after_its_device_is_revoked(db: &TestDb) {
    let old = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    db.revoke_device_by_id(old, time(10)).await.unwrap();

    let new = db
        .add_device(&name("laptop"), &tokens(2), time(20))
        .await
        .unwrap()
        .device;

    assert_ne!(old, new);
    let listed = db.list_devices().await.unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|d| (d.id, d.created_at))
            .collect::<Vec<_>>(),
        [(old, time(0)), (new, time(20))],
        "sorted by name, then created"
    );
    assert_eq!(listed[0].revoked_at, Some(time(10)));
    assert_eq!(listed[1].revoked_at, None);
    assert_eq!(device_of(db, 1).await, None);
    assert_eq!(device_of(db, 2).await.unwrap(), new);
}

#[db_test]
async fn the_list_is_sorted_by_name(db: &TestDb) {
    db.add_device(&name("zebra"), &tokens(1), time(0))
        .await
        .unwrap();
    db.add_device(&name("alpha"), &tokens(2), time(5))
        .await
        .unwrap();

    let listed = db.list_devices().await.unwrap();
    let names: Vec<&str> = listed.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["alpha", "zebra"]);
}

#[db_test]
async fn a_new_device_gets_a_read_token_first_and_a_write_token_only_when_given(db: &TestDb) {
    let rows = [("without", None), ("with", Some(token_hash(3)))];

    for (n, (row, write)) in (1..).zip(rows) {
        let added = db
            .add_device(
                &name(row),
                &NewDeviceTokens {
                    read: token_hash(n),
                    write: write.clone(),
                },
                time(0),
            )
            .await
            .unwrap();

        let ids: Vec<_> = db
            .tokens_of(added.device)
            .await
            .unwrap()
            .iter()
            .map(|token| token.id)
            .collect();
        let expected: Vec<_> = [Some(added.read), added.write]
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(ids, expected, "{row}");
        assert_eq!(added.write.is_some(), write.is_some(), "{row}");
    }
}

#[db_test]
async fn a_token_is_found_with_its_scope_and_owner(db: &TestDb) {
    let id = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    let read = add_read_token(db, id, 2, Some("netrc")).await;

    let write_owner = db
        .find_device_by_token(&token_hash(1))
        .await
        .unwrap()
        .unwrap();
    let read_owner = db
        .find_device_by_token(&token_hash(2))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(write_owner.scope, TokenScope::Write);
    assert_eq!(write_owner.device, id);
    assert_eq!(write_owner.name, name("laptop"));
    assert_eq!(read_owner.scope, TokenScope::Read);
    assert_eq!(read_owner.token, read);
    assert_eq!(read_owner.device, id);
    assert_ne!(write_owner.token, read_owner.token);
    assert_eq!(device_of(db, 9).await, None, "unknown hash");
}

#[db_test]
async fn a_revoked_token_or_the_token_of_a_revoked_device_is_not_found(db: &TestDb) {
    let kept = db
        .add_device(&name("kept"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    let revoked_token = add_read_token(db, kept, 2, None).await;
    let gone = db
        .add_device(&name("gone"), &tokens(3), time(0))
        .await
        .unwrap()
        .device;
    add_read_token(db, gone, 4, None).await;

    db.revoke_token(revoked_token, time(10)).await.unwrap();
    db.revoke_device_by_id(gone, time(10)).await.unwrap();

    assert!(
        device_of(db, 1).await.is_some(),
        "token of an active device"
    );
    assert_eq!(device_of(db, 2).await, None, "revoked token");
    assert_eq!(
        device_of(db, 3).await,
        None,
        "write token of a revoked device"
    );
    assert_eq!(
        device_of(db, 4).await,
        None,
        "read token of a revoked device"
    );
}

#[db_test]
async fn tokens_are_added_listed_and_revoked_without_showing_the_hash(db: &TestDb) {
    let id = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    let read = add_read_token(db, id, 2, Some("netrc")).await;

    db.revoke_token(read, time(20)).await.unwrap();

    let tokens = db.tokens_of(id).await.unwrap();
    assert_eq!(tokens.len(), 3);
    assert_eq!(tokens[1].scope, TokenScope::Write);
    assert_eq!(tokens[1].label, None);
    assert_eq!(
        (tokens[1].created_at, tokens[1].revoked_at),
        (time(0), None)
    );
    assert_eq!(tokens[2].id, read);
    assert_eq!(tokens[2].scope, TokenScope::Read);
    assert_eq!(tokens[2].label.as_deref(), Some("netrc"));
    assert_eq!(tokens[2].revoked_at, Some(time(20)));
}

#[db_test]
async fn revoking_needs_an_active_token(db: &TestDb) {
    let id = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    let token = db.tokens_of(id).await.unwrap()[1].id;
    db.revoke_token(token, time(10)).await.unwrap();

    let error = db.revoke_token(token, time(20)).await.unwrap_err();

    assert!(matches!(&error, DbError::TokenRevoked { .. }), "{error:?}");
    assert!(error.to_string().contains(&token.to_string()), "{error}");
    assert_eq!(
        db.tokens_of(id).await.unwrap()[1].revoked_at,
        Some(time(10))
    );
}

#[db_test]
async fn the_last_use_of_a_device_is_the_latest_use_of_its_tokens(db: &TestDb) {
    let id = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    let read = add_read_token(db, id, 2, None).await;
    let write = db.tokens_of(id).await.unwrap()[1].id;
    assert_eq!(db.list_devices().await.unwrap()[0].last_used_at, None);

    db.touch_token(write, time(30)).await.unwrap();
    db.touch_token(read, time(20)).await.unwrap();

    assert_eq!(
        db.list_devices().await.unwrap()[0].last_used_at,
        Some(time(30))
    );
    let tokens = db.tokens_of(id).await.unwrap();
    assert_eq!(tokens[1].last_used_at, Some(time(30)));
    assert_eq!(tokens[2].last_used_at, Some(time(20)));
}

#[test]
fn a_token_label_is_one_to_64_characters_without_control_characters() {
    let longest = "\u{e4}".repeat(64);
    let too_long = "a".repeat(65);
    for input in ["a", "ci runner (arm)", "h\u{e4}user", longest.as_str()] {
        assert_eq!(input.parse::<TokenLabel>().unwrap().as_str(), input);
    }
    for (row, input) in [
        ("empty", ""),
        ("too long", too_long.as_str()),
        ("a line break", "a\nb"),
        ("a tab", "a\tb"),
        ("a NUL", "a\0b"),
    ] {
        assert!(input.parse::<TokenLabel>().is_err(), "{row}");
    }
}

#[db_test]
async fn a_device_is_read_by_id_with_the_last_use_of_its_tokens(db: &TestDb) {
    let id = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    let write = db.tokens_of(id).await.unwrap()[1].id;
    db.touch_token(write, time(30)).await.unwrap();

    let device = db.device(id).await.unwrap().unwrap();

    assert_eq!(device.id, id);
    assert_eq!(device.name, name("laptop"));
    assert_eq!(device.last_used_at, Some(time(30)));
    assert_eq!(
        db.device(DeviceId::from_raw(id.raw() + 1)).await.unwrap(),
        None
    );
}

#[db_test]
async fn revoking_a_device_by_id_revokes_its_tokens_and_needs_an_active_device(db: &TestDb) {
    let id = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    add_read_token(db, id, 2, None).await;
    let other = db
        .add_device(&name("server"), &tokens(3), time(0))
        .await
        .unwrap()
        .device;

    db.revoke_device_by_id(id, time(10)).await.unwrap();

    assert_eq!(device_of(db, 1).await, None);
    assert_eq!(device_of(db, 2).await, None);
    assert_eq!(device_of(db, 3).await, Some(other));
    let tokens = db.tokens_of(id).await.unwrap();
    assert!(tokens.iter().all(|t| t.revoked_at == Some(time(10))));
    assert_eq!(
        db.device(id).await.unwrap().unwrap().revoked_at,
        Some(time(10))
    );
    let unknown = DeviceId::from_raw(other.raw() + 1);
    for (row, device) in [("revoked", id), ("unknown", unknown)] {
        let error = db.revoke_device_by_id(device, time(20)).await.unwrap_err();
        let expected = if row == "revoked" {
            matches!(error, DbError::DeviceRevoked { id: found } if found == device)
        } else {
            matches!(error, DbError::UnknownDevice { id: found } if found == device)
        };
        assert!(expected, "{row}: {error:?}");
    }
    assert_eq!(
        db.device(id).await.unwrap().unwrap().revoked_at,
        Some(time(10))
    );
}

#[db_test]
async fn a_token_is_added_to_an_active_device_only(db: &TestDb) {
    let id = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    let gone = db
        .add_device(&name("gone"), &tokens(2), time(0))
        .await
        .unwrap()
        .device;
    db.revoke_device_by_id(gone, time(5)).await.unwrap();
    let add = |device, n: u8| {
        let hash = token_hash(n);
        async move {
            db.add_token_to_active_device(&NewToken {
                device,
                scope: TokenScope::Read,
                label: Some("netrc"),
                token_hash: &hash,
                created_at: time(10),
            })
            .await
        }
    };

    let added = add(id, 3).await.unwrap();

    let owner = db
        .find_device_by_token(&token_hash(3))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (owner.token, owner.device, owner.scope),
        (added, id, TokenScope::Read)
    );
    let tokens = db.tokens_of(id).await.unwrap();
    assert_eq!(tokens[2].label.as_deref(), Some("netrc"));
    assert_eq!(tokens[2].created_at, time(10));
    let revoked = add(gone, 4).await.unwrap_err();
    assert!(
        matches!(revoked, DbError::DeviceRevoked { .. }),
        "{revoked:?}"
    );
    let unknown = add(DeviceId::from_raw(gone.raw() + 1), 5)
        .await
        .unwrap_err();
    assert!(
        matches!(unknown, DbError::UnknownDevice { .. }),
        "{unknown:?}"
    );
    assert_eq!(device_of(db, 4).await, None);
    assert_eq!(device_of(db, 5).await, None);
}

#[db_test]
async fn rotating_a_token_replaces_it_by_one_with_the_same_scope_and_label(db: &TestDb) {
    let id = db
        .add_device(&name("laptop"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    let read = add_read_token(db, id, 2, Some("netrc")).await;

    let new = db
        .rotate_token(read, &token_hash(3), time(10))
        .await
        .unwrap();

    assert_eq!(device_of(db, 2).await, None, "the old token");
    let owner = db
        .find_device_by_token(&token_hash(3))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (owner.token, owner.device, owner.scope),
        (new.id, id, TokenScope::Read)
    );
    assert_eq!(new.label.as_deref(), Some("netrc"));
    assert_eq!(new.scope, TokenScope::Read);
    assert!(device_of(db, 1).await.is_some(), "other tokens stay");
    let tokens = db.tokens_of(id).await.unwrap();
    assert_eq!(tokens[2].revoked_at, Some(time(10)));
    assert_eq!(tokens[3].label.as_deref(), Some("netrc"));
    assert_eq!(tokens[3].created_at, time(10));
}

#[db_test]
async fn rotating_a_token_needs_an_active_token_of_an_active_device(db: &TestDb) {
    let kept = db
        .add_device(&name("kept"), &tokens(1), time(0))
        .await
        .unwrap()
        .device;
    let revoked_token = add_read_token(db, kept, 2, None).await;
    db.revoke_token(revoked_token, time(5)).await.unwrap();
    let gone = db
        .add_device(&name("gone"), &tokens(3), time(0))
        .await
        .unwrap()
        .device;
    let of_gone = db.tokens_of(gone).await.unwrap()[1].id;
    db.revoke_device_by_id(gone, time(5)).await.unwrap();

    let unknown = db
        .rotate_token(
            TokenId::from_raw(of_gone.raw() + 100),
            &token_hash(4),
            time(10),
        )
        .await
        .unwrap_err();
    let revoked = db
        .rotate_token(revoked_token, &token_hash(5), time(10))
        .await
        .unwrap_err();
    let of_revoked_device = db
        .rotate_token(of_gone, &token_hash(6), time(10))
        .await
        .unwrap_err();

    assert!(
        matches!(unknown, DbError::UnknownToken { .. }),
        "{unknown:?}"
    );
    assert!(
        matches!(revoked, DbError::TokenRevoked { .. }),
        "{revoked:?}"
    );
    assert!(
        matches!(of_revoked_device, DbError::TokenRevoked { .. }),
        "a device revokes its tokens: {of_revoked_device:?}"
    );
    for hash in [4, 5, 6] {
        assert_eq!(device_of(db, hash).await, None);
    }
    assert_eq!(db.tokens_of(kept).await.unwrap().len(), 3);
}
