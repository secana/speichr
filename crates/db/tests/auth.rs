use chrono::{DateTime, TimeZone, Utc};
use speichr_db::{AdminChange, DbError, LoginIdentity, NewSession, SessionHash, User, UserName};
use speichr_db_testcontainer::db_test;
use speichr_test_db::TestDb;

fn time(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

const NAME_ATTEMPTS: u32 = 1000;

fn user_name(name: &str) -> UserName {
    name.parse().unwrap()
}

fn identity<'a>(subject: &'a str, name: &'a UserName) -> LoginIdentity<'a> {
    LoginIdentity {
        issuer: "https://auth.example",
        subject,
        name,
        display_name: Some("Ada"),
        email: Some("ada@example.org"),
        partial: false,
    }
}

async fn login(db: &TestDb, subject: &str, name: &str) -> User {
    db.login(&identity(subject, &user_name(name)), time(0), NAME_ATTEMPTS)
        .await
        .unwrap()
}

async fn session_for(db: &TestDb, user: &User, id: &str, expires: i64) -> SessionHash {
    let hash = SessionHash::of(id);
    db.create_session(&NewSession {
        hash: &hash,
        user: user.id,
        created_at: time(0),
        expires_at: time(expires),
        id_token: Some("token"),
        admin_token: None,
    })
    .await
    .unwrap();
    hash
}

#[test]
fn a_session_hash_is_the_sha256_of_the_id_in_lowercase_hex() {
    assert_eq!(
        SessionHash::of("abc").as_str(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[db_test]
async fn a_login_creates_a_user_and_a_second_login_updates_the_profile_but_keeps_name_and_id(
    db: &TestDb,
) {
    let created = login(db, "sub-1", "ada").await;
    assert_eq!(created.name.as_str(), "ada");
    assert_eq!(created.display_name.as_deref(), Some("Ada"));
    assert!(!created.admin);
    assert_eq!(created.created_at, time(0));
    assert_eq!(created.last_login_at, time(0));

    let again = db
        .login(
            &LoginIdentity {
                issuer: "https://auth.example",
                subject: "sub-1",
                name: &user_name("renamed"),
                display_name: Some("Ada L."),
                email: None,
                partial: false,
            },
            time(60),
            NAME_ATTEMPTS,
        )
        .await
        .unwrap();

    assert_eq!(again.id, created.id);
    assert_eq!(again.name.as_str(), "ada");
    assert_eq!(again.display_name.as_deref(), Some("Ada L."));
    assert_eq!(again.email, None);
    assert_eq!(again.created_at, time(0));
    assert_eq!(again.last_login_at, time(60));
    assert_eq!(db.list_users().await.unwrap().len(), 1);
}

#[db_test]
async fn a_new_identity_with_a_taken_name_gets_the_next_free_suffix(db: &TestDb) {
    let names = [
        login(db, "sub-1", "ada").await.name.to_string(),
        login(db, "sub-2", "ada").await.name.to_string(),
        login(db, "sub-3", "ada").await.name.to_string(),
        login(db, "sub-4", "Ada").await.name.to_string(),
    ];

    assert_eq!(names, ["ada", "ada-2", "ada-3", "Ada"]);
}

#[db_test]
async fn a_login_gives_up_when_the_next_names_are_taken(db: &TestDb) {
    let ada = user_name("ada");
    for (subject, limit, ok) in [("sub-1", 2, true), ("sub-2", 2, true), ("sub-3", 2, false)] {
        let result = db.login(&identity(subject, &ada), time(0), limit).await;

        match (ok, result) {
            (true, Ok(_)) => {}
            (false, Err(DbError::NoFreeUserName { name, limit: 2 })) => assert_eq!(name, "ada"),
            (_, other) => panic!("{subject}: {other:?}"),
        }
    }
    assert_eq!(db.list_users().await.unwrap().len(), 2);
}

#[test]
fn a_user_name_has_up_to_200_bytes_and_no_control_characters() {
    let cases = [
        ("a", true),
        ("Ada Lovelace", true),
        ("ada@example.org", true),
        ("ü", true),
        (&"x".repeat(200), true),
        (&"x".repeat(201), false),
        (&"ü".repeat(101), false),
        ("", false),
        ("a\nb", false),
        ("a\u{7}", false),
    ];

    for (input, valid) in cases {
        let parsed = input.parse::<UserName>();

        assert_eq!(parsed.is_ok(), valid, "{input:?}");
        if let Ok(name) = parsed {
            assert_eq!(name.as_str(), input);
        }
    }
    assert!(
        "a\nb"
            .parse::<UserName>()
            .unwrap_err()
            .to_string()
            .contains("a\\nb")
    );
}

#[test]
fn a_sanitized_user_name_drops_control_characters_and_fits() {
    let long = "ü".repeat(150);
    let cases = [
        ("ada", "ada".to_string()),
        ("a\nd\u{7}a", "ada".to_string()),
        (&long, "ü".repeat(100)),
        ("", "user".to_string()),
        ("\u{7}\n", "user".to_string()),
    ];

    for (input, expected) in cases {
        assert_eq!(UserName::sanitized(input).as_str(), expected, "{input:?}");
    }
}

#[test]
fn the_debug_output_of_a_session_hash_hides_it() {
    let hash = SessionHash::of("abc");

    assert!(!format!("{hash:?}").contains(hash.as_str()));
}

#[db_test]
async fn the_admin_flag_is_set_by_user_name(db: &TestDb) {
    login(db, "sub-1", "ada").await;
    assert_eq!(db.person_admin_count().await.unwrap(), 0);

    assert_eq!(
        db.set_admin(&user_name("ada"), true).await.unwrap(),
        AdminChange::Changed
    );
    assert_eq!(
        db.set_admin(&user_name("ada"), true).await.unwrap(),
        AdminChange::Unchanged
    );
    assert_eq!(db.person_admin_count().await.unwrap(), 1);
    db.add_service_user(&user_name("ci"), time(1))
        .await
        .unwrap();
    assert_eq!(
        db.person_admin_count().await.unwrap(),
        1,
        "a service user is no person"
    );
    assert!(db.list_users().await.unwrap()[0].admin);
    // A login keeps the flag
    assert!(login(db, "sub-1", "ada").await.admin);

    assert_eq!(
        db.set_admin(&user_name("ada"), false).await.unwrap(),
        AdminChange::Changed
    );
    assert_eq!(db.person_admin_count().await.unwrap(), 0);

    let error = db.set_admin(&user_name("nobody"), true).await.unwrap_err();
    assert!(matches!(&error, DbError::UnknownUser { name } if name == "nobody"));
    assert!(error.to_string().contains("nobody"));
}

#[db_test]
async fn users_are_listed_sorted_by_name(db: &TestDb) {
    login(db, "sub-1", "carol").await;
    login(db, "sub-2", "alice").await;
    login(db, "sub-3", "bob").await;

    let names: Vec<_> = db
        .list_users()
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.name.to_string())
        .collect();

    assert_eq!(names, ["alice", "bob", "carol"]);
}

#[db_test]
async fn a_session_is_found_until_it_expires(db: &TestDb) {
    let user = login(db, "sub-1", "ada").await;
    let hash = session_for(db, &user, "id-1", 100).await;

    let found = db.session(&hash, time(99)).await.unwrap().unwrap();
    assert_eq!(found.user, user);
    assert_eq!(found.expires_at, time(100));
    assert_eq!(found.id_token.as_deref(), Some("token"));

    assert!(db.session(&hash, time(100)).await.unwrap().is_none());
    assert!(db.session(&hash, time(101)).await.unwrap().is_none());
    assert!(
        db.session(&SessionHash::of("other"), time(0))
            .await
            .unwrap()
            .is_none()
    );
}

#[db_test]
async fn a_deleted_session_is_gone_and_deleting_a_missing_one_is_fine(db: &TestDb) {
    let user = login(db, "sub-1", "ada").await;
    let hash = session_for(db, &user, "id-1", 100).await;

    db.delete_session(&hash).await.unwrap();
    db.delete_session(&hash).await.unwrap();

    assert!(db.session(&hash, time(0)).await.unwrap().is_none());
}

#[db_test]
async fn expired_sessions_are_deleted_and_counted_and_live_ones_stay(db: &TestDb) {
    let user = login(db, "sub-1", "ada").await;
    let old = session_for(db, &user, "old", 50).await;
    let edge = session_for(db, &user, "edge", 100).await;
    let live = session_for(db, &user, "live", 101).await;

    assert_eq!(db.delete_expired_sessions(time(100)).await.unwrap(), 2);

    assert!(db.session(&old, time(0)).await.unwrap().is_none());
    assert!(db.session(&edge, time(0)).await.unwrap().is_none());
    assert!(db.session(&live, time(0)).await.unwrap().is_some());
}

#[db_test]
async fn the_sessions_of_one_user_are_deleted_and_those_of_others_stay(db: &TestDb) {
    let ada = login(db, "sub-1", "ada").await;
    let bob = login(db, "sub-2", "bob").await;
    let first = session_for(db, &ada, "a1", 100).await;
    let second = session_for(db, &ada, "a2", 100).await;
    let other = session_for(db, &bob, "b1", 100).await;

    assert_eq!(db.delete_sessions_of(ada.id).await.unwrap(), 2);

    assert!(db.session(&first, time(0)).await.unwrap().is_none());
    assert!(db.session(&second, time(0)).await.unwrap().is_none());
    assert!(db.session(&other, time(0)).await.unwrap().is_some());
}
