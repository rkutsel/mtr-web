//! Hardening: pool isolation and load shedding, windowed paths,
//! bucketed series semantics, health, response headers,
//! target limits, overview counters, cookies, the failure limiters,
//! password changes, SSE revalidation and large deletes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use common::{ADMIN_PASSWORD, Agent, Env, Resp, eventually};
use hyper::{StatusCode, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// A logged-in server with one agent and one target.
struct Seed {
    agent: Agent,
    target_id: Uuid,
}

async fn seed(env: &Env) -> Seed {
    env.login().await;
    let agent = env.enroll("probe-1").await;
    let target = env
        .http
        .post(
            "/api/v1/targets",
            &json!({"host": "1.1.1.1", "name": "cloudflare"}),
        )
        .await;
    assert_eq!(target.status, StatusCode::CREATED, "{}", target.text());
    let target_id = target.json()["id"].as_str().unwrap().parse().unwrap();
    Seed { agent, target_id }
}

fn rfc3339(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// `now`, truncated to whole seconds.
fn now_s() -> DateTime<Utc> {
    DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap()
}

#[allow(clippy::too_many_arguments)]
async fn insert_run(
    pool: &PgPool,
    agent: Uuid,
    target: Uuid,
    seq: i64,
    started: DateTime<Utc>,
    reached: bool,
    rtt: Option<f32>,
    loss: f32,
    path_hash: &str,
) {
    sqlx::query(
        "INSERT INTO run_summaries (agent_id, seq, target_id, started_at, duration_ms, resolved_ip,
                                    path_hash, as_path_hash, dest_reached, hop_count, loss_pct,
                                    rtt_avg_ms, rtt_best_ms, rtt_worst_ms)
         VALUES ($1, $2, $3, $4, 1000, '1.1.1.1', $5, 'a', $6, 5, $7, $8, $8, $8)",
    )
    .bind(agent)
    .bind(seq)
    .bind(target)
    .bind(started)
    .bind(path_hash)
    .bind(reached)
    .bind(loss)
    .bind(rtt)
    .execute(pool)
    .await
    .expect("insert run");
}

async fn insert_path(
    pool: &PgPool,
    agent: Uuid,
    target: Uuid,
    hash: &str,
    first_seen: DateTime<Utc>,
) {
    sqlx::query(
        "INSERT INTO paths (agent_id, target_id, path_hash, as_path_hash, as_path, hops, first_seen)
         VALUES ($1, $2, $3, 'a', '[]', '[]', $4)",
    )
    .bind(agent)
    .bind(target)
    .bind(hash)
    .bind(first_seen)
    .execute(pool)
    .await
    .expect("insert path");
}

fn series_url(s: &Seed, since: DateTime<Utc>, until: DateTime<Utc>, extra: &str) -> String {
    format!(
        "/api/v1/series?agent_id={}&target_id={}&since={}&until={}{extra}",
        s.agent.id,
        s.target_id,
        rfc3339(since),
        rfc3339(until)
    )
}

// ---------------------------------------------------------------------------
// pools, statement timeout, load shedding
// ---------------------------------------------------------------------------

#[tokio::test]
async fn heavy_queries_are_shed_with_503_busy() {
    let env = Env::start_with(&["--api-heavy-concurrency", "1"]).await;
    let s = seed(&env).await;
    let until = now_s();
    let url = series_url(&s, until - chrono::Duration::hours(1), until, "");

    // Hold an exclusive lock on run_summaries from the ingest pool so that
    // the first series request keeps its heavy slot while it waits.
    let mut tx = env.ingest_pool().begin().await.expect("begin");
    sqlx::query("LOCK TABLE run_summaries IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .expect("lock");
    let http = env.http.clone();
    let first_url = url.clone();
    let first = tokio::spawn(async move { http.get(&first_url).await });
    tokio::time::sleep(Duration::from_millis(400)).await;

    let started = Instant::now();
    let shed = env.http.get(&url).await;
    assert_eq!(
        shed.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        shed.text()
    );
    assert_eq!(shed.error_code(), "busy");
    assert_eq!(
        shed.headers
            .get(header::RETRY_AFTER)
            .map(|v| v.to_str().unwrap()),
        Some("2")
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "shedding must be quick"
    );
    let paths = env
        .http
        .get(&format!(
            "/api/v1/paths?agent_id={}&target_id={}",
            s.agent.id, s.target_id
        ))
        .await;
    assert_eq!(paths.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(paths.error_code(), "busy");

    // Other endpoints keep working while the heavy slot is held.
    assert_eq!(env.http.get("/api/v1/agents").await.status, StatusCode::OK);

    tx.rollback().await.expect("rollback");
    let first = first.await.expect("join");
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    // The slot is free again.
    assert_eq!(env.http.get(&url).await.status, StatusCode::OK);
    env.finish().await;
}

#[tokio::test]
async fn statement_timeout_cancels_rest_queries_only() {
    let env = Env::start_with(&["--api-statement-timeout-s", "1"]).await;
    let started = Instant::now();
    let err = sqlx::query("SELECT pg_sleep(20)")
        .execute(env.pool())
        .await
        .expect_err("the statement timeout fires");
    assert!(started.elapsed() < Duration::from_secs(10));
    let db = err.as_database_error().expect("database error");
    assert_eq!(db.code().as_deref(), Some("57014"), "{db}");

    // The ingest pool is not subject to it.
    let setting: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(env.ingest_pool())
        .await
        .expect("show");
    assert!(setting == "0" || setting == "0ms", "{setting}");
    // A statement longer than the REST timeout runs to completion here.
    sqlx::query("SELECT pg_sleep(1.5)")
        .execute(env.ingest_pool())
        .await
        .expect("ingest pool has no statement timeout");
    env.finish().await;
}

#[tokio::test]
async fn rest_and_ingest_pools_are_distinct() {
    let env = Env::start_with(&["--db-api-pool", "3", "--db-ingest-pool", "5"]).await;
    assert_eq!(env.pool().options().get_max_connections(), 3);
    assert_eq!(env.ingest_pool().options().get_max_connections(), 5);
    let rest: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(env.pool())
        .await
        .expect("show");
    assert_eq!(rest, "15s");
    env.finish().await;
}

// ---------------------------------------------------------------------------
// windowed paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn paths_cover_only_the_window_and_are_cached() {
    let env = Env::start().await;
    let s = seed(&env).await;
    let (a, t) = (s.agent.id, s.target_id);
    let now = now_s();
    let day = chrono::Duration::days(1);
    insert_path(env.pool(), a, t, "p_old", now - day * 40).await;
    insert_path(env.pool(), a, t, "p_new", now - day * 40).await;
    insert_run(
        env.pool(),
        a,
        t,
        1,
        now - day * 30,
        true,
        Some(10.0),
        0.0,
        "p_old",
    )
    .await;
    insert_run(
        env.pool(),
        a,
        t,
        2,
        now - day * 30 + chrono::Duration::minutes(1),
        true,
        Some(10.0),
        0.0,
        "p_old",
    )
    .await;
    for i in 0..3 {
        insert_run(
            env.pool(),
            a,
            t,
            10 + i,
            now - day + chrono::Duration::minutes(i),
            true,
            Some(10.0),
            0.0,
            "p_new",
        )
        .await;
    }

    let base = format!("/api/v1/paths?agent_id={a}&target_id={t}");
    let default = env.http.get(&base).await;
    assert_eq!(default.status, StatusCode::OK, "{}", default.text());
    let default = default.json();
    assert_eq!(default.as_array().map(Vec::len), Some(1), "{default}");
    assert_eq!(default[0]["path_hash"], "p_new");
    assert_eq!(default[0]["run_count"], 3);

    let wide_url = format!("{base}&since={}", rfc3339(now - day * 45));
    let wide = env.http.get(&wide_url).await.json();
    assert_eq!(wide.as_array().map(Vec::len), Some(2), "{wide}");
    assert_eq!(wide[0]["path_hash"], "p_new");
    assert_eq!(wide[0]["run_count"], 3);
    assert_eq!(wide[1]["path_hash"], "p_old");
    assert_eq!(wide[1]["run_count"], 2);

    let limited = env.http.get(&format!("{wide_url}&limit=1")).await.json();
    assert_eq!(limited.as_array().map(Vec::len), Some(1));
    assert_eq!(
        env.http.get(&format!("{base}&limit=1001")).await.status,
        StatusCode::BAD_REQUEST
    );

    // A second identical call within the TTL is answered from the cache: the
    // rows are gone but the answer stays.
    sqlx::query("DELETE FROM run_summaries")
        .execute(env.pool())
        .await
        .expect("delete");
    let again = env.http.get(&wide_url).await.json();
    assert_eq!(again, wide);
    // A different cache key does hit the database.
    let fresh = env.http.get(&format!("{wide_url}&limit=5")).await.json();
    assert_eq!(fresh.as_array().map(Vec::len), Some(0));
    env.finish().await;
}

fn contains_seq_scan(plan: &Value, relation: &str) -> bool {
    match plan {
        Value::Object(map) => {
            let hit = map.get("Node Type").and_then(Value::as_str) == Some("Seq Scan")
                && map.get("Relation Name").and_then(Value::as_str) == Some(relation);
            hit || map.values().any(|v| contains_seq_scan(v, relation))
        }
        Value::Array(items) => items.iter().any(|v| contains_seq_scan(v, relation)),
        _ => false,
    }
}

#[tokio::test]
async fn paths_query_and_target_fk_checks_use_indexes() {
    let env = Env::start().await;
    let s = seed(&env).await;
    let (a, t) = (s.agent.id, s.target_id);
    // Enough rows for the planner to care about, then fresh statistics.
    sqlx::query(
        "INSERT INTO run_summaries (agent_id, seq, target_id, started_at, duration_ms, resolved_ip,
                                    path_hash, as_path_hash, dest_reached, hop_count, loss_pct, rtt_avg_ms)
         SELECT $1, g, $2, now() - g * interval '1 minute', 1000, '1.1.1.1', 'p', 'a', true, 5, 0, 10
           FROM generate_series(1, 20000) g",
    )
    .bind(a)
    .bind(t)
    .execute(env.pool())
    .await
    .expect("bulk insert");
    sqlx::query("ANALYZE run_summaries")
        .execute(env.pool())
        .await
        .expect("analyze");

    let mut conn = env.ingest_pool().acquire().await.expect("conn");
    sqlx::query("SET enable_seqscan = off")
        .execute(&mut *conn)
        .await
        .expect("set");
    let paths_plan: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN (FORMAT JSON) {}",
        mtr_server::db::telemetry::PATHS_SQL
    )))
    .bind(a)
    .bind(t)
    .bind(Utc::now() - chrono::Duration::days(7))
    .bind(200_i64)
    .fetch_one(&mut *conn)
    .await
    .expect("explain paths");
    assert!(
        !contains_seq_scan(&paths_plan, "run_summaries"),
        "{paths_plan}"
    );

    // The FK check of a target delete is an index lookup on every child.
    for table in ["run_summaries", "paths", "route_changes"] {
        let plan: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN (FORMAT JSON) SELECT 1 FROM {table} WHERE target_id = $1"
        )))
        .bind(t)
        .fetch_one(&mut *conn)
        .await
        .expect("explain fk");
        assert!(!contains_seq_scan(&plan, table), "{table}: {plan}");
    }
    drop(conn);
    env.finish().await;
}

// ---------------------------------------------------------------------------
// bucketed series
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bucketed_series_aggregates_only_reached_runs() {
    let env = Env::start().await;
    let s = seed(&env).await;
    let (a, t) = (s.agent.id, s.target_id);
    let until = now_s();
    let since = until - chrono::Duration::hours(1);
    let at = |secs: i64| since + chrono::Duration::seconds(secs);

    // Bucket 0 (0..1800 s): two unreached runs. Bucket 1: three reached runs
    // and one unreached run that reports 0 % loss and no RTT.
    insert_run(env.pool(), a, t, 1, at(300), false, None, 0.0, "u1").await;
    insert_run(env.pool(), a, t, 2, at(400), false, None, 0.0, "u2").await;
    insert_run(env.pool(), a, t, 3, at(2400), true, Some(10.0), 0.0, "h1").await;
    insert_run(env.pool(), a, t, 4, at(2500), true, Some(20.0), 0.0, "h2").await;
    insert_run(env.pool(), a, t, 5, at(2600), true, Some(30.0), 0.0, "h3").await;
    insert_run(env.pool(), a, t, 6, at(2700), false, None, 0.0, "h4").await;

    let bucketed = env
        .http
        .get(&series_url(&s, since, until, "&max_points=2"))
        .await;
    assert_eq!(bucketed.status, StatusCode::OK, "{}", bucketed.text());
    let bucketed = bucketed.json();
    assert_eq!(bucketed["bucket_s"], 1800);
    let points = bucketed["points"].as_array().expect("points");
    assert_eq!(points.len(), 2, "{bucketed}");

    let dead = &points[0];
    assert!(dead["rtt_avg_ms"].is_null(), "{dead}");
    assert!(dead["rtt_best_ms"].is_null());
    assert_eq!(dead["loss_pct"], 100.0);
    assert_eq!(dead["dest_reached"], false);
    assert_eq!(dead["run_count"], 2);
    assert_eq!(dead["reached_count"], 0);
    assert_eq!(dead["path_hash"], "u2");

    let mixed = &points[1];
    assert_eq!(mixed["rtt_avg_ms"], 20.0);
    assert_eq!(mixed["loss_pct"], 25.0);
    assert_eq!(mixed["dest_reached"], true);
    assert_eq!(mixed["run_count"], 4);
    assert_eq!(mixed["reached_count"], 3);
    assert_eq!(mixed["path_hash"], "h4", "newest run's path");

    // Raw points carry no counts.
    let raw = env.http.get(&series_url(&s, since, until, "")).await.json();
    assert!(raw["bucket_s"].is_null());
    let raw_points = raw["points"].as_array().expect("points");
    assert_eq!(raw_points.len(), 6);
    for p in raw_points {
        let obj = p.as_object().unwrap();
        assert!(!obj.contains_key("run_count"), "{p}");
        assert!(!obj.contains_key("reached_count"), "{p}");
    }
    assert!(raw_points[0]["rtt_avg_ms"].is_null());
    env.finish().await;
}

#[tokio::test]
async fn series_window_is_clamped_to_thirty_days() {
    let env = Env::start().await;
    let s = seed(&env).await;
    let (a, t) = (s.agent.id, s.target_id);
    let until = now_s();
    // One run an hour for 2000 hours (83 days).
    sqlx::query(
        "INSERT INTO run_summaries (agent_id, seq, target_id, started_at, duration_ms, resolved_ip,
                                    path_hash, as_path_hash, dest_reached, hop_count, loss_pct, rtt_avg_ms)
         SELECT $1, g, $2, $3::timestamptz - g * interval '1 hour' - interval '7 minutes', 1000,
                '1.1.1.1', 'p', 'a', true, 5, 0, 10
           FROM generate_series(1, 2000) g",
    )
    .bind(a)
    .bind(t)
    .bind(until)
    .execute(env.pool())
    .await
    .expect("bulk insert");

    let since = until - chrono::Duration::days(90);
    let resp = env
        .http
        .get(&series_url(&s, since, until, "&max_points=100"))
        .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let body = resp.json();
    assert!(body["bucket_s"].as_u64().is_some_and(|b| b > 0), "{body}");
    let points = body["points"].as_array().expect("points");
    assert!(points.len() > 50 && points.len() <= 100, "{}", points.len());
    let floor = until - chrono::Duration::days(30);
    let earliest: DateTime<Utc> = points[0]["t"].as_str().unwrap().parse().unwrap();
    assert!(earliest >= floor, "{earliest} < {floor}");
    let runs: i64 = points
        .iter()
        .map(|p| p["run_count"].as_i64().unwrap())
        .sum();
    assert!((719..=721).contains(&runs), "{runs} runs in 30 days");
    env.finish().await;
}

// ---------------------------------------------------------------------------
// health and headers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn healthz_is_503_when_the_database_is_unreachable() {
    let env = Env::start().await;
    for path in ["/healthz", "/api/v1/healthz"] {
        assert_eq!(env.http.get(path).await.status, StatusCode::OK);
    }
    env.pool().close().await;
    for path in ["/healthz", "/api/v1/healthz"] {
        let r = env.http.get(path).await;
        assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert!(r.headers.contains_key(header::RETRY_AFTER));
    }
    env.finish().await;
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
    let env = Env::start().await;
    for path in ["/", "/api/v1/healthz", "/api/v1/agents", "/no/such/page"] {
        let r = env.http.get(path).await;
        let h = |name: &str| {
            r.headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        assert!(
            h("content-security-policy").contains("default-src"),
            "{path}: {:?}",
            r.headers
        );
        assert_eq!(h("x-content-type-options"), "nosniff", "{path}");
        assert_eq!(h("referrer-policy"), "same-origin", "{path}");
        assert_eq!(h("x-frame-options"), "DENY", "{path}");
        assert!(
            !r.headers.contains_key("strict-transport-security"),
            "{path}: no HSTS"
        );
    }
    env.finish().await;
}

// ---------------------------------------------------------------------------
// target limit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_agent_cannot_exceed_500_targets() {
    let env = Env::start().await;
    let s = seed(&env).await; // one target exists already
    sqlx::query(
        "INSERT INTO targets (id, name, host)
         SELECT gen_random_uuid(), 'bulk-' || g, '8.8.8.8' FROM generate_series(1, 498) g",
    )
    .execute(env.pool())
    .await
    .expect("bulk targets");

    let body = json!({"host": "8.8.4.4", "name": "last"});
    let last = env.http.post("/api/v1/targets", &body).await;
    assert_eq!(last.status, StatusCode::CREATED, "500th: {}", last.text());
    let last_id = last.json()["id"].as_str().unwrap().to_owned();

    let over = env.http.post("/api/v1/targets", &body).await;
    assert_eq!(over.status, StatusCode::CONFLICT, "{}", over.text());
    assert_eq!(over.error_code(), "conflict");
    let message = over.json()["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("500") && message.contains("target_limit"),
        "{message}"
    );

    // Disabling a target frees a slot.
    let off = env
        .http
        .put(
            &format!("/api/v1/targets/{last_id}"),
            &json!({"host": "8.8.4.4", "name": "last", "enabled": false}),
        )
        .await;
    assert_eq!(off.status, StatusCode::OK, "{}", off.text());
    let again = env.http.post("/api/v1/targets", &body).await;
    assert_eq!(again.status, StatusCode::CREATED, "{}", again.text());
    // ... and re-enabling the disabled one is refused again.
    let on = env
        .http
        .put(
            &format!("/api/v1/targets/{last_id}"),
            &json!({"host": "8.8.4.4", "name": "last", "enabled": true}),
        )
        .await;
    assert_eq!(on.status, StatusCode::CONFLICT, "{}", on.text());
    let _ = s;
    env.finish().await;
}

// ---------------------------------------------------------------------------
// overview
// ---------------------------------------------------------------------------

#[tokio::test]
async fn overview_counts_pairs_and_disabled_agents() {
    let env = Env::start().await;
    let s = seed(&env).await;
    for seq in 1..=4_i64 {
        sqlx::query(
            "INSERT INTO route_changes (id, agent_id, seq, target_id, at, kind, flapping, details)
             VALUES ($1, $2, $3, $4, now(), 'ip_path', true, '{}')",
        )
        .bind(Uuid::new_v4())
        .bind(s.agent.id)
        .bind(seq)
        .bind(s.target_id)
        .execute(env.pool())
        .await
        .expect("insert change");
    }
    let o = env.http.get("/api/v1/overview").await.json();
    assert_eq!(o["route_changes_24h"], 4);
    assert_eq!(o["flapping_24h"], 1, "distinct (agent, target) pairs: {o}");
    assert_eq!(o["agents_disabled"], 0);

    let mut session = s.agent.session(&env).await.expect("session");
    session.expect_welcome().await;
    eventually("the agent is online", || async {
        let o = env.http.get("/api/v1/overview").await.json();
        (o["agents_online"] == 1).then_some(())
    })
    .await;

    let patched = env
        .http
        .patch(
            &format!("/api/v1/agents/{}", s.agent.id),
            &json!({"status": "disabled"}),
        )
        .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.text());
    let o = env.http.get("/api/v1/overview").await.json();
    assert_eq!(o["agents_disabled"], 1, "{o}");
    assert_eq!(
        o["agents_online"], 0,
        "a disabled agent is never online: {o}"
    );
    assert_eq!(o["agents_total"], 1);
    env.finish().await;
}

// ---------------------------------------------------------------------------
// cookie Secure flag
// ---------------------------------------------------------------------------

async fn login_set_cookie(env: &Env, headers: &[(&str, &str)]) -> String {
    let r = env
        .http
        .post_with(
            "/api/v1/auth/login",
            &json!({"username": "admin", "password": ADMIN_PASSWORD}),
            headers,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let cookies: Vec<_> = r
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect();
    assert_eq!(cookies.len(), 1, "{cookies:?}");
    cookies.into_iter().next().unwrap()
}

fn is_secure(cookie: &str) -> bool {
    cookie
        .split(';')
        .any(|part| part.trim().eq_ignore_ascii_case("secure"))
}

#[tokio::test]
async fn cookie_secure_follows_the_tri_state_setting() {
    const HTTPS: &[(&str, &str)] = &[("x-forwarded-proto", "https")];

    // Unset, trusted proxy announcing https: Secure.
    let env = Env::start_with(&["--trusted-proxies", "127.0.0.1"]).await;
    let cookie = login_set_cookie(&env, HTTPS).await;
    assert!(is_secure(&cookie), "{cookie}");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    env.http.clear_cookie();
    // Unset, trusted proxy, plain http: not Secure.
    let cookie = login_set_cookie(&env, &[("x-forwarded-proto", "http")]).await;
    assert!(!is_secure(&cookie), "{cookie}");
    env.finish().await;

    // Unset, direct plain connection: not Secure.
    let env = Env::start().await;
    assert!(!is_secure(&login_set_cookie(&env, &[]).await));
    env.http.clear_cookie();
    // Unset, untrusted peer claiming https: not Secure.
    assert!(!is_secure(&login_set_cookie(&env, HTTPS).await));
    env.finish().await;

    // Explicit true wins over a plain connection.
    let env = Env::start_with(&["--cookie-secure", "true"]).await;
    assert!(is_secure(&login_set_cookie(&env, &[]).await));
    env.finish().await;

    // Explicit false wins over a trusted https proxy.
    let env =
        Env::start_with(&["--cookie-secure", "false", "--trusted-proxies", "127.0.0.1"]).await;
    assert!(!is_secure(&login_set_cookie(&env, HTTPS).await));
    env.finish().await;
}

// ---------------------------------------------------------------------------
// failed-login limiter
// ---------------------------------------------------------------------------

async fn bad_login(env: &Env, headers: &[(&str, &str)]) -> Resp {
    env.http
        .post_with(
            "/api/v1/auth/login",
            &json!({"username": "admin", "password": "wrong"}),
            headers,
        )
        .await
}

#[tokio::test]
async fn only_failed_logins_count_against_the_limit() {
    let env = Env::start().await;
    for i in 0..12 {
        env.login().await;
        env.http.clear_cookie();
        let _ = i;
    }
    for i in 0..10 {
        let r = bad_login(&env, &[]).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "failure {i}");
    }
    let limited = bad_login(&env, &[]).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.error_code(), "rate_limited");
    env.finish().await;
}

#[tokio::test]
async fn parallel_logins_cannot_outrun_the_limit() {
    let env = Env::start().await;
    let attempts = futures::future::join_all((0..40).map(|_| bad_login(&env, &[]))).await;
    let count = |s: StatusCode| attempts.iter().filter(|r| r.status == s).count();
    assert_eq!(count(StatusCode::UNAUTHORIZED), 10);
    assert_eq!(count(StatusCode::TOO_MANY_REQUESTS), 30);
    env.finish().await;
}

#[tokio::test]
async fn failed_enrollments_are_limited_but_valid_ones_never_count() {
    let env = Env::start().await;
    env.login().await;
    let secret = env.token(40).await;
    let valid = (0..35).map(|i| {
        let (env, secret) = (&env, &secret);
        async move { env.enroll_with(secret, &format!("probe-{i}")).await.is_ok() }
    });
    let enrolled = futures::future::join_all(valid).await;
    assert!(enrolled.iter().all(|ok| *ok), "a fleet may enroll at once");

    for i in 0..30 {
        let err = env
            .enroll_with("mtr_et_wrong", "x")
            .await
            .err()
            .expect("bad token");
        assert_eq!(err.code(), tonic::Code::Unauthenticated, "failure {i}");
    }
    let err = env.enroll_with(&secret, "x").await.err().expect("limited");
    assert_eq!(err.code(), tonic::Code::ResourceExhausted);
    assert!(err.message().contains("retry in"), "{}", err.message());
    env.finish().await;
}

// ---------------------------------------------------------------------------
// password change
// ---------------------------------------------------------------------------

const NEW_PASSWORD: &str = "a-much-better-password";

async fn change_password(http: &common::Http, current: &str, new: &str) -> Resp {
    http.post(
        "/api/v1/auth/password",
        &json!({"current_password": current, "new_password": new}),
    )
    .await
}

async fn login_as(http: &common::Http, password: &str) -> StatusCode {
    http.post(
        "/api/v1/auth/login",
        &json!({"username": "admin", "password": password}),
    )
    .await
    .status
}

#[tokio::test]
async fn changing_the_password_ends_every_other_session() {
    let env = Env::start().await;
    env.login().await;
    let other = env.http.other_browser();
    assert_eq!(login_as(&other, ADMIN_PASSWORD).await, StatusCode::OK);
    let mut other_events = other.sse("/api/v1/events").await;

    let r = change_password(&env.http, ADMIN_PASSWORD, NEW_PASSWORD).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let cookie = r.headers[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));

    // The caller goes on with its new session, the other one is gone.
    assert_eq!(env.http.get("/api/v1/auth/me").await.status, StatusCode::OK);
    assert_eq!(
        other.get("/api/v1/auth/me").await.status,
        StatusCode::UNAUTHORIZED
    );
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while other_events.next().await.is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "stream still open after the password change");
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(sessions, 1, "the caller's old session is replaced");

    assert_eq!(
        login_as(&other, ADMIN_PASSWORD).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(login_as(&other, NEW_PASSWORD).await, StatusCode::OK);
    env.finish().await;
}

#[tokio::test]
async fn a_password_change_needs_a_session_and_the_current_password() {
    let env = Env::start().await;
    let r = change_password(&env.http, ADMIN_PASSWORD, NEW_PASSWORD).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    env.login().await;
    for (current, new) in [
        (ADMIN_PASSWORD, "too-short"),
        (ADMIN_PASSWORD, "x".repeat(257).as_str()),
        (NEW_PASSWORD, NEW_PASSWORD),
    ] {
        let r = change_password(&env.http, current, new).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    }
    // Guessing through a stolen session runs into the login limit.
    for i in 0..10 {
        let r = change_password(&env.http, "wrong", NEW_PASSWORD).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "failure {i}");
    }
    let r = change_password(&env.http, ADMIN_PASSWORD, NEW_PASSWORD).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(env.http.get("/api/v1/auth/me").await.status, StatusCode::OK);
    env.finish().await;
}

#[tokio::test]
async fn a_login_verified_before_a_password_change_gets_no_session() {
    use mtr_server::db::users;
    let env = Env::start().await;
    let pool = env.pool();
    let user = users::find_by_username(pool, "admin")
        .await
        .unwrap()
        .expect("admin");
    let mut conn = pool.acquire().await.unwrap();
    let changed = users::change_password(&mut conn, user.id, &user.password_hash, "new-hash").await;
    assert!(changed.unwrap().is_some());
    let expires = Utc::now() + chrono::Duration::hours(1);
    let stale = users::create_session(&mut conn, b"t", user.id, &user.password_hash, expires).await;
    assert!(!stale.unwrap());
    let again = users::change_password(&mut conn, user.id, &user.password_hash, "other").await;
    assert!(again.unwrap().is_none(), "a stale change is refused");
    drop(conn);
    env.finish().await;
}

#[tokio::test]
async fn nul_in_a_username_is_invalid_input() {
    let env = Env::start().await;
    let r = env
        .http
        .post(
            "/api/v1/auth/login",
            &json!({"username": "ad\u{0}min", "password": "x"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    env.finish().await;
}

#[tokio::test]
async fn forwarded_for_is_ignored_for_untrusted_peers() {
    let env = Env::start().await;
    for i in 0..10 {
        let xff = format!("203.0.113.{i}");
        let r = bad_login(&env, &[("x-forwarded-for", xff.as_str())]).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let r = bad_login(&env, &[("x-forwarded-for", "198.51.100.77")]).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    env.finish().await;
}

#[tokio::test]
async fn trusted_proxies_give_every_forwarded_client_its_own_bucket() {
    let env = Env::start_with(&["--trusted-proxies", "127.0.0.1"]).await;
    let one = [("x-forwarded-for", "203.0.113.1")];
    for _ in 0..10 {
        assert_eq!(bad_login(&env, &one).await.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        bad_login(&env, &one).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    let two = [("x-forwarded-for", "203.0.113.2")];
    assert_eq!(bad_login(&env, &two).await.status, StatusCode::UNAUTHORIZED);
    // The right-most untrusted entry is the client: a spoofed left part does
    // not escape the limit.
    let spoof = [("x-forwarded-for", "9.9.9.9, 203.0.113.1")];
    assert_eq!(
        bad_login(&env, &spoof).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    env.finish().await;
}

// ---------------------------------------------------------------------------
// SSE revalidation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn event_streams_end_with_the_session() {
    let env = Env::start_with(&["--sse-keepalive-s", "1"]).await;
    env.login().await;

    // Logout ends the stream.
    let mut sse = env.http.sse("/api/v1/events").await;
    let out = env.http.post("/api/v1/auth/logout", &json!({})).await;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while sse.next().await.is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "stream still open after logout");

    // An expired session ends it within one tick.
    env.login().await;
    let mut sse = env.http.sse("/api/v1/events").await;
    sqlx::query("UPDATE sessions SET expires_at = now() - interval '1 minute'")
        .execute(env.pool())
        .await
        .expect("expire");
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while sse.next().await.is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "stream still open after expiry");
    env.finish().await;
}

// ---------------------------------------------------------------------------
// big deletes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn deleting_a_target_with_many_rows_completes() {
    let env = Env::start().await;
    let s = seed(&env).await;
    let (a, t) = (s.agent.id, s.target_id);
    // Not the REST pool: its statement timeout can end this insert on a slow machine.
    sqlx::query(
        "INSERT INTO run_summaries (agent_id, seq, target_id, started_at, duration_ms, resolved_ip,
                                    path_hash, as_path_hash, dest_reached, hop_count, loss_pct, rtt_avg_ms)
         SELECT $1, g, $2, now() - g * interval '1 second', 1000, '1.1.1.1', 'p', 'a', true, 5, 0, 10
           FROM generate_series(1, 200000) g",
    )
    .bind(a)
    .bind(t)
    .execute(env.ingest_pool())
    .await
    .expect("bulk insert");
    insert_path(env.pool(), a, t, "p", Utc::now()).await;

    let started = Instant::now();
    let r = env.http.delete(&format!("/api/v1/targets/{t}")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert!(started.elapsed() < Duration::from_secs(30));
    for table in ["run_summaries", "paths", "route_changes"] {
        let n: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(env.pool())
                .await
                .expect("count");
        assert_eq!(n, 0, "{table}");
    }
    env.finish().await;
}
