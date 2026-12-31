//! Retention pruning against a real database.

mod common;

use common::Env;
use mtr_server::retention;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

async fn count(pool: &PgPool, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .expect("count")
}

#[tokio::test]
async fn prunes_old_runs_sessions_and_tokens_but_keeps_route_changes() {
    let env = Env::start().await;
    env.login().await;
    let agent = env.enroll("probe-1").await;
    let created = env
        .http
        .post("/api/v1/targets", &json!({"host": "1.1.1.1"}))
        .await
        .json();
    let target: Uuid = created["id"].as_str().expect("id").parse().expect("uuid");
    let pool = env.pool();

    // Two old and one recent run summary, plus one old route change.
    for (seq, age) in [(1_i64, "100 days"), (2, "91 days"), (3, "1 day")] {
        sqlx::query(
            "INSERT INTO run_summaries (agent_id, seq, target_id, started_at, duration_ms, \
             resolved_ip, path_hash, as_path_hash, dest_reached, hop_count, loss_pct) \
             VALUES ($1, $2, $3, now() - $4::interval, 1000, '1.1.1.1', 'p', 'a', true, 3, 0)",
        )
        .bind(agent.id)
        .bind(seq)
        .bind(target)
        .bind(age)
        .execute(pool)
        .await
        .expect("insert run");
    }
    sqlx::query(
        "INSERT INTO route_changes (id, agent_id, seq, target_id, at, kind, flapping, details) \
         VALUES ($1, $2, 4, $3, now() - interval '200 days', 'ip_path', false, '{}')",
    )
    .bind(Uuid::new_v4())
    .bind(agent.id)
    .bind(target)
    .execute(pool)
    .await
    .expect("insert route change");

    // An expired UI session on top of the live one from `login`.
    let user: Uuid = sqlx::query_scalar("SELECT id FROM users LIMIT 1")
        .fetch_one(pool)
        .await
        .expect("user");
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, expires_at) VALUES ('\\x01', $1, now() - interval '1 hour')",
    )
    .bind(user)
    .execute(pool)
    .await
    .expect("insert session");

    // A token that expired long ago and one that expired yesterday.
    for (name, hash, age) in [("old", "\\x02", "40 days"), ("recent", "\\x03", "1 day")] {
        sqlx::query(
            "INSERT INTO enrollment_tokens (id, name, secret_hash, expires_at, max_uses) \
             VALUES ($1, $2, $3::bytea, now() - $4::interval, 1)",
        )
        .bind(Uuid::new_v4())
        .bind(name)
        .bind(hash)
        .bind(age)
        .execute(pool)
        .await
        .expect("insert token");
    }
    // An audit entry past its year. The live ones from the setup stay.
    let audit_before = count(pool, "audit_log").await;
    assert!(audit_before > 0);
    sqlx::query(
        "INSERT INTO audit_log (at, actor, action, details) \
         VALUES (now() - interval '366 days', 'x', 'sign_in', '{}')",
    )
    .execute(pool)
    .await
    .expect("insert audit entry");
    let sessions_before = count(pool, "sessions").await;
    let tokens_before = count(pool, "enrollment_tokens").await;

    let report = retention::run_once(pool, 90).await.expect("prune");
    assert_eq!(report.run_summaries, 2);
    assert_eq!(report.sessions, 1);
    assert_eq!(report.enrollment_tokens, 1);
    assert_eq!(report.audit_log, 1);
    assert_eq!(count(pool, "audit_log").await, audit_before);

    assert_eq!(count(pool, "run_summaries").await, 1);
    assert_eq!(
        count(pool, "route_changes").await,
        1,
        "route changes are kept"
    );
    assert_eq!(count(pool, "sessions").await, sessions_before - 1);
    assert_eq!(count(pool, "enrollment_tokens").await, tokens_before - 1);

    // A second pass has nothing left to do.
    let again = retention::run_once(pool, 90).await.expect("prune again");
    assert_eq!(
        (again.run_summaries, again.sessions, again.enrollment_tokens),
        (0, 0, 0)
    );
    env.finish().await;
}
