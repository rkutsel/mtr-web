//! The audit log: every administrative change leaves one entry, without
//! secrets, and entries cannot be altered.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{ADMIN_PASSWORD, Env};
use hyper::StatusCode;
use serde_json::{Value, json};

async fn entries(env: &Env, query: &str) -> Vec<Value> {
    let r = env.http.get(&format!("/api/v1/audit{query}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["entries"].as_array().unwrap().clone()
}

/// Action and subject of each entry, oldest first.
fn outline(entries: &[Value]) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap_or("-").to_owned();
    entries
        .iter()
        .rev()
        .map(|e| (text(&e["action"]), text(&e["subject"])))
        .collect()
}

#[tokio::test]
async fn changes_are_recorded_with_who_what_and_from_where() {
    let env = Env::start().await;
    env.login().await;
    let http = &env.http;

    let agent = env.enroll("probe-1").await;
    let agent_path = format!("/api/v1/agents/{}", agent.id);
    http.patch(&agent_path, &json!({"region": "eu"})).await;
    // Nothing changes, so nothing is recorded.
    http.patch(&agent_path, &json!({"region": "eu"})).await;

    let input = json!({"name": "dns", "host": "1.1.1.1", "interval_s": 60});
    let target = http.post("/api/v1/targets", &input).await.json();
    let target_path = format!("/api/v1/targets/{}", target["id"].as_str().unwrap());
    let input = json!({"name": "dns", "host": "1.1.1.1", "interval_s": 30});
    http.put(&target_path, &input).await;
    http.delete(&target_path).await;
    http.delete(&agent_path).await;

    let r = http
        .post(
            "/api/v1/users",
            &json!({"username": "jo", "role": "viewer"}),
        )
        .await
        .json();
    let password = r["password"].as_str().unwrap().to_owned();
    let user = format!("/api/v1/users/{}", r["user"]["id"].as_str().unwrap());
    http.patch(&user, &json!({"role": "operator", "disabled": true}))
        .await;
    let r = http.post(&format!("{user}/password"), &json!({})).await;
    let reset = r.json()["password"].as_str().unwrap().to_owned();

    let token = http
        .post("/api/v1/enrollment-tokens", &json!({"name": "spare"}))
        .await
        .json();
    let secret = token["secret"].as_str().unwrap().to_owned();
    let id = token["token"]["id"].as_str().unwrap();
    http.delete(&format!("/api/v1/enrollment-tokens/{id}"))
        .await;

    let all = entries(&env, "").await;
    let expected = [
        ("user_created", "admin"),
        ("sign_in", "-"),
        ("token_created", "test"),
        ("agent_enrolled", "probe-1"),
        ("agent_updated", "probe-1"),
        ("target_created", "dns"),
        ("target_updated", "dns"),
        ("target_deleted", "dns"),
        ("agent_deleted", "probe-1"),
        ("user_created", "jo"),
        ("user_updated", "jo"),
        ("password_reset", "jo"),
        ("token_created", "spare"),
        ("token_revoked", "spare"),
    ]
    .map(|(a, s)| (a.to_owned(), s.to_owned()));
    assert_eq!(outline(&all), expected);

    let find = |action: &str| all.iter().find(|e| e["action"] == action).unwrap();
    let e = find("target_updated");
    assert_eq!(e["details"], json!({"changes": {"interval_s": [60, 30]}}));
    assert_eq!(
        (&e["actor"], &e["ip"]),
        (&json!("admin"), &json!("127.0.0.1"))
    );
    assert!(e["actor_id"].is_string());
    assert_eq!(
        find("user_updated")["details"],
        json!({"changes": {"role": ["viewer", "operator"], "disabled": [false, true]}})
    );
    assert_eq!(find("agent_enrolled")["details"], json!({"token": "test"}));
    assert!(find("agent_enrolled")["actor_id"].is_null());

    let text = serde_json::to_string(&all).unwrap();
    for hidden in [ADMIN_PASSWORD, &password, &reset, &secret, "argon2"] {
        assert!(!text.contains(hidden), "a secret is in the audit log");
    }

    // A refused change leaves no entry.
    let me = http.get("/api/v1/auth/me").await.json();
    let own = format!("/api/v1/users/{}", me["id"].as_str().unwrap());
    let r = http.patch(&own, &json!({"disabled": true})).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(entries(&env, "").await.len(), expected.len());
    env.finish().await;
}

#[tokio::test]
async fn failed_sign_ins_are_recorded_without_what_was_typed() {
    let env = Env::start().await;
    let http = env.http.other_browser();
    let login = async |name: &str, password: &str| {
        http.post(
            "/api/v1/auth/login",
            &json!({"username": name, "password": password}),
        )
        .await
        .error_code()
    };
    // Someone types the password into the username field.
    assert_eq!(login("typed-secret", "x").await, "invalid_credentials");
    assert_eq!(login("admin", "bad-secret").await, "invalid_credentials");
    env.login().await;
    let r = env
        .http
        .post(
            "/api/v1/auth/password",
            &json!({"current_password": "bad-secret", "new_password": "long-enough-password"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let failed = entries(&env, "?action=sign_in_failed").await;
    let reasons: Vec<_> = failed
        .iter()
        .map(|e| (e["subject"].clone(), e["details"]["reason"].clone()))
        .collect();
    assert_eq!(
        reasons,
        [
            (json!("admin"), json!("wrong password")),
            (Value::Null, json!("unknown username")),
        ]
    );
    assert!(failed.iter().all(|e| e["actor_id"].is_null()));
    let all = entries(&env, "").await;
    assert_eq!(all[0]["action"], "password_change_failed");
    assert!(!serde_json::to_string(&all).unwrap().contains("secret"));
    env.finish().await;
}

#[tokio::test]
async fn entries_can_be_searched_and_paged() {
    let env = Env::start().await;
    env.login().await;
    for name in ["Alpha", "beta", "alphabet"] {
        let r = env
            .http
            .post("/api/v1/enrollment-tokens", &json!({"name": name}))
            .await;
        assert_eq!(r.status, StatusCode::CREATED);
    }
    let names = |list: &[Value]| -> Vec<String> {
        outline(list)
            .into_iter()
            .map(|(_, subject)| subject)
            .collect()
    };
    assert_eq!(
        names(&entries(&env, "?q=ALPHA").await),
        ["Alpha", "alphabet"]
    );
    // `q` is plain text, not a pattern.
    assert!(entries(&env, "?q=%25").await.is_empty());
    assert!(
        entries(&env, "?since=2999-01-01T00:00:00Z")
            .await
            .is_empty()
    );

    let mut seen = Vec::new();
    let mut cursor = String::new();
    loop {
        let r = env
            .http
            .get(&format!("/api/v1/audit?limit=2{cursor}"))
            .await
            .json();
        seen.extend(r["entries"].as_array().unwrap().clone());
        match r["next_cursor"].as_i64() {
            Some(c) => cursor = format!("&cursor={c}"),
            None => break,
        }
    }
    assert_eq!(seen, entries(&env, "").await);

    for bad in ["?limit=0", "?limit=501", "?action=nope", "?who=x"] {
        let r = env.http.get(&format!("/api/v1/audit{bad}")).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    env.finish().await;
}

#[tokio::test]
async fn the_database_refuses_to_alter_entries() {
    let env = Env::start().await;
    let count = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM audit_log")
            .fetch_one(env.ingest_pool())
            .await
            .unwrap()
    };
    let before = count().await;
    assert!(before > 0);
    for sql in [
        "UPDATE audit_log SET actor = 'someone else'",
        "DELETE FROM audit_log",
        "TRUNCATE audit_log",
    ] {
        let err = sqlx::query(sql)
            .execute(env.ingest_pool())
            .await
            .expect_err(sql);
        assert!(err.to_string().contains("cannot be changed"), "{err}");
    }
    assert_eq!(count().await, before);
    env.finish().await;
}
