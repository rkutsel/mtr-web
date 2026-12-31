//! Shared helpers of the integration tests: a throw-away database per test,
//! an in-process server, a small HTTP/SSE client and a fake agent that speaks
//! the real gRPC protocol over mTLS.
#![allow(dead_code)] // each test binary uses a different subset

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Method, Request, StatusCode, header};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use mtr_proto::v1 as pb;
use mtr_proto::v1::agent_service_client::AgentServiceClient;
use mtr_server::{Config, Server};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Streaming;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use uuid::Uuid;

/// Password of the bootstrap admin of every test server.
pub const ADMIN_PASSWORD: &str = "correct horse battery staple";
/// How long tests wait for something that must happen.
pub const WAIT: Duration = Duration::from_secs(10);

/// Base URL of the Postgres server used for tests.
fn base_url() -> String {
    std::env::var("MTR_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://mtr:mtr@localhost:5433/mtr".to_owned())
}

/// Splits `postgres://user:pw@host:port/db?query` into the part before the
/// database name and the query string (with its `?`).
fn split_url(url: &str) -> (String, String) {
    let (without_query, query) = match url.split_once('?') {
        Some((head, q)) => (head, format!("?{q}")),
        None => (url, String::new()),
    };
    let prefix = without_query
        .rsplit_once('/')
        .map_or(without_query, |(head, _)| head);
    (prefix.to_owned(), query)
}

/// A uniquely named database that is dropped when the value goes away.
pub struct TestDb {
    name: String,
    admin_url: String,
    pub url: String,
}

impl TestDb {
    pub async fn create() -> Self {
        let admin_url = base_url();
        let (prefix, query) = split_url(&admin_url);
        let name = format!("mtr_test_{}", Uuid::new_v4().simple());
        let mut conn = PgConnection::connect(&admin_url)
            .await
            .expect("connect to the test Postgres (set MTR_TEST_DATABASE_URL)");
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .execute(&mut conn)
            .await
            .expect("create the test database");
        let _ = conn.close().await;
        Self {
            url: format!("{prefix}/{name}{query}"),
            name,
            admin_url,
        }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let name = self.name.clone();
        let admin_url = self.admin_url.clone();
        // A dedicated thread and runtime: this also works while a test is
        // unwinding or when the test runtime is shutting down.
        let cleanup = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async {
                if let Ok(mut conn) = PgConnection::connect(&admin_url).await {
                    let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                        "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
                    )))
                    .execute(&mut conn)
                    .await;
                    let _ = conn.close().await;
                }
            });
        });
        let _ = cleanup.join();
    }
}

/// A running server with its own database and data directory.
pub struct Env {
    pub server: Option<Server>,
    pub http: Http,
    pub grpc_port: u16,
    pub ca_pem: String,
    _dir: tempfile::TempDir,
    // Declared last: dropped after the server has released its connections.
    _db: TestDb,
}

impl Env {
    pub async fn start() -> Self {
        Self::start_with(&[]).await
    }

    pub async fn start_with(extra: &[&str]) -> Self {
        let db = TestDb::create().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let mut args: Vec<String> = vec![
            "--database-url".into(),
            db.url.clone(),
            "--http-addr".into(),
            "127.0.0.1:0".into(),
            "--grpc-addr".into(),
            "127.0.0.1:0".into(),
            "--data-dir".into(),
            dir.path().display().to_string(),
            "--admin-password".into(),
            ADMIN_PASSWORD.into(),
        ];
        args.extend(extra.iter().map(|s| (*s).to_owned()));
        let config = Config::try_from_args(args).expect("config");
        let server = Server::start(config).await.expect("server starts");
        let http = Http::new(server.http_addr().port());
        Self {
            grpc_port: server.grpc_addr().port(),
            ca_pem: server.ca_pem().to_owned(),
            server: Some(server),
            http,
            _dir: dir,
            _db: db,
        }
    }

    pub fn pool(&self) -> &sqlx::PgPool {
        self.server.as_ref().expect("server running").pool()
    }

    /// The pool used by gRPC ingest and background work.
    pub fn ingest_pool(&self) -> &sqlx::PgPool {
        self.server.as_ref().expect("server running").ingest_pool()
    }

    /// Logs in as the admin.
    pub async fn login(&self) {
        let r = self
            .http
            .post(
                "/api/v1/auth/login",
                &json!({"username": "admin", "password": ADMIN_PASSWORD}),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "login: {}", r.text());
    }

    /// Creates an enrollment token and returns its secret.
    pub async fn token(&self, max_uses: u32) -> String {
        let r = self
            .http
            .post(
                "/api/v1/enrollment-tokens",
                &json!({"name": "test", "ttl_hours": 1, "max_uses": max_uses}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "token: {}", r.text());
        r.json()["secret"].as_str().expect("secret").to_owned()
    }

    /// Enrolls a fake agent with a fresh token.
    pub async fn enroll(&self, hostname: &str) -> Agent {
        let secret = self.token(1).await;
        self.enroll_with(&secret, hostname)
            .await
            .expect("enrollment succeeds")
    }

    pub async fn enroll_with(&self, secret: &str, hostname: &str) -> Result<Agent, tonic::Status> {
        let key = new_key();
        let csr = csr_pem(&key);
        let mut client = AgentServiceClient::new(self.channel(None).await);
        let resp = client
            .enroll(pb::EnrollRequest {
                token: secret.to_owned(),
                csr_pem: csr,
                info: Some(info(hostname)),
            })
            .await?
            .into_inner();
        Ok(Agent {
            id: resp.agent_id.parse().expect("agent id is a uuid"),
            cert_pem: resp.cert_pem,
            key,
        })
    }

    /// A gRPC channel with server-side TLS and, optionally, a client identity.
    pub async fn channel(&self, identity: Option<(&str, &str)>) -> Channel {
        self.try_channel(identity).await.expect("gRPC channel")
    }

    pub async fn try_channel(
        &self,
        identity: Option<(&str, &str)>,
    ) -> Result<Channel, tonic::transport::Error> {
        self.channel_trusting(&self.ca_pem, identity).await
    }

    /// Like [`Env::try_channel`] but trusting an arbitrary CA.
    pub async fn channel_trusting(
        &self,
        ca_pem: &str,
        identity: Option<(&str, &str)>,
    ) -> Result<Channel, tonic::transport::Error> {
        let mut tls = ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(ca_pem))
            .domain_name("localhost");
        if let Some((cert, key)) = identity {
            tls = tls.identity(Identity::from_pem(cert, key));
        }
        Endpoint::from_shared(format!("https://127.0.0.1:{}", self.grpc_port))
            .expect("endpoint")
            .tls_config(tls)?
            .connect_timeout(WAIT)
            .connect()
            .await
    }

    /// Stops the server and drops the database.
    pub async fn finish(mut self) {
        if let Some(server) = self.server.take() {
            server.shutdown().await;
        }
    }
}

pub fn info(hostname: &str) -> pb::AgentInfo {
    pb::AgentInfo {
        hostname: hostname.to_owned(),
        version: "0.0.0-test".into(),
        os: "linux".into(),
        arch: "x86_64".into(),
        region_hint: "lab".into(),
    }
}

/// A fresh ECDSA P-256 key, the only kind the CA accepts.
pub fn new_key() -> rcgen::KeyPair {
    rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("generate key")
}

/// A PKCS#10 request for `key`.
pub fn csr_pem(key: &rcgen::KeyPair) -> String {
    rcgen::CertificateParams::new(Vec::<String>::new())
        .expect("params")
        .serialize_request(key)
        .expect("csr")
        .pem()
        .expect("csr pem")
}

/// An enrolled fake agent.
pub struct Agent {
    pub id: Uuid,
    pub cert_pem: String,
    pub key: rcgen::KeyPair,
}

impl Agent {
    /// Opens a `Session` and sends `Hello`.
    pub async fn session(&self, env: &Env) -> Result<AgentSession, tonic::Status> {
        self.session_at(env, 0, 1).await
    }

    pub async fn session_at(
        &self,
        env: &Env,
        config_version: u64,
        next_seq: u64,
    ) -> Result<AgentSession, tonic::Status> {
        let key_pem = self.key.serialize_pem();
        let channel = env
            .try_channel(Some((&self.cert_pem, &key_pem)))
            .await
            .map_err(|e| tonic::Status::unavailable(format!("connect: {e}")))?;
        AgentSession::open(channel, "probe-1", config_version, next_seq).await
    }
}

/// The agent side of an open `Session` stream.
pub struct AgentSession {
    tx: mpsc::Sender<pb::AgentMessage>,
    rx: Streaming<pb::ServerMessage>,
}

impl AgentSession {
    pub async fn open(
        channel: Channel,
        hostname: &str,
        config_version: u64,
        next_seq: u64,
    ) -> Result<Self, tonic::Status> {
        let (tx, rx) = mpsc::channel(32);
        tx.send(pb::AgentMessage {
            msg: Some(pb::agent_message::Msg::Hello(pb::Hello {
                info: Some(info(hostname)),
                config_version,
                next_seq,
            })),
        })
        .await
        .expect("queue hello");
        let mut client = AgentServiceClient::new(channel);
        let mut inbound = client.session(ReceiverStream::new(rx)).await?.into_inner();
        // The server may also reject the stream with the first read.
        let _ = &mut inbound;
        Ok(Self { tx, rx: inbound })
    }

    pub async fn send(&self, msg: pb::agent_message::Msg) {
        self.tx
            .send(pb::AgentMessage { msg: Some(msg) })
            .await
            .expect("session open for sending");
    }

    /// Like [`send`](Self::send) but reports a closed stream instead of panicking.
    pub async fn try_send(&self, msg: pb::agent_message::Msg) -> bool {
        self.tx
            .send(pb::AgentMessage { msg: Some(msg) })
            .await
            .is_ok()
    }

    /// The next server message; `Ok(None)` when the stream ended.
    pub async fn next(&mut self) -> Result<Option<pb::server_message::Msg>, tonic::Status> {
        match tokio::time::timeout(WAIT, self.rx.message()).await {
            Ok(Ok(Some(m))) => Ok(m.msg),
            Ok(Ok(None)) => Ok(None),
            Ok(Err(status)) => Err(status),
            Err(_) => panic!("timed out waiting for a server message"),
        }
    }

    pub async fn expect_welcome(&mut self) -> pb::Welcome {
        match self.next().await.expect("stream ok") {
            Some(pb::server_message::Msg::Welcome(w)) => w,
            other => panic!("expected Welcome, got {other:?}"),
        }
    }

    pub async fn expect_config(&mut self) -> pb::ConfigUpdate {
        match self.next().await.expect("stream ok") {
            Some(pb::server_message::Msg::ConfigUpdate(c)) => c,
            other => panic!("expected ConfigUpdate, got {other:?}"),
        }
    }

    /// Skips messages until `pick` extracts a value from one.
    pub async fn next_matching<T>(
        &mut self,
        what: &str,
        pick: impl Fn(pb::server_message::Msg) -> Result<T, pb::server_message::Msg>,
    ) -> T {
        loop {
            match self.next().await {
                Ok(Some(msg)) => {
                    if let Ok(v) = pick(msg) {
                        return v;
                    }
                }
                other => panic!("stream ended while waiting for {what}: {other:?}"),
            }
        }
    }

    /// Reads until the stream fails or ends; the error, if any.
    pub async fn closed(&mut self) -> Option<tonic::Status> {
        loop {
            match self.next().await {
                Ok(Some(_)) => {}
                Ok(None) => return None,
                Err(status) => return Some(status),
            }
        }
    }
}

/// Whether opening a session with this identity is refused, however the
/// refusal surfaces (TLS handshake, call status or first read).
pub async fn session_refused(env: &Env, agent: &Agent) -> bool {
    match agent.session(env).await {
        Err(_) => true,
        Ok(mut s) => matches!(tokio::time::timeout(WAIT, s.rx.message()).await, Ok(Err(_))),
    }
}

/// A buffered HTTP response.
pub struct Resp {
    pub status: StatusCode,
    pub headers: hyper::HeaderMap,
    pub body: Bytes,
}

impl Resp {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("response is not JSON ({e}): {}", self.text()))
    }

    /// The `error` code of an error envelope.
    pub fn error_code(&self) -> String {
        self.json()["error"].as_str().unwrap_or_default().to_owned()
    }
}

/// A minimal cookie-aware client of the REST API.
#[derive(Clone)]
pub struct Http {
    port: u16,
    client: Client<HttpConnector, Full<Bytes>>,
    cookie: Arc<Mutex<Option<String>>>,
}

impl Http {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            client: Client::builder(TokioExecutor::new()).build_http(),
            cookie: Arc::default(),
        }
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        csrf: bool,
    ) -> Request<Full<Bytes>> {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("http://127.0.0.1:{}{path}", self.port));
        if csrf {
            builder = builder.header("x-mtr-client", "web");
        }
        if let Some(cookie) = self.cookie.lock().expect("cookie lock").clone() {
            builder = builder.header(header::COOKIE, cookie);
        }
        let payload = match body {
            Some(v) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Bytes::from(serde_json::to_vec(v).expect("serialise body"))
            }
            None => Bytes::new(),
        };
        builder.body(Full::new(payload)).expect("request")
    }

    async fn send(&self, req: Request<Full<Bytes>>) -> Resp {
        let resp = tokio::time::timeout(WAIT * 2, self.client.request(req))
            .await
            .expect("request timed out")
            .expect("request failed");
        let (parts, body) = resp.into_parts();
        let body = body.collect().await.expect("body").to_bytes();
        // Follow Set-Cookie so that the jar behaves like a browser's.
        for value in parts.headers.get_all(header::SET_COOKIE) {
            if let Ok(s) = value.to_str()
                && let Some(pair) = s.split(';').next()
            {
                let mut jar = self.cookie.lock().expect("cookie lock");
                if let Some((_, v)) = pair.split_once('=') {
                    *jar = if v.is_empty() {
                        None
                    } else {
                        Some(pair.to_owned())
                    };
                }
            }
        }
        Resp {
            status: parts.status,
            headers: parts.headers,
            body,
        }
    }

    pub async fn get(&self, path: &str) -> Resp {
        self.send(self.request(Method::GET, path, None, false))
            .await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Resp {
        self.send(self.request(Method::POST, path, Some(body), true))
            .await
    }

    /// A GET with extra request headers.
    pub async fn get_with(&self, path: &str, headers: &[(&str, &str)]) -> Resp {
        let mut req = self.request(Method::GET, path, None, false);
        add_headers(&mut req, headers);
        self.send(req).await
    }

    /// A POST with extra request headers.
    pub async fn post_with(&self, path: &str, body: &Value, headers: &[(&str, &str)]) -> Resp {
        let mut req = self.request(Method::POST, path, Some(body), true);
        add_headers(&mut req, headers);
        self.send(req).await
    }

    /// A POST without the CSRF header.
    pub async fn post_without_header(&self, path: &str, body: &Value) -> Resp {
        self.send(self.request(Method::POST, path, Some(body), false))
            .await
    }

    pub async fn put(&self, path: &str, body: &Value) -> Resp {
        self.send(self.request(Method::PUT, path, Some(body), true))
            .await
    }

    pub async fn patch(&self, path: &str, body: &Value) -> Resp {
        self.send(self.request(Method::PATCH, path, Some(body), true))
            .await
    }

    pub async fn delete(&self, path: &str) -> Resp {
        self.send(self.request(Method::DELETE, path, None, true))
            .await
    }

    /// A DELETE without the CSRF header.
    pub async fn delete_without_header(&self, path: &str) -> Resp {
        self.send(self.request(Method::DELETE, path, None, false))
            .await
    }

    /// Another client of the same server with its own cookie jar.
    pub fn other_browser(&self) -> Self {
        Self::new(self.port)
    }

    pub fn clear_cookie(&self) {
        *self.cookie.lock().expect("cookie lock") = None;
    }

    /// Opens a server-sent events stream.
    pub async fn sse(&self, path: &str) -> Sse {
        let resp = tokio::time::timeout(
            WAIT,
            self.client
                .request(self.request(Method::GET, path, None, false)),
        )
        .await
        .expect("SSE connect timed out")
        .expect("SSE connect failed");
        assert_eq!(resp.status(), StatusCode::OK, "SSE status");
        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            content_type.starts_with("text/event-stream"),
            "{content_type}"
        );
        Sse {
            body: resp.into_body(),
            buf: String::new(),
        }
    }
}

/// One parsed server-sent event.
#[derive(Debug)]
pub struct SseEvent {
    pub name: String,
    pub data: Value,
}

/// A server-sent events stream being read.
pub struct Sse {
    body: Incoming,
    buf: String,
}

impl Sse {
    /// The next event; `None` when the server ended the stream.
    pub async fn next(&mut self) -> Option<SseEvent> {
        loop {
            if let Some(end) = self.buf.find("\n\n") {
                let block: String = self.buf.drain(..end + 2).collect();
                if let Some(event) = parse_block(&block) {
                    return Some(event);
                }
                continue;
            }
            let frame = tokio::time::timeout(WAIT, self.body.frame())
                .await
                .expect("timed out waiting for an SSE event")?;
            let frame = frame.expect("SSE body error");
            if let Ok(data) = frame.into_data() {
                self.buf
                    .push_str(&String::from_utf8_lossy(&data).replace("\r\n", "\n"));
            }
        }
    }

    /// Skips events until one named `name` arrives.
    pub async fn wait_for(&mut self, name: &str) -> Value {
        loop {
            let event = self
                .next()
                .await
                .unwrap_or_else(|| panic!("stream ended while waiting for {name}"));
            if event.name == name {
                return event.data;
            }
        }
    }

    /// Skips events until `pred` accepts one named `name`.
    pub async fn wait_for_where(&mut self, name: &str, pred: impl Fn(&Value) -> bool) -> Value {
        loop {
            let data = self.wait_for(name).await;
            if pred(&data) {
                return data;
            }
        }
    }
}

fn parse_block(block: &str) -> Option<SseEvent> {
    let mut name = String::from("message");
    let mut data = String::new();
    let mut any = false;
    for line in block.lines() {
        if line.starts_with(':') {
            continue; // comment / keep-alive
        }
        if let Some(v) = line.strip_prefix("event:") {
            name = v.trim().to_owned();
            any = true;
        } else if let Some(v) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(v.strip_prefix(' ').unwrap_or(v));
            any = true;
        }
    }
    any.then(|| SseEvent {
        name,
        data: serde_json::from_str(&data).unwrap_or(Value::Null),
    })
}

/// Polls `check` until it returns `Some`, for up to [`WAIT`].
pub async fn eventually<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let Some(v) = check().await {
            return v;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn add_headers(req: &mut Request<Full<Bytes>>, headers: &[(&str, &str)]) {
    for (name, value) in headers {
        req.headers_mut().append(
            hyper::header::HeaderName::from_bytes(name.as_bytes()).expect("header name"),
            value.parse().expect("header value"),
        );
    }
}
