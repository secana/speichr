use chrono::{DateTime, TimeZone, Utc};
use speichr_db::{
    AdminTokenId, DbError, LoginIdentity, NewAdminToken, TokenHash, TokenLabel, User, UserName,
};
use speichr_db_testcontainer::db_test;
use speichr_test_db::TestDb;

fn time(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

fn user_name(name: &str) -> UserName {
    name.parse().unwrap()
}

fn hash(n: u8) -> TokenHash {
    TokenHash::from_bytes([n; 32])
}

async fn person(db: &TestDb, name: &str, admin: bool) -> User {
    let name = user_name(name);
    let user = db
        .login(
            &LoginIdentity {
                issuer: "https://auth.example",
                subject: name.as_str(),
                name: &name,
                display_name: None,
                email: None,
                partial: false,
            },
            time(0),
            1000,
        )
        .await
        .unwrap();
    if admin {
        db.set_admin(&name, true).await.unwrap();
    }
    user
}

async fn add(db: &TestDb, user: &User, n: u8, label: Option<&str>) -> AdminTokenId {
    let label: Option<TokenLabel> = label.map(|label| label.parse().unwrap());
    db.add_admin_token(&NewAdminToken {
        user: user.id,
        label: label.as_ref(),
        token_hash: &hash(n),
        created_at: time(i64::from(n)),
    })
    .await
    .unwrap()
}

#[db_test]
async fn a_token_is_found_with_its_owner_while_the_owner_is_admin(db: &TestDb) {
    let ada = person(db, "ada", true).await;
    let id = add(db, &ada, 1, None).await;

    let owner = db.find_admin_by_token(&hash(1)).await.unwrap().unwrap();

    assert_eq!(owner.token, id);
    assert_eq!(owner.user.id, ada.id);
    assert!(db.find_admin_by_token(&hash(2)).await.unwrap().is_none());
}

#[db_test]
async fn a_token_stops_working_when_its_owner_loses_the_admin_flag(db: &TestDb) {
    let ada = person(db, "ada", true).await;
    add(db, &ada, 1, None).await;

    db.set_admin(&user_name("ada"), false).await.unwrap();

    assert!(db.find_admin_by_token(&hash(1)).await.unwrap().is_none());
}

#[db_test]
async fn a_revoked_token_is_not_found_and_stays_listed(db: &TestDb) {
    let ada = person(db, "ada", true).await;
    let id = add(db, &ada, 1, Some("ci")).await;

    db.revoke_admin_token(ada.id, id, time(100)).await.unwrap();

    assert!(db.find_admin_by_token(&hash(1)).await.unwrap().is_none());
    let tokens = db.admin_tokens_of(ada.id).await.unwrap();
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].label.as_deref(), Some("ci"));
    assert_eq!(tokens[0].revoked_at, Some(time(100)));
}

#[db_test]
async fn revoking_fails_for_the_token_of_another_user_an_unknown_id_and_a_revoked_token(
    db: &TestDb,
) {
    let ada = person(db, "ada", true).await;
    let bob = person(db, "bob", true).await;
    let id = add(db, &ada, 1, None).await;

    let foreign = db.revoke_admin_token(bob.id, id, time(1)).await;
    let unknown = db
        .revoke_admin_token(ada.id, AdminTokenId::from_raw(999), time(1))
        .await;
    db.revoke_admin_token(ada.id, id, time(2)).await.unwrap();
    let twice = db.revoke_admin_token(ada.id, id, time(3)).await;

    assert!(matches!(foreign, Err(DbError::UnknownAdminToken { .. })));
    assert!(matches!(unknown, Err(DbError::UnknownAdminToken { .. })));
    assert!(matches!(twice, Err(DbError::AdminTokenRevoked { .. })));
    let tokens = db.admin_tokens_of(ada.id).await.unwrap();
    assert_eq!(tokens[0].revoked_at, Some(time(2)));
}

#[db_test]
async fn the_tokens_of_a_user_are_listed_by_creation_and_only_its_own(db: &TestDb) {
    let ada = person(db, "ada", true).await;
    let bob = person(db, "bob", true).await;
    let second = add(db, &ada, 2, Some("second")).await;
    let first = add(db, &ada, 1, None).await;
    add(db, &bob, 3, None).await;

    let tokens = db.admin_tokens_of(ada.id).await.unwrap();

    let ids: Vec<_> = tokens.iter().map(|token| token.id).collect();
    assert_eq!(ids, [first, second]);
    assert!(tokens.iter().all(|token| token.user == ada.id));
}

#[db_test]
async fn the_use_of_a_token_is_recorded(db: &TestDb) {
    let ada = person(db, "ada", true).await;
    let id = add(db, &ada, 1, None).await;

    db.touch_admin_token(id, time(50)).await.unwrap();

    let tokens = db.admin_tokens_of(ada.id).await.unwrap();
    assert_eq!(tokens[0].last_used_at, Some(time(50)));
}

#[db_test]
async fn a_service_user_is_an_admin_without_login_and_is_listed_as_service(db: &TestDb) {
    let user = db
        .add_service_user(&user_name("ci"), time(0))
        .await
        .unwrap();

    assert!(user.admin);
    assert!(user.service);
    let listed = db.list_users().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].service);
    let ada = person(db, "ada", false).await;
    assert!(!ada.service);
    add(db, &user, 1, None).await;
    assert!(db.find_admin_by_token(&hash(1)).await.unwrap().is_some());
}

#[db_test]
async fn a_service_user_cannot_take_a_name_that_is_taken(db: &TestDb) {
    person(db, "ada", false).await;
    db.add_service_user(&user_name("ci"), time(0))
        .await
        .unwrap();

    let person_name = db.add_service_user(&user_name("ada"), time(1)).await;
    let service_name = db.add_service_user(&user_name("ci"), time(1)).await;

    for result in [person_name, service_name] {
        let error = result.unwrap_err();
        assert!(
            matches!(error, DbError::ServiceUserExists { .. }),
            "{error}"
        );
    }
}
