//! Ingest hardening: assignment filtering and per-agent route-change ids,
//! input limits and rate limits, status event coalescing.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::{Agent, Env, now_ms};
use mtr_proto::v1 as pb;
use mtr_proto::v1::agent_message::Msg as Out;
use mtr_proto::v1::server_message::Msg as In;
use serde_json::json;
use uuid::Uuid;

fn run_summary(target_id: &str, started_at_ms: i64) -> pb::RunSummary {
    pb::RunSummary {
        target_id: target_id.to_owned(),
        started_at_ms,
        duration_ms: 1500,
        resolved_ip: "1.1.1.1".into(),
        path_hash: "p1".into(),
        as_path_hash: "a1".into(),
        dest_reached: true,
        hop_count: 3,
        loss_pct: 0.0,
        rtt_avg_ms: 10.0,
        rtt_best_ms: 10.0,
        rtt_worst_ms: 10.0,
        rtt_stdev_ms: 0.0,
    }
}

fn route_change(change_id: &str, target_id: &str) -> pb::RouteChange {
    pb::RouteChange {
        change_id: change_id.to_owned(),
        target_id: target_id.to_owned(),
        at_ms: now_ms(),
        kind: pb::ChangeKind::AsPath as i32,
        from_path_hash: "p0".into(),
        to_path_hash: "p1".into(),
        flapping: false,
        details_json: "{}".into(),
    }
}

fn event(seq: u64, event: pb::outbox_event::Event) -> pb::OutboxEvent {
    pb::OutboxEvent {
        seq,
        created_at_ms: now_ms(),
        event: Some(event),
    }
}

async fn create_target(env: &Env, body: serde_json::Value) -> String {
    let r = env.http.post("/api/v1/targets", &body).await;
    assert_eq!(r.status, hyper::StatusCode::CREATED, "{}", r.text());
    r.json()["id"].as_str().unwrap().to_owned()
}

async fn ack(session: &mut common::AgentSession) -> u64 {
    session
        .next_matching("OutboxAck", |m| match m {
            In::OutboxAck(a) => Ok(a.up_to_seq),
            other => Err(other),
        })
        .await
}

async fn count(env: &Env, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(env.pool())
        .await
        .expect("count")
}

async fn last_seq(env: &Env, agent: &Agent) -> i64 {
    sqlx::query_scalar("SELECT last_seq FROM agents WHERE id = $1")
        .bind(agent.id)
        .fetch_one(env.pool())
        .await
        .expect("last_seq")
}

// ---------------------------------------------------------------------------
// events for unassigned targets
// ---------------------------------------------------------------------------

#[tokio::test]
async fn events_for_unassigned_targets_are_dropped_but_acknowledged() {
    let env = Env::start().await;
    env.login().await;
    let a = env.enroll("probe-1").await;
    let b = env.enroll("probe-2").await;
    let only_b = create_target(
        &env,
        json!({"host": "1.1.1.1", "all_agents": false, "agent_ids": [b.id]}),
    )
    .await;

    let mut session = a.session(&env).await.expect("session");
    session.expect_welcome().await;
    session
        .send(Out::Outbox(pb::OutboxBatch {
            events: vec![
                event(
                    1,
                    pb::outbox_event::Event::RunSummary(run_summary(&only_b, now_ms())),
                ),
                event(
                    2,
                    pb::outbox_event::Event::RouteChange(route_change(
                        &Uuid::new_v4().to_string(),
                        &only_b,
                    )),
                ),
            ],
        }))
        .await;
    assert_eq!(ack(&mut session).await, 2, "the ack still advances");
    assert_eq!(count(&env, "run_summaries").await, 0);
    assert_eq!(count(&env, "route_changes").await, 0);
    assert_eq!(last_seq(&env, &a).await, 2);
    env.finish().await;
}

#[tokio::test]
async fn route_change_ids_are_scoped_per_agent() {
    let env = Env::start().await;
    env.login().await;
    let a = env.enroll("probe-1").await;
    let b = env.enroll("probe-2").await;
    let target = create_target(&env, json!({"host": "1.1.1.1"})).await;
    let shared_id = Uuid::new_v4().to_string();

    for agent in [&a, &b] {
        let mut session = agent.session(&env).await.expect("session");
        session.expect_welcome().await;
        session
            .send(Out::Outbox(pb::OutboxBatch {
                events: vec![event(
                    1,
                    pb::outbox_event::Event::RouteChange(route_change(&shared_id, &target)),
                )],
            }))
            .await;
        assert_eq!(ack(&mut session).await, 1);
    }
    assert_eq!(count(&env, "route_changes").await, 2);
    env.finish().await;
}

// ---------------------------------------------------------------------------
// input limits and rate limits
// ---------------------------------------------------------------------------

#[tokio::test]
async fn invalid_batches_are_rejected_whole() {
    let env = Env::start().await;
    env.login().await;
    let a = env.enroll("probe-1").await;
    let target = create_target(&env, json!({"host": "1.1.1.1"})).await;

    let bad_events = [
        // Sequence zero.
        event(
            0,
            pb::outbox_event::Event::RunSummary(run_summary(&target, now_ms())),
        ),
        // Absurd sequence.
        event(
            u64::MAX,
            pb::outbox_event::Event::RunSummary(run_summary(&target, now_ms())),
        ),
        // NUL in a string.
        event(
            5,
            pb::outbox_event::Event::RunSummary(run_summary(&format!("{target}\0"), now_ms())),
        ),
    ];
    for bad in bad_events {
        let mut session = a.session(&env).await.expect("session");
        session.expect_welcome().await;
        // A valid event first: the whole batch must be refused with it.
        session
            .send(Out::Outbox(pb::OutboxBatch {
                events: vec![
                    event(
                        1,
                        pb::outbox_event::Event::RunSummary(run_summary(&target, now_ms())),
                    ),
                    bad,
                ],
            }))
            .await;
        let status = session.closed().await.expect("the stream fails");
        assert_eq!(status.code(), tonic::Code::InvalidArgument, "{status:?}");
        assert_eq!(count(&env, "run_summaries").await, 0);
        assert_eq!(last_seq(&env, &a).await, 0, "last_seq is unchanged");
    }
    env.finish().await;
}

#[tokio::test]
async fn oversized_fields_drop_only_the_offending_event() {
    let env = Env::start().await;
    env.login().await;
    let a = env.enroll("probe-1").await;
    let target = create_target(&env, json!({"host": "1.1.1.1"})).await;

    let mut huge = route_change(&Uuid::new_v4().to_string(), &target);
    huge.details_json = format!("{{\"x\":\"{}\"}}", "y".repeat(20 * 1024));
    let mut long_id = route_change(&Uuid::new_v4().to_string(), &target);
    long_id.change_id = "c".repeat(100);

    let mut session = a.session(&env).await.expect("session");
    session.expect_welcome().await;
    session
        .send(Out::Outbox(pb::OutboxBatch {
            events: vec![
                event(1, pb::outbox_event::Event::RouteChange(huge)),
                event(2, pb::outbox_event::Event::RouteChange(long_id)),
                event(
                    3,
                    pb::outbox_event::Event::RunSummary(run_summary(&target, now_ms())),
                ),
            ],
        }))
        .await;
    assert_eq!(ack(&mut session).await, 3);
    assert_eq!(count(&env, "route_changes").await, 0);
    assert_eq!(count(&env, "run_summaries").await, 1);
    env.finish().await;
}

#[tokio::test]
async fn certificate_renewal_is_rate_limited() {
    let env = Env::start().await;
    env.login().await;
    let a = env.enroll("probe-1").await;
    let mut session = a.session(&env).await.expect("session");
    session.expect_welcome().await;

    let key = common::new_key();
    session
        .send(Out::RenewRequest(pb::RenewRequest {
            csr_pem: common::csr_pem(&key),
        }))
        .await;
    let first = session
        .next_matching("RenewResponse", |m| match m {
            In::RenewResponse(r) => Ok(r),
            other => Err(other),
        })
        .await;
    assert!(first.error.is_empty(), "{}", first.error);

    session
        .send(Out::RenewRequest(pb::RenewRequest {
            csr_pem: common::csr_pem(&key),
        }))
        .await;
    let status = session.closed().await.expect("the stream fails");
    assert_eq!(status.code(), tonic::Code::ResourceExhausted, "{status:?}");
    env.finish().await;
}

/// An agent disabled while its session was still being set up is not in the hub
/// yet, so nothing disconnects it: the next heartbeat has to.
#[tokio::test]
async fn a_session_that_missed_the_disable_ends_at_the_next_heartbeat() {
    let env = Env::start().await;
    env.login().await;
    let a = env.enroll("probe-1").await;
    let mut session = a.session(&env).await.expect("session");
    session.expect_welcome().await;
    // Straight in the database: the API would also disconnect the session.
    sqlx::query("UPDATE agents SET status = 'disabled' WHERE id = $1")
        .bind(a.id)
        .execute(env.pool())
        .await
        .expect("disable");
    session
        .send(Out::Heartbeat(pb::Heartbeat {
            sent_at_ms: now_ms(),
            ..Default::default()
        }))
        .await;
    let status = session.closed().await.expect("the stream fails");
    assert_eq!(status.code(), tonic::Code::PermissionDenied, "{status:?}");
    env.finish().await;
}

#[tokio::test]
async fn message_flood_is_cut_off() {
    let env = Env::start().await;
    env.login().await;
    let a = env.enroll("probe-1").await;
    let mut session = a.session(&env).await.expect("session");
    session.expect_welcome().await;
    // Far above the burst of 400 within a moment.
    for _ in 0..3000 {
        let hb = Out::Heartbeat(pb::Heartbeat {
            sent_at_ms: now_ms(),
            ..Default::default()
        });
        // The stream may already be closed by the server.
        if !tokio::time::timeout(Duration::from_secs(5), session.try_send(hb))
            .await
            .unwrap_or(false)
        {
            break;
        }
    }
    let status = session.closed().await.expect("the stream fails");
    assert_eq!(status.code(), tonic::Code::ResourceExhausted, "{status:?}");
    env.finish().await;
}

// ---------------------------------------------------------------------------
// status event coalescing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn identical_heartbeats_publish_no_status_events() {
    let env = Env::start().await;
    env.login().await;
    let a = env.enroll("probe-1").await;
    let mut fleet = env.http.sse("/api/v1/events").await;
    let id = a.id.to_string();
    let mine = |d: &serde_json::Value| d["agent_id"] == id.as_str();

    let mut session = a.session(&env).await.expect("session");
    session.expect_welcome().await;
    let online = fleet.wait_for_where("agent_status", mine).await;
    assert_eq!(online["online"], true);

    let heartbeat = |backlog: u64| {
        Out::Heartbeat(pb::Heartbeat {
            sent_at_ms: now_ms(),
            outbox_backlog: backlog,
            ..Default::default()
        })
    };
    for _ in 0..3 {
        session.send(heartbeat(0)).await;
    }
    // Same bucket (1..=99) twice, then a different one: only the move shows.
    session.send(heartbeat(5)).await;
    session.send(heartbeat(50)).await;
    session.send(heartbeat(150)).await;

    let next = fleet.wait_for_where("agent_status", mine).await;
    assert_eq!(
        next["outbox_backlog"], 5,
        "first move is to bucket 1-99: {next}"
    );
    let next = fleet.wait_for_where("agent_status", mine).await;
    assert_eq!(
        next["outbox_backlog"], 150,
        "the heartbeat inside the same bucket published nothing: {next}"
    );

    // Going offline publishes exactly one event.
    drop(session);
    let off = fleet.wait_for_where("agent_status", mine).await;
    assert_eq!(off["online"], false);
    env.finish().await;
}
