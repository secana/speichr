use std::path::Path;
use std::process::{Command, Output};

use chrono::{TimeZone, Utc};
use speichr::testing::TestServer;
use speichr_db::{Database, LoginIdentity, NewSession, SessionHash, UserName};
use speichr_settings::Settings;
use speichr_test_db::TestDb;
use tempfile::TempDir;

/// Runs `speichr user <args>` on the SQLite database in `data_dir`, with an exact environment.
fn user(data_dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_speichr"))
        .env_clear()
        .env("SPEICHR_LOCAL__DATA_DIR", data_dir)
        .arg("user")
        .args(args)
        .output()
        .expect("speichr starts")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 output")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("UTF-8 output")
}

async fn database(data_dir: &Path) -> Database {
    let mut settings = Settings::default();
    settings.local.data_dir = data_dir.to_path_buf();
    Database::connect(&settings).await.expect("a database")
}

/// Logs the person in, as the server does at the first login of a person.
async fn log_in(db: &Database, name: &str, display_name: Option<&str>) -> speichr_db::User {
    let name: UserName = name.parse().expect("a user name");
    let now = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
    db.login(
        &LoginIdentity {
            issuer: "https://auth.example",
            subject: name.as_str(),
            name: &name,
            display_name,
            email: None,
            partial: false,
        },
        now,
        1000,
    )
    .await
    .expect("a login")
}

async fn admin_of(db: &Database, name: &str) -> bool {
    let name: UserName = name.parse().expect("a user name");
    db.user_by_name(&name)
        .await
        .expect("a lookup")
        .expect("the user exists")
        .admin
}

#[tokio::test]
async fn list_shows_the_people_who_logged_in_sorted_by_name_with_their_admin_flag() {
    let dir = TempDir::new().unwrap();
    let db = database(dir.path()).await;
    log_in(&db, "carol", None).await;
    log_in(&db, "alice", Some("Alice Example")).await;
    let alice: UserName = "alice".parse().unwrap();
    db.set_admin(&alice, true).await.unwrap();

    let output = user(dir.path(), &["list"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let list = stdout(&output);
    let lines: Vec<&str> = list.lines().collect();
    assert_eq!(lines.len(), 3, "{list}");
    for column in ["NAME", "DISPLAY NAME", "ADMIN", "CREATED", "LAST LOGIN"] {
        assert!(lines[0].contains(column), "{list}");
    }
    assert!(lines[1].starts_with("alice"), "{list}");
    assert!(lines[1].contains("Alice Example"), "{list}");
    assert!(lines[2].starts_with("carol"), "{list}");
    let admin_column = lines[0].find("ADMIN").unwrap();
    assert!(lines[1][admin_column..].starts_with("yes"), "{list}");
    assert!(lines[2][admin_column..].starts_with("no"), "{list}");
    let created = lines[0].find("CREATED").unwrap();
    assert!(
        lines[1..]
            .iter()
            .all(|line| line[created..].starts_with("2027")),
        "{list}"
    );
}

#[tokio::test]
async fn grant_makes_the_user_an_admin_and_says_when_it_already_was() {
    let dir = TempDir::new().unwrap();
    let db = database(dir.path()).await;
    log_in(&db, "alice", None).await;

    let first = user(dir.path(), &["grant", "alice"]);
    let second = user(dir.path(), &["grant", "alice"]);

    assert!(first.status.success(), "{}", stderr(&first));
    assert!(
        stderr(&first).contains("is an admin now"),
        "{}",
        stderr(&first)
    );
    assert!(second.status.success(), "{}", stderr(&second));
    assert!(
        stderr(&second).contains("was an admin already"),
        "{}",
        stderr(&second)
    );
    assert!(admin_of(&db, "alice").await);
}

#[test]
fn grant_and_revoke_of_an_unknown_name_fail_and_say_that_the_person_must_log_in() {
    let dir = TempDir::new().unwrap();

    for args in [["grant", "ghost"], ["revoke", "ghost"]] {
        let output = user(dir.path(), &args);

        assert!(!output.status.success(), "{args:?}");
        let message = stderr(&output);
        assert!(message.contains("ghost"), "{args:?}: {message}");
        assert!(message.contains("log in once"), "{args:?}: {message}");
        assert_eq!(stdout(&output), "");
    }
}

#[tokio::test]
async fn revoke_removes_the_admin_flag_and_ends_the_sessions_of_the_user_at_once() {
    let dir = TempDir::new().unwrap();
    let db = database(dir.path()).await;
    let alice = log_in(&db, "alice", None).await;
    let bob = log_in(&db, "bob", None).await;
    for name in ["alice", "bob"] {
        db.set_admin(&name.parse().unwrap(), true).await.unwrap();
    }
    let now = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
    let mut hashes = Vec::new();
    for (id, owner) in [("a1", alice.id), ("a2", alice.id), ("b1", bob.id)] {
        let hash = SessionHash::of(id);
        db.create_session(&NewSession {
            hash: &hash,
            user: owner,
            created_at: now,
            expires_at: now + chrono::TimeDelta::days(1),
            id_token: None,
            admin_token: None,
        })
        .await
        .unwrap();
        hashes.push(hash);
    }

    let mut tokens = Vec::new();
    for (owner, seed) in [("alice", 1), ("alice", 2), ("bob", 3)] {
        let owner: UserName = owner.parse().unwrap();
        let user = db.user_by_name(&owner).await.unwrap().unwrap();
        let hash = speichr::AdminToken::generate().unwrap().hash();
        let id = db
            .add_admin_token(&speichr_db::NewAdminToken {
                user: user.id,
                label: None,
                token_hash: &hash,
                created_at: now + chrono::TimeDelta::seconds(seed),
            })
            .await
            .unwrap();
        tokens.push((user.id, id));
    }

    let output = user(dir.path(), &["revoke", "alice"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains("2 session"), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("2 admin token"),
        "{}",
        stderr(&output)
    );
    let revoked_at = |owner: speichr_db::UserId| {
        let db = db.clone();
        async move {
            db.admin_tokens_of(owner)
                .await
                .unwrap()
                .iter()
                .map(|token| token.revoked_at.is_some())
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(revoked_at(tokens[0].0).await, [true, true]);
    assert_eq!(revoked_at(tokens[2].0).await, [false]);
    assert!(!admin_of(&db, "alice").await);
    assert!(admin_of(&db, "bob").await);
    let still_valid = [
        db.session(&hashes[0], now).await.unwrap().is_some(),
        db.session(&hashes[1], now).await.unwrap().is_some(),
        db.session(&hashes[2], now).await.unwrap().is_some(),
    ];
    assert_eq!(still_valid, [false, false, true]);
    let regranted = user(dir.path(), &["grant", "alice"]);
    assert!(regranted.status.success(), "{}", stderr(&regranted));
    assert_eq!(
        revoked_at(tokens[0].0).await,
        [true, true],
        "a grant does not bring the tokens back"
    );
}

#[tokio::test]
async fn revoke_keeps_the_last_admin_unless_forced() {
    let cases = [
        ("the last admin", 1, false, &["revoke", "alice"][..], false),
        (
            "the last admin, forced",
            1,
            false,
            &["revoke", "alice", "--force"],
            true,
        ),
        ("one of two admins", 2, false, &["revoke", "alice"], true),
        (
            "the last person among admins with a service user",
            1,
            true,
            &["revoke", "alice"],
            false,
        ),
    ];

    for (name, admins, with_service, args, revoked) in cases {
        let dir = TempDir::new().unwrap();
        let db = database(dir.path()).await;
        if with_service {
            let service = user(dir.path(), &["add-service", "ci"]);
            assert!(service.status.success(), "{}", stderr(&service));
        }
        for admin in ["alice", "bob"].into_iter().take(admins) {
            log_in(&db, admin, None).await;
            db.set_admin(&admin.parse().unwrap(), true).await.unwrap();
        }

        let output = user(dir.path(), args);

        assert_eq!(
            output.status.success(),
            revoked,
            "{name}: {}",
            stderr(&output)
        );
        assert_eq!(admin_of(&db, "alice").await, !revoked, "{name}");
        if !revoked {
            let message = stderr(&output);
            assert!(message.contains("last admin"), "{name}: {message}");
            assert!(message.contains("--force"), "{name}: {message}");
        }
    }
}

#[tokio::test]
async fn revoke_of_a_user_who_is_no_admin_ends_what_is_left_and_says_so() {
    let now = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
    for (name, leftovers, said) in [
        ("nothing left", false, "alice was no admin."),
        (
            "a session and an admin token left",
            true,
            "alice was no admin; finished the cleanup: 1 session(s) ended, 1 admin token(s) revoked.",
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let db = database(dir.path()).await;
        let alice = log_in(&db, "alice", None).await;
        let session = SessionHash::of("alice-session");
        if leftovers {
            db.create_session(&NewSession {
                hash: &session,
                user: alice.id,
                created_at: now,
                expires_at: now + chrono::TimeDelta::days(1),
                id_token: None,
                admin_token: None,
            })
            .await
            .unwrap();
            db.add_admin_token(&speichr_db::NewAdminToken {
                user: alice.id,
                label: None,
                token_hash: &speichr::AdminToken::generate().unwrap().hash(),
                created_at: now,
            })
            .await
            .unwrap();
        }

        let output = user(dir.path(), &["revoke", "alice"]);

        assert!(output.status.success(), "{name}: {}", stderr(&output));
        assert_eq!(stderr(&output).trim(), said, "{name}");
        assert!(db.session(&session, now).await.unwrap().is_none(), "{name}");
        let tokens = db.admin_tokens_of(alice.id).await.unwrap();
        assert!(tokens.iter().all(|t| t.revoked_at.is_some()), "{name}");
    }
}

#[test]
fn add_service_makes_an_admin_without_login_that_list_marks_and_a_taken_name_fails() {
    let dir = TempDir::new().unwrap();

    let added = user(dir.path(), &["add-service", "ci"]);
    let again = user(dir.path(), &["add-service", "ci"]);
    let list = user(dir.path(), &["list"]);

    assert!(added.status.success(), "{}", stderr(&added));
    assert!(!again.status.success());
    assert!(stderr(&again).contains("ci"), "{}", stderr(&again));
    let list = stdout(&list);
    let line = list
        .lines()
        .find(|line| line.starts_with("ci"))
        .expect(&list);
    assert!(line.contains("yes") && line.contains("service"), "{list}");
    let last_login = list.lines().next().unwrap().find("LAST LOGIN").unwrap();
    assert!(line[last_login..].starts_with('-'), "no login: {list}");
}

#[tokio::test]
async fn token_commands_create_list_and_revoke_an_admin_token_that_is_never_listed() {
    let dir = TempDir::new().unwrap();
    let db = database(dir.path()).await;
    log_in(&db, "alice", None).await;
    log_in(&db, "bob", None).await;
    db.set_admin(&"alice".parse().unwrap(), true).await.unwrap();

    let created = user(
        dir.path(),
        &["token", "create", "alice", "--label", "laptop"],
    );
    let for_person = user(dir.path(), &["token", "create", "bob"]);
    let for_unknown = user(dir.path(), &["token", "create", "nobody"]);

    assert!(created.status.success(), "{}", stderr(&created));
    let token = stdout(&created).trim().to_string();
    assert!(token.starts_with("speichr_admin_"), "{token}");
    assert!(!stderr(&created).contains(&token));
    assert!(!for_person.status.success());
    assert!(
        stderr(&for_person).contains("no admin"),
        "{}",
        stderr(&for_person)
    );
    assert!(!for_unknown.status.success());
    assert!(
        stderr(&for_unknown).contains("no such user"),
        "{}",
        stderr(&for_unknown)
    );

    let listed = user(dir.path(), &["token", "list", "alice"]);
    let all = user(dir.path(), &["token", "list"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    for out in [stdout(&listed), stdout(&all)] {
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert!(lines[0].starts_with("ID"), "{out}");
        assert!(
            lines[1].contains("alice") && lines[1].contains("laptop"),
            "{out}"
        );
        assert!(lines[1].contains("never"), "{out}");
        assert!(!out.contains(&token));
    }

    let id = stdout(&listed)
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let revoked = user(dir.path(), &["token", "revoke", &id]);
    let twice = user(dir.path(), &["token", "revoke", &id]);
    let unknown = user(dir.path(), &["token", "revoke", "9999"]);

    assert!(revoked.status.success(), "{}", stderr(&revoked));
    assert!(!twice.status.success());
    assert!(stderr(&twice).contains("revoked"), "{}", stderr(&twice));
    assert!(!unknown.status.success());
    let after = stdout(&user(dir.path(), &["token", "list"]));
    let after_lines: Vec<&str> = after.lines().collect();
    let revoked_column = after_lines[0].find("REVOKED").unwrap();
    assert!(
        after_lines[1][revoked_column..].starts_with("20"),
        "{after}"
    );
}

#[tokio::test]
async fn a_token_created_by_the_command_works_on_a_server_with_the_same_database_until_revoked() {
    let db = TestDb::sqlite().await;
    let data_dir = db.settings().local.data_dir.clone();
    let added = user(&data_dir, &["add-service", "ci"]);
    assert!(added.status.success(), "{}", stderr(&added));
    let created = user(&data_dir, &["token", "create", "ci"]);
    let token = stdout(&created).trim().to_string();
    let server = TestServer::builder().database(db).start().await;
    let client = reqwest::Client::new();
    let overview = format!("{}{}", server.url(), speichr_api::ui::OVERVIEW);
    let status = |client: &reqwest::Client| {
        let request = client.get(&overview).bearer_auth(&token).send();
        async move { request.await.expect("the server answers").status() }
    };

    assert_eq!(status(&client).await, reqwest::StatusCode::OK);
    let listed = stdout(&user(&data_dir, &["token", "list", "ci"]));
    let id = listed
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let revoked = user(&data_dir, &["token", "revoke", &id]);
    assert!(revoked.status.success(), "{}", stderr(&revoked));

    assert_eq!(status(&client).await, reqwest::StatusCode::UNAUTHORIZED);
}
