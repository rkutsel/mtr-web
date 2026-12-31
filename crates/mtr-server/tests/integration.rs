//! End-to-end test: a fake agent speaks the real protocol over mTLS while a
//! UI client drives the REST API and watches the SSE streams.

mod common;

use common::{Env, eventually, now_ms};
use hyper::StatusCode;
use mtr_proto::v1 as pb;
use mtr_proto::v1::agent_message::Msg as Out;
use mtr_proto::v1::server_message::Msg as In;
use serde_json::{Value, json};
use uuid::Uuid;

fn run_summary(target_id: &str, started_at_ms: i64, reached: bool, rtt: f32) -> pb::RunSummary {
    pb::RunSummary {
        target_id: target_id.to_owned(),
        started_at_ms,
        duration_ms: 1500,
        resolved_ip: "1.1.1.1".into(),
        path_hash: "p1".into(),
        as_path_hash: "a1".into(),
        dest_reached: reached,
        hop_count: 3,
        loss_pct: if reached { 0.0 } else { 100.0 },
        rtt_avg_ms: rtt,
        rtt_best_ms: rtt,
        rtt_worst_ms: rtt,
        rtt_stdev_ms: 0.0,
    }
}

fn event(seq: u64, event: pb::outbox_event::Event) -> pb::OutboxEvent {
    pb::OutboxEvent {
        seq,
        created_at_ms: now_ms(),
        event: Some(event),
    }
}

fn hop(ttl: u32, ip: &str, asn: u32) -> pb::HopStat {
    pb::HopStat {
        ttl,
        addrs: vec![pb::HopAddr {
            ip: ip.to_owned(),
            hostname: String::new(),
            asn,
            replies: 2,
        }],
        sent: 2,
        recv: 2,
        loss_pct: 0.0,
        last_ms: 4.0,
        best_ms: 3.0,
        avg_ms: 3.5,
        worst_ms: 4.0,
        stdev_ms: 0.5,
    }
}

fn adhoc_update(session_id: &str, round: u32, done: bool, error: &str) -> Out {
    Out::AdhocUpdate(pb::AdhocUpdate {
        session_id: session_id.to_owned(),
        round,
        hops: vec![hop(1, "192.0.2.1", 64500)],
        done,
        error: error.to_owned(),
        resolved_ip: "1.1.1.1".into(),
    })
}

#[tokio::test]
async fn full_agent_lifecycle() {
    let env = Env::start().await;
    let http = env.http.clone();

    // --- UI login -------------------------------------------------------
    assert_eq!(
        http.get("/api/v1/auth/me").await.status,
        StatusCode::UNAUTHORIZED
    );
    env.login().await;
    let me = http.get("/api/v1/auth/me").await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.json()["username"], "admin");

    let settings = http.get("/api/v1/settings").await.json();
    assert!(
        settings["ca_sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64)
    );

    // --- enrollment -----------------------------------------------------
    let created = http
        .post(
            "/api/v1/enrollment-tokens",
            &json!({"name": "lab", "ttl_hours": 2, "max_uses": 1}),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let created = created.json();
    assert_eq!(
        created["token"]["name"], "lab",
        "token is nested per the contract"
    );
    assert_eq!(created["token"]["max_uses"], 1);
    let secret = created["secret"].as_str().expect("secret").to_owned();
    assert!(
        created["join_command"]
            .as_str()
            .is_some_and(|c| c.contains(&secret)),
        "join command carries the secret"
    );
    let tokens = http.get("/api/v1/enrollment-tokens").await.json();
    assert_eq!(tokens.as_array().map(Vec::len), Some(1));
    assert!(
        tokens[0].get("secret").is_none(),
        "secret is never listed again"
    );

    let agent = env.enroll_with(&secret, "probe-1").await.expect("enroll");
    let tokens = http.get("/api/v1/enrollment-tokens").await.json();
    assert_eq!(tokens[0]["uses"], 1);

    let ca = http.get("/api/v1/ca.pem").await;
    assert_eq!(ca.status, StatusCode::OK);
    assert!(ca.text().contains("BEGIN CERTIFICATE"));

    // The agent exists but is offline.
    let listed = http.get(&format!("/api/v1/agents/{}", agent.id)).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    assert_eq!(listed.json()["online"], false);

    // --- session --------------------------------------------------------
    let mut fleet = http.sse("/api/v1/events").await;
    let mut session = agent.session(&env).await.expect("session opens");
    let welcome = session.expect_welcome().await;
    assert_eq!(welcome.agent_id, agent.id.to_string());
    assert_eq!(welcome.last_seq, 0);
    let config = session.expect_config().await;
    assert!(config.targets.is_empty());
    let settings = config.settings.expect("settings");
    assert!(settings.retention_days > 0);

    let status = fleet
        .wait_for_where("agent_status", |d| d["agent_id"] == agent.id.to_string())
        .await;
    assert_eq!(status["online"], true);
    assert_eq!(status["version"], "0.0.0-test");
    let info = http
        .get(&format!("/api/v1/agents/{}", agent.id))
        .await
        .json();
    assert_eq!(info["online"], true);
    assert_eq!(info["hostname"], "probe-1");
    assert_eq!(info["os"], "linux");

    // --- target creation pushes a config -----------------------------------
    let target = http
        .post(
            "/api/v1/targets",
            &json!({"host": "1.1.1.1", "name": "cloudflare", "interval_s": 30}),
        )
        .await;
    assert_eq!(target.status, StatusCode::CREATED, "{}", target.text());
    let target = target.json();
    let target_id = target["id"].as_str().expect("target id").to_owned();
    assert_eq!(target["all_agents"], true);
    assert_eq!(target["protocol"], "icmp");
    fleet.wait_for("config_changed").await;

    let pushed = session.expect_config().await;
    assert_eq!(pushed.targets.len(), 1);
    assert_eq!(pushed.targets[0].id, target_id);
    assert_eq!(pushed.targets[0].host, "1.1.1.1");
    assert_eq!(pushed.targets[0].interval_s, 30);
    assert_eq!(pushed.targets[0].protocol, pb::Protocol::Icmp as i32);
    assert!(pushed.version > config.version);

    session
        .send(Out::ConfigAck(pb::ConfigAck {
            version: pushed.version,
            rejected: vec![pb::RejectedTarget {
                target_id: target_id.clone(),
                reason: "test".into(),
            }],
        }))
        .await;
    let applied = eventually("config ack is stored", || async {
        let a = http
            .get(&format!("/api/v1/agents/{}", agent.id))
            .await
            .json();
        (a["config_applied_version"] == json!(pushed.version)).then_some(a)
    })
    .await;
    assert_eq!(applied["rejected_targets"][0]["reason"], "test");
    assert_eq!(applied["target_count"], 1);

    // --- outbox ingest --------------------------------------------------------
    let change_id = Uuid::new_v4().to_string();
    let t0 = now_ms() - 120_000;
    let batch = pb::OutboxBatch {
        events: vec![
            event(
                101,
                pb::outbox_event::Event::PathObserved(pb::PathObserved {
                    target_id: target_id.clone(),
                    path_hash: "p1".into(),
                    as_path_hash: "a1".into(),
                    hops: vec![
                        pb::PathHop {
                            ttl: 1,
                            addrs: vec!["192.0.2.1".into()],
                            asns: vec![0],
                        },
                        pb::PathHop {
                            ttl: 2,
                            addrs: vec!["198.51.100.1".into()],
                            asns: vec![64500],
                        },
                        pb::PathHop {
                            ttl: 3,
                            addrs: vec![],
                            asns: vec![],
                        },
                    ],
                    first_seen_at_ms: t0,
                    as_path: vec![64500, 13335],
                }),
            ),
            event(
                102,
                pb::outbox_event::Event::RunSummary(run_summary(&target_id, t0, true, 12.5)),
            ),
            event(
                103,
                pb::outbox_event::Event::RunSummary(run_summary(
                    &target_id,
                    t0 + 30_000,
                    false,
                    0.0,
                )),
            ),
            event(
                104,
                pb::outbox_event::Event::RouteChange(pb::RouteChange {
                    change_id: change_id.clone(),
                    target_id: target_id.clone(),
                    at_ms: t0 + 31_000,
                    kind: pb::ChangeKind::AsPath as i32,
                    from_path_hash: "p0".into(),
                    to_path_hash: "p1".into(),
                    flapping: true,
                    details_json: r#"{"changed_ttls":[2]}"#.into(),
                }),
            ),
        ],
    };
    session.send(Out::Outbox(batch.clone())).await;
    let ack = session
        .next_matching("OutboxAck", |m| match m {
            In::OutboxAck(a) => Ok(a),
            other => Err(other),
        })
        .await;
    assert_eq!(ack.up_to_seq, 104);

    let live_run = fleet.wait_for("run_summary").await;
    assert_eq!(live_run["agent_id"], agent.id.to_string());
    assert_eq!(live_run["target_id"], target_id);
    let live_change = fleet.wait_for("route_change").await;
    assert_eq!(live_change["id"], change_id);
    assert_eq!(live_change["kind"], "as_path");
    assert_eq!(live_change["flapping"], true);

    // Re-sending the same batch is idempotent.
    session.send(Out::Outbox(batch)).await;
    let ack = session
        .next_matching("second OutboxAck", |m| match m {
            In::OutboxAck(a) => Ok(a),
            other => Err(other),
        })
        .await;
    assert_eq!(ack.up_to_seq, 104);
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM run_summaries")
        .fetch_one(env.pool())
        .await
        .expect("count runs");
    assert_eq!(runs, 2);

    // --- REST reads --------------------------------------------------------------
    let changes = http.get("/api/v1/route-changes?kind=as_path").await;
    assert_eq!(changes.status, StatusCode::OK, "{}", changes.text());
    let changes = changes.json();
    assert_eq!(changes.as_array().map(Vec::len), Some(1));
    assert_eq!(changes[0]["id"], change_id);
    assert_eq!(
        changes[0]["agent_name"].as_str().map(str::is_empty),
        Some(false)
    );
    assert_eq!(changes[0]["target_name"], "cloudflare");
    assert_eq!(changes[0]["details"]["changed_ttls"][0], 2);
    let none = http.get("/api/v1/route-changes?kind=ip_path").await.json();
    assert_eq!(none.as_array().map(Vec::len), Some(0));
    let bad = http.get("/api/v1/route-changes?kind=bogus").await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad.error_code(), "invalid_input");

    let series_url = format!("/api/v1/series?agent_id={}&target_id={target_id}", agent.id);
    let series = http.get(&series_url).await.json();
    let points = series["points"].as_array().expect("points");
    assert_eq!(points.len(), 2);
    assert!(series["bucket_s"].is_null());
    assert_eq!(points[0]["rtt_avg_ms"], 12.5);
    assert_eq!(points[0]["dest_reached"], true);
    assert!(
        points[1]["rtt_avg_ms"].is_null(),
        "zero RTT without destination is null"
    );
    assert_eq!(points[1]["loss_pct"], 100.0);
    let bucketed = http.get(&format!("{series_url}&max_points=1")).await.json();
    assert!(bucketed["bucket_s"].as_u64().is_some_and(|b| b >= 1));
    assert!(bucketed["points"].as_array().is_some_and(|p| !p.is_empty()));

    let paths = http
        .get(&format!(
            "/api/v1/paths?agent_id={}&target_id={target_id}",
            agent.id
        ))
        .await
        .json();
    assert_eq!(paths.as_array().map(Vec::len), Some(1));
    assert_eq!(paths[0]["path_hash"], "p1");
    assert_eq!(paths[0]["as_path"], json!([64500, 13335]));
    assert_eq!(paths[0]["run_count"], 2);
    assert!(
        paths[0]["hops"][0]["asns"][0].is_null(),
        "unknown ASN is null"
    );
    assert_eq!(paths[0]["hops"][1]["asns"][0], 64500);

    let overview = http.get("/api/v1/overview").await.json();
    assert_eq!(overview["agents_total"], 1);
    assert_eq!(overview["agents_online"], 1);
    assert_eq!(overview["targets_total"], 1);
    assert_eq!(overview["route_changes_24h"], 1);
    assert_eq!(overview["flapping_24h"], 1);
    assert_eq!(overview["recent_changes"][0]["id"], change_id);

    let agents = http.get("/api/v1/agents").await.json();
    assert_eq!(agents[0]["id"], agent.id.to_string());

    // --- ad-hoc MTR ------------------------------------------------------------------
    let started = http
        .post(
            "/api/v1/mtr",
            &json!({"agent_ids": [agent.id], "host": "1.1.1.1", "rounds": 3, "protocol": "tcp", "port": 443}),
        )
        .await;
    assert_eq!(started.status, StatusCode::CREATED, "{}", started.text());
    let started = started.json();
    let sid = started["sessions"][0]["session_id"]
        .as_str()
        .expect("session id")
        .to_owned();
    assert!(started["sessions"][0]["error"].is_null());
    let request = session
        .next_matching("AdhocRequest", |m| match m {
            In::AdhocRequest(r) => Ok(r),
            other => Err(other),
        })
        .await;
    assert_eq!(request.session_id, sid);
    assert_eq!(request.host, "1.1.1.1");
    assert_eq!(request.rounds, 3);
    assert_eq!(request.port, 443);
    assert_eq!(request.protocol, pb::Protocol::Tcp as i32);
    assert_eq!(request.flow_key, "", "no target probes this port");

    let mut live = http.sse(&format!("/api/v1/mtr/{sid}/events")).await;
    session.send(adhoc_update(&sid, 1, false, "")).await;
    let update = live.wait_for_where("update", |d| d["round"] == 1).await;
    assert_eq!(update["total_rounds"], 3);
    assert_eq!(update["agent_id"], agent.id.to_string());
    assert_eq!(update["hops"][0]["addrs"][0]["ip"], "192.0.2.1");
    assert_eq!(update["hops"][0]["addrs"][0]["asn"], 64500);
    session.send(adhoc_update(&sid, 3, true, "")).await;
    let last = live.wait_for_where("update", |d| d["done"] == true).await;
    assert_eq!(last["round"], 3);
    assert!(
        live.next().await.is_none(),
        "the stream ends after the last update"
    );
    // A finished session stays readable for a while and can be removed.
    assert_eq!(
        http.delete(&format!("/api/v1/mtr/{sid}")).await.status,
        StatusCode::NO_CONTENT
    );
    let unknown = http
        .delete(&format!("/api/v1/mtr/{}", Uuid::new_v4()))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.error_code(), "not_found");

    // Cancelling a running session reaches the agent; the limit is 2 per agent.
    let mut sids = Vec::new();
    for _ in 0..2 {
        let r = http
            .post(
                "/api/v1/mtr",
                &json!({"agent_ids": [agent.id], "host": "example.com"}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        sids.push(
            r.json()["sessions"][0]["session_id"]
                .as_str()
                .expect("sid")
                .to_owned(),
        );
    }
    let limited = http
        .post(
            "/api/v1/mtr",
            &json!({"agent_ids": [agent.id], "host": "example.com"}),
        )
        .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(limited.json()["sessions"][0]["error"].is_string());
    assert_eq!(
        http.delete(&format!("/api/v1/mtr/{}", sids[0]))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let cancel = session
        .next_matching("AdhocCancel", |m| match m {
            In::AdhocCancel(c) => Ok(c),
            other => Err(other),
        })
        .await;
    assert_eq!(cancel.session_id, sids[0]);
    // Cancelling freed a slot.
    let again = http
        .post(
            "/api/v1/mtr",
            &json!({"agent_ids": [agent.id], "host": "example.com"}),
        )
        .await;
    assert_eq!(again.status, StatusCode::CREATED);
    // Invalid input is rejected before reaching any agent.
    let bad = http
        .post(
            "/api/v1/mtr",
            &json!({"agent_ids": [agent.id], "host": "example.com", "rounds": 101}),
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    // The sessions started above never finish; let the agent fail them.
    for id in sids.iter().skip(1) {
        session
            .send(adhoc_update(id, 0, true, "probe failed"))
            .await;
    }

    // --- agent queries ----------------------------------------------------------------------
    let runs_url = format!(
        "/api/v1/agents/{}/runs?target_id={target_id}&include_hops=true",
        agent.id
    );
    let pending = {
        let http = http.clone();
        let url = runs_url.clone();
        tokio::spawn(async move { http.get(&url).await })
    };
    let query = session
        .next_matching("QueryRequest", |m| match m {
            In::QueryRequest(q) => Ok(q),
            other => Err(other),
        })
        .await;
    let Some(pb::query_request::Query::Runs(runs_query)) = query.query else {
        panic!("expected a runs query");
    };
    assert_eq!(runs_query.target_id, target_id);
    assert!(runs_query.include_hops);
    assert!(runs_query.limit > 0);
    session
        .send(Out::QueryResponse(pb::QueryResponse {
            request_id: query.request_id,
            error: String::new(),
            runs: vec![pb::RunDetail {
                summary: Some(run_summary(&target_id, t0, true, 9.0)),
                hops: vec![hop(1, "192.0.2.1", 64500)],
            }],
        }))
        .await;
    let resp = pending.await.expect("request task");
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["runs"][0]["summary"]["rtt_avg_ms"], 9.0);
    assert_eq!(body["runs"][0]["hops"][0]["addrs"][0]["ip"], "192.0.2.1");

    // An agent-side failure is reported as 500.
    let pending = {
        let http = http.clone();
        let url = runs_url.clone();
        tokio::spawn(async move { http.get(&url).await })
    };
    let query = session
        .next_matching("second QueryRequest", |m| match m {
            In::QueryRequest(q) => Ok(q),
            other => Err(other),
        })
        .await;
    session
        .send(Out::QueryResponse(pb::QueryResponse {
            request_id: query.request_id,
            error: "database busy".into(),
            runs: vec![],
        }))
        .await;
    let resp = pending.await.expect("request task");
    assert_eq!(resp.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(resp.error_code(), "internal");

    // --- certificate renewal -----------------------------------------------------------------
    let new_key = common::new_key();
    session
        .send(Out::RenewRequest(pb::RenewRequest {
            csr_pem: common::csr_pem(&new_key),
        }))
        .await;
    let renewed = session
        .next_matching("RenewResponse", |m| match m {
            In::RenewResponse(r) => Ok(r),
            other => Err(other),
        })
        .await;
    assert!(renewed.error.is_empty(), "renew failed: {}", renewed.error);
    assert!(renewed.cert_pem.contains("BEGIN CERTIFICATE"));
    let renewed_agent = common::Agent {
        id: agent.id,
        cert_pem: renewed.cert_pem.clone(),
        key: new_key,
    };

    // The reply may get lost, so the old certificate works until the new one is used.
    let mut old = agent.session(&env).await.expect("old certificate");
    old.expect_welcome().await;
    let replaced = session.closed().await;
    assert!(replaced.is_some_and(|s| s.code() == tonic::Code::Aborted));

    // The renewed one resumes where the server left off and replaces the old stream.
    let mut resumed = renewed_agent.session(&env).await.expect("renewed session");
    let welcome = resumed.expect_welcome().await;
    assert_eq!(welcome.last_seq, 104);
    assert_eq!(welcome.agent_id, agent.id.to_string());
    let replaced = old.closed().await;
    assert!(replaced.is_some_and(|s| s.code() == tonic::Code::Aborted));
    // Using the new certificate revoked the old one.
    assert!(
        common::session_refused(&env, &agent).await,
        "old certificate must be refused"
    );

    // --- disabling an agent ----------------------------------------------------------------------
    let patched = http
        .patch(
            &format!("/api/v1/agents/{}", agent.id),
            &json!({"status": "disabled", "name": "renamed", "labels": {"env": "lab"}, "lat": 1.5, "lon": 2.5}),
        )
        .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.text());
    let patched = patched.json();
    assert_eq!(patched["status"], "disabled");
    assert_eq!(patched["name"], "renamed");
    assert_eq!(patched["labels"]["env"], "lab");
    assert_eq!(patched["lat"], 1.5);
    assert!(
        resumed.closed().await.is_some(),
        "disabling closes the live session"
    );
    assert!(common::session_refused(&env, &renewed_agent).await);
    let offline = http
        .get(&format!("/api/v1/agents/{}", agent.id))
        .await
        .json();
    assert_eq!(offline["online"], false);
    let r = http.get(&runs_url).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.error_code(), "agent_offline");

    // --- clean-up through the API ----------------------------------------------------------------------
    assert_eq!(
        http.delete(&format!("/api/v1/targets/{target_id}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        http.delete(&format!("/api/v1/agents/{}", agent.id))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        http.get(&format!("/api/v1/agents/{}", agent.id))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // --- logout ----------------------------------------------------------------------------------------------
    assert_eq!(
        http.post("/api/v1/auth/logout", &Value::Null).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        http.get("/api/v1/auth/me").await.status,
        StatusCode::UNAUTHORIZED
    );

    env.finish().await;
}
