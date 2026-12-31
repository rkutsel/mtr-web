//! Users and roles: who may call what, and that access ends when it should.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Env, Http, WAIT};
use hyper::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

/// Creates a user as the admin; returns its id and password.
async fn create(env: &Env, username: &str, role: &str) -> (String, String) {
    let r = env
        .http
        .post(
            "/api/v1/users",
            &json!({"username": username, "role": role}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let body = r.json();
    assert_eq!(body["user"]["role"], role);
    (
        body["user"]["id"].as_str().unwrap().to_owned(),
        body["password"].as_str().unwrap().to_owned(),
    )
}

async fn login(http: &Http, username: &str, password: &str) -> StatusCode {
    http.post(
        "/api/v1/auth/login",
        &json!({"username": username, "password": password}),
    )
    .await
    .status
}

/// A browser signed in as a new user with this role, and the user's id.
async fn browser(env: &Env, role: &str) -> (Http, String) {
    let name = format!("test-{role}");
    let (id, password) = create(env, &name, role).await;
    let http = env.http.other_browser();
    assert_eq!(login(&http, &name, &password).await, StatusCode::OK);
    let me = http.get("/api/v1/auth/me").await.json();
    assert_eq!((&me["role"], &me["id"]), (&json!(role), &json!(id)));
    (http, id)
}

async fn call(http: &Http, method: &str, path: &str) -> StatusCode {
    let body = json!({});
    let path = format!("/api/v1{path}");
    match method {
        "GET" => http.get(&path).await,
        "POST" => http.post(&path, &body).await,
        "PUT" => http.put(&path, &body).await,
        "PATCH" => http.patch(&path, &body).await,
        _ => http.delete(&path).await,
    }
    .status
}

#[tokio::test]
async fn each_role_reaches_only_its_routes() {
    let env = Env::start().await;
    env.login().await;
    let (viewer, _) = browser(&env, "viewer").await;
    let (operator, _) = browser(&env, "operator").await;
    let id = Uuid::new_v4();

    // Empty bodies and unknown ids: whoever passes the role check gets some
    // other error, and nothing changes.
    let routes = [
        ("viewer", "GET", "/agents".to_owned()),
        ("viewer", "GET", format!("/agents/{id}")),
        ("viewer", "GET", "/targets".to_owned()),
        ("viewer", "GET", format!("/targets/{id}")),
        ("viewer", "GET", "/overview".to_owned()),
        ("viewer", "GET", "/settings".to_owned()),
        ("viewer", "GET", "/route-changes".to_owned()),
        ("viewer", "GET", format!("/mtr/{id}/events")),
        ("viewer", "POST", "/auth/password".to_owned()),
        ("operator", "POST", "/targets".to_owned()),
        ("operator", "PUT", format!("/targets/{id}")),
        ("operator", "DELETE", format!("/targets/{id}")),
        ("operator", "POST", "/mtr".to_owned()),
        ("operator", "DELETE", format!("/mtr/{id}")),
        ("admin", "PATCH", format!("/agents/{id}")),
        ("admin", "DELETE", format!("/agents/{id}")),
        ("admin", "GET", "/enrollment-tokens".to_owned()),
        ("admin", "POST", "/enrollment-tokens".to_owned()),
        ("admin", "DELETE", format!("/enrollment-tokens/{id}")),
        ("admin", "GET", "/audit".to_owned()),
        ("admin", "GET", "/users".to_owned()),
        ("admin", "POST", "/users".to_owned()),
        ("admin", "PATCH", format!("/users/{id}")),
        ("admin", "POST", format!("/users/{id}/password")),
    ];
    let rank = |role: &str| {
        ["viewer", "operator", "admin"]
            .iter()
            .position(|r| *r == role)
    };
    for (needs, method, path) in &routes {
        for (role, http) in [
            ("viewer", &viewer),
            ("operator", &operator),
            ("admin", &env.http),
        ] {
            let status = call(http, method, path).await;
            let refused = status == StatusCode::FORBIDDEN;
            assert_eq!(
                refused,
                rank(role) < rank(needs),
                "{role}: {method} {path} -> {status}"
            );
            assert_ne!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
            assert_ne!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {path}");
        }
        // Without a session the answer is 401, never a hint about roles.
        let nobody = env.http.other_browser();
        assert_eq!(
            call(&nobody, method, path).await,
            StatusCode::UNAUTHORIZED,
            "{method} {path}"
        );
    }
    env.finish().await;
}

#[tokio::test]
async fn disabling_a_user_ends_access_at_once() {
    let env = Env::start().await;
    env.login().await;
    let (id, password) = create(&env, "jo", "operator").await;
    let http = env.http.other_browser();
    assert_eq!(login(&http, "jo", &password).await, StatusCode::OK);
    let mut events = http.sse("/api/v1/events").await;

    let path = format!("/api/v1/users/{id}");
    let r = env.http.patch(&path, &json!({"disabled": true})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["disabled"], true);

    assert_eq!(
        http.get("/api/v1/agents").await.status,
        StatusCode::UNAUTHORIZED
    );
    let ended = tokio::time::timeout(WAIT, async { while events.next().await.is_some() {} }).await;
    assert!(ended.is_ok(), "the event stream is still open");
    // The right password gives the same answer as a wrong one.
    let r = http
        .post(
            "/api/v1/auth/login",
            &json!({"username": "jo", "password": password}),
        )
        .await;
    assert_eq!(r.error_code(), "invalid_credentials");

    // Enabling restores access with the same role, but not the old session.
    let r = env.http.patch(&path, &json!({"disabled": false})).await;
    assert_eq!(r.json()["role"], "operator");
    assert_eq!(
        http.get("/api/v1/agents").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(login(&http, "jo", &password).await, StatusCode::OK);
    env.finish().await;
}

#[tokio::test]
async fn a_new_role_applies_to_open_sessions() {
    let env = Env::start().await;
    env.login().await;
    let (http, id) = browser(&env, "admin").await;
    assert_eq!(http.get("/api/v1/users").await.status, StatusCode::OK);
    let path = format!("/api/v1/users/{id}");
    let r = env.http.patch(&path, &json!({"role": "viewer"})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        http.get("/api/v1/users").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(http.get("/api/v1/agents").await.status, StatusCode::OK);
    env.finish().await;
}

#[tokio::test]
async fn one_active_admin_always_remains() {
    let env = Env::start().await;
    env.login().await;
    let admin = env.http.get("/api/v1/auth/me").await.json();
    let first = format!("/api/v1/users/{}", admin["id"].as_str().unwrap());
    for change in [json!({"role": "operator"}), json!({"disabled": true})] {
        let r = env.http.patch(&first, &change).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{change}");
    }

    // A disabled admin does not count.
    let (second, _) = create(&env, "second", "admin").await;
    let second_path = format!("/api/v1/users/{second}");
    env.http
        .patch(&second_path, &json!({"disabled": true}))
        .await;
    let r = env.http.patch(&first, &json!({"disabled": true})).await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    // Two admins removed at the same time: one of the changes is refused.
    use mtr_server::db::users::{self, Role, UpdateOutcome};
    let update = async |id, role, disabled| {
        let mut tx = env.pool().begin().await.unwrap();
        let outcome = users::update(&mut tx, id, role, disabled).await.unwrap();
        tx.commit().await.unwrap();
        outcome
    };
    let ids = [
        admin["id"].as_str().unwrap().parse::<Uuid>().unwrap(),
        second.parse().unwrap(),
    ];
    for _ in 0..10 {
        for id in ids {
            update(id, Some(Role::Admin), Some(false)).await;
        }
        let (a, b) = tokio::join!(
            update(ids[0], Some(Role::Viewer), None),
            update(ids[1], None, Some(true)),
        );
        let refused = [a, b]
            .iter()
            .filter(|o| matches!(o, UpdateOutcome::LastAdmin))
            .count();
        assert_eq!(refused, 1);
    }
    env.finish().await;
}

#[tokio::test]
async fn an_admin_resets_a_password_and_usernames_are_unique() {
    let env = Env::start().await;
    env.login().await;
    let (id, old) = create(&env, "jo", "viewer").await;
    let http = env.http.other_browser();
    assert_eq!(login(&http, "jo", &old).await, StatusCode::OK);

    let r = env
        .http
        .post(&format!("/api/v1/users/{id}/password"), &json!({}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let new = r.json()["password"].as_str().unwrap().to_owned();
    assert_eq!(
        http.get("/api/v1/agents").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(login(&http, "jo", &old).await, StatusCode::UNAUTHORIZED);
    assert_eq!(login(&http, "jo", &new).await, StatusCode::OK);

    // One's own password needs the current one.
    let me = env.http.get("/api/v1/auth/me").await.json();
    let own = format!("/api/v1/users/{}/password", me["id"].as_str().unwrap());
    let r = env.http.post(&own, &json!({})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    for (body, status) in [
        (
            json!({"username": "JO", "role": "viewer"}),
            StatusCode::CONFLICT,
        ),
        (
            json!({"username": "a b", "role": "viewer"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"username": "x", "role": "root"}),
            StatusCode::BAD_REQUEST,
        ),
        (json!({"username": "x"}), StatusCode::BAD_REQUEST),
    ] {
        let r = env.http.post("/api/v1/users", &body).await;
        assert_eq!(r.status, status, "{body}");
    }

    // The list never shows a hash or a password.
    let r = env.http.get("/api/v1/users").await;
    let names: Vec<Value> = r
        .json()
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["username"].clone())
        .collect();
    assert_eq!(names, ["admin", "jo"]);
    assert!(!r.text().contains("password") && !r.text().contains("argon2"));
    env.finish().await;
}

#[tokio::test]
async fn existing_users_become_admins_on_upgrade() {
    let db = common::TestDb::create().await;
    let pool = sqlx::PgPool::connect(&db.url).await.unwrap();
    sqlx::migrate!("./migrations")
        .run_to(4, &pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO users (id, username, password_hash) VALUES ($1, 'old', 'x')")
        .bind(Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap();
    mtr_server::db::migrate(&pool).await.unwrap();
    let user = mtr_server::db::users::find_by_username(&pool, "old")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.role, mtr_server::db::users::Role::Admin);
    assert!(!user.disabled);
    pool.close().await;
}
