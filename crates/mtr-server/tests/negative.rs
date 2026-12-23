//! Negative paths: every way in which authentication, authorisation and input
//! validation must refuse a request.

mod common;

use common::{Agent, AgentSession, Env, new_key, session_refused};
use hyper::StatusCode;
use mtr_proto::v1 as pb;
use mtr_proto::v1::agent_service_client::AgentServiceClient;
use rcgen::{CertificateParams, DnType, SanType};
use serde_json::json;
use tonic::Code;
use uuid::Uuid;

fn enroll_request(token: &str, csr_pem: String) -> pb::EnrollRequest {
    pb::EnrollRequest {
        token: token.to_owned(),
        csr_pem,
        info: Some(common::info("probe-neg")),
    }
}

#[tokio::test]
async fn enrollment_rejects_unknown_expired_revoked_and_used_up_tokens() {
    let env = Env::start().await;
    env.login().await;

    // Unknown secret.
    let err = env
        .enroll_with("not-a-real-secret", "probe")
        .await
        .err()
        .expect("unknown secret is refused");
    assert_eq!(err.code(), Code::Unauthenticated, "{err}");

    // Used up: a single-use token works once.
    let secret = env.token(1).await;
    env.enroll_with(&secret, "probe-a")
        .await
        .expect("first use");
    let err = env
        .enroll_with(&secret, "probe-b")
        .await
        .err()
        .expect("second use is refused");
    assert_eq!(err.code(), Code::Unauthenticated, "{err}");
    let tokens = env.http.get("/api/v1/enrollment-tokens").await.json();
    assert_eq!(tokens[0]["uses"], 1, "refused enrollments are not counted");

    // Revoked.
    let secret = env.token(5).await;
    let listed = env.http.get("/api/v1/enrollment-tokens").await.json();
    let id = listed[0]["id"].as_str().expect("token id").to_owned();
    let revoked = env
        .http
        .delete(&format!("/api/v1/enrollment-tokens/{id}"))
        .await;
    assert_eq!(revoked.status, StatusCode::NO_CONTENT);
    let err = env
        .enroll_with(&secret, "probe-c")
        .await
        .err()
        .expect("revoked token is refused");
    assert_eq!(err.code(), Code::Unauthenticated, "{err}");

    // Expired.
    let secret = env.token(5).await;
    sqlx::query("UPDATE enrollment_tokens SET expires_at = now() - interval '1 minute' WHERE uses = 0 AND NOT revoked")
        .execute(env.pool())
        .await
        .expect("expire tokens");
    let err = env
        .enroll_with(&secret, "probe-d")
        .await
        .err()
        .expect("expired token is refused");
    assert_eq!(err.code(), Code::Unauthenticated, "{err}");

    let agents = env.http.get("/api/v1/agents").await.json();
    assert_eq!(
        agents.as_array().map(Vec::len),
        Some(1),
        "only the valid enrollment created an agent"
    );
    env.finish().await;
}

#[tokio::test]
async fn enrollment_rejects_bad_csr_without_burning_the_token() {
    let env = Env::start().await;
    env.login().await;
    let secret = env.token(1).await;
    let mut client = AgentServiceClient::new(env.channel(None).await);

    let err = client
        .enroll(enroll_request(&secret, "garbage".into()))
        .await
        .expect_err("garbage CSR");
    assert_eq!(err.code(), Code::InvalidArgument, "{err}");

    // A P-384 key is well-formed but not accepted by the CA.
    let p384 = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("p384");
    let err = client
        .enroll(enroll_request(&secret, common::csr_pem(&p384)))
        .await
        .expect_err("P-384 CSR");
    assert_eq!(err.code(), Code::InvalidArgument, "{err}");

    let tokens = env.http.get("/api/v1/enrollment-tokens").await.json();
    assert_eq!(
        tokens[0]["uses"], 0,
        "invalid CSRs do not consume the token"
    );
    env.enroll_with(&secret, "probe")
        .await
        .expect("token still usable");
    env.finish().await;
}

#[tokio::test]
async fn session_requires_a_valid_client_certificate() {
    let env = Env::start().await;
    env.login().await;
    let agent = env.enroll("probe-1").await;

    // No client certificate at all: TLS succeeds (Enroll needs that) but
    // Session is refused.
    let refused = AgentSession::open(env.channel(None).await, "probe-1", 0, 1).await;
    match refused {
        Err(status) => assert_eq!(status.code(), Code::PermissionDenied, "{status}"),
        Ok(mut s) => {
            let status = s.closed().await.expect("stream fails");
            assert_eq!(status.code(), Code::PermissionDenied, "{status}");
        }
    }

    // A self-signed certificate that claims the agent's identity.
    let forged_key = new_key();
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
    params.distinguished_name.push(DnType::CommonName, "forged");
    params.subject_alt_names.push(SanType::URI(
        format!("urn:mtrapp:agent:{}", agent.id)
            .try_into()
            .expect("uri"),
    ));
    let forged_cert = params.self_signed(&forged_key).expect("self-signed");
    let forged = Agent {
        id: agent.id,
        cert_pem: forged_cert.pem(),
        key: forged_key,
    };
    assert!(session_refused(&env, &forged).await, "foreign certificate");

    // The genuine certificate still works.
    let mut ok = agent.session(&env).await.expect("session");
    assert_eq!(ok.expect_welcome().await.agent_id, agent.id.to_string());
    env.finish().await;
}

#[tokio::test]
async fn session_refuses_unknown_disabled_and_superseded_identities() {
    let env = Env::start().await;
    env.login().await;
    let agent = env.enroll("probe-1").await;
    let http = &env.http;

    // Disabled agents cannot connect.
    let patched = http
        .patch(
            &format!("/api/v1/agents/{}", agent.id),
            &json!({"status": "disabled"}),
        )
        .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.text());
    assert!(session_refused(&env, &agent).await, "disabled agent");
    let patched = http
        .patch(
            &format!("/api/v1/agents/{}", agent.id),
            &json!({"status": "active"}),
        )
        .await;
    assert_eq!(patched.status, StatusCode::OK);
    let mut s = agent
        .session(&env)
        .await
        .expect("re-enabled agent connects");
    s.expect_welcome().await;
    drop(s);

    // Deleted agents cannot connect.
    let deleted = http.delete(&format!("/api/v1/agents/{}", agent.id)).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert!(session_refused(&env, &agent).await, "deleted agent");
    env.finish().await;
}

#[tokio::test]
async fn certificate_serial_must_match_the_stored_one() {
    let env = Env::start().await;
    env.login().await;
    let agent = env.enroll("probe-1").await;

    // Re-issue a certificate for the same agent behind the certificate's back:
    // the stored serial changes, so the original certificate is stale.
    sqlx::query("UPDATE agents SET cert_serial = 'deadbeef' WHERE id = $1")
        .bind(agent.id)
        .execute(env.pool())
        .await
        .expect("change serial");
    assert!(session_refused(&env, &agent).await, "wrong serial");
    env.finish().await;
}

#[tokio::test]
async fn csrf_header_is_required_for_unsafe_methods() {
    let env = Env::start().await;
    env.login().await;
    let http = &env.http;

    let r = http
        .post_without_header("/api/v1/targets", &json!({"host": "1.1.1.1"}))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.error_code(), "forbidden");

    let created = http
        .post("/api/v1/targets", &json!({"host": "1.1.1.1"}))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let id = created.json()["id"].as_str().expect("id").to_owned();

    let r = http
        .delete_without_header(&format!("/api/v1/targets/{id}"))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        http.get(&format!("/api/v1/targets/{id}")).await.status,
        StatusCode::OK,
        "target survived the forged delete"
    );

    let r = http
        .post_without_header(
            "/api/v1/auth/login",
            &json!({"username": "admin", "password": common::ADMIN_PASSWORD}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "login needs the header too"
    );

    // Safe methods do not.
    assert_eq!(http.get("/api/v1/targets").await.status, StatusCode::OK);
    env.finish().await;
}

#[tokio::test]
async fn login_is_rate_limited() {
    let env = Env::start().await;
    let bad = json!({"username": "admin", "password": "wrong"});
    for attempt in 1..=10 {
        let r = env.http.post("/api/v1/auth/login", &bad).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "attempt {attempt}");
        assert_eq!(r.error_code(), "invalid_credentials");
    }
    let r = env.http.post("/api/v1/auth/login", &bad).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text());
    assert_eq!(r.error_code(), "rate_limited");

    // Even the right password is refused while limited.
    let good = json!({"username": "admin", "password": common::ADMIN_PASSWORD});
    let r = env.http.post("/api/v1/auth/login", &good).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    env.finish().await;
}

#[tokio::test]
async fn rest_requires_a_session_except_public_endpoints() {
    let env = Env::start().await;
    let http = &env.http;

    for path in [
        "/api/v1/auth/me",
        "/api/v1/agents",
        "/api/v1/targets",
        "/api/v1/settings",
        "/api/v1/overview",
        "/api/v1/enrollment-tokens",
        "/api/v1/route-changes",
        "/api/v1/events",
    ] {
        let r = http.get(path).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(r.error_code(), "unauthorized", "{path}");
    }
    let r = http
        .post("/api/v1/targets", &json!({"host": "1.1.1.1"}))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    for path in ["/healthz", "/api/v1/healthz", "/api/v1/ca.pem"] {
        assert_eq!(http.get(path).await.status, StatusCode::OK, "{path}");
    }
    let ca = http.get("/api/v1/ca.pem").await;
    assert_eq!(
        ca.headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/x-pem-file")
    );

    // After logout the cookie no longer works.
    env.login().await;
    assert_eq!(http.get("/api/v1/agents").await.status, StatusCode::OK);
    let out = http.post("/api/v1/auth/logout", &json!({})).await;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
    assert_eq!(
        http.get("/api/v1/agents").await.status,
        StatusCode::UNAUTHORIZED
    );
    env.finish().await;
}

#[tokio::test]
async fn request_validation_uses_the_error_envelope() {
    let env = Env::start().await;
    env.login().await;
    let http = &env.http;

    let r = http.post("/api/v1/targets", &json!({"host": ""})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.error_code(), "invalid_input");

    let r = http
        .post("/api/v1/targets", &json!({"nonsense": true}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "missing host");
    assert_eq!(r.error_code(), "invalid_input");

    let r = http
        .post("/api/v1/targets", &json!({"host": "10.0.0.1"}))
        .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "private address: {}",
        r.text()
    );
    assert_eq!(r.error_code(), "invalid_input");

    let r = http
        .post(
            "/api/v1/targets",
            &json!({"host": "1.1.1.1", "protocol": "icmp", "port": 80}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "icmp with port");

    let r = http
        .post(
            "/api/v1/targets",
            &json!({"host": "1.1.1.1", "all_agents": false, "agent_ids": [Uuid::new_v4()]}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "unknown agent in assignment"
    );

    let r = http
        .post(
            "/api/v1/enrollment-tokens",
            &json!({"name": "x", "max_uses": 0}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "max_uses 0");
    let r = http
        .post(
            "/api/v1/enrollment-tokens",
            &json!({"name": "x", "ttl_hours": 721}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "ttl too large");

    let missing = Uuid::new_v4();
    for path in [
        format!("/api/v1/agents/{missing}"),
        format!("/api/v1/targets/{missing}"),
    ] {
        let r = http.get(&path).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(r.error_code(), "not_found");
    }
    let r = http.get("/api/v1/agents/not-a-uuid").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.error_code(), "invalid_input");

    // Ad-hoc against an unknown agent: reported per agent, not as a failure.
    let r = http
        .post(
            "/api/v1/mtr",
            &json!({"host": "1.1.1.1", "agent_ids": [missing]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let sessions = r.json();
    assert!(
        sessions["sessions"][0]["session_id"].is_null(),
        "{sessions}"
    );
    assert_eq!(sessions["sessions"][0]["error"], "agent not found");

    // Unknown API paths are 404s rather than the SPA.
    let r = http.get("/api/v1/nope").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    env.finish().await;
}
