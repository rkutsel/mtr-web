//! Startup safety: a lost CA must not silently orphan enrolled agents
//! and the generated bootstrap password goes to a private file. A database
//! migrated by a newer server is used only when it says that is safe. Also
//! the `reset-password` command.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;

use common::{ADMIN_PASSWORD, TestDb};
use mtr_server::{Config, Server};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

fn config(db: &TestDb, dir: &Path, extra: &[&str], with_password: bool) -> Config {
    let mut args: Vec<String> = vec![
        "--database-url".into(),
        db.url.clone(),
        "--http-addr".into(),
        "127.0.0.1:0".into(),
        "--grpc-addr".into(),
        "127.0.0.1:0".into(),
        "--data-dir".into(),
        dir.display().to_string(),
    ];
    if with_password {
        args.extend(["--admin-password".into(), ADMIN_PASSWORD.into()]);
    }
    args.extend(extra.iter().map(|s| (*s).to_owned()));
    Config::try_from_args(args).expect("config")
}

async fn enrolled_agent_row(db: &TestDb) {
    let mut conn = PgConnection::connect(&db.url).await.expect("connect");
    sqlx::query(
        "INSERT INTO agents (id, name, hostname, cert_serial, cert_not_after)
         VALUES ($1, 'old', 'old', 'aa', now() + interval '1 day')",
    )
    .bind(Uuid::new_v4())
    .execute(&mut conn)
    .await
    .expect("insert agent");
    let _ = conn.close().await;
}

#[tokio::test]
async fn missing_ca_with_enrolled_agents_refuses_to_start() {
    let db = TestDb::create().await;
    let first_dir = tempfile::tempdir().expect("tempdir");
    // The first start creates the schema and a CA.
    let server = Server::start(config(&db, first_dir.path(), &[], true))
        .await
        .expect("first start");
    server.shutdown().await;
    enrolled_agent_row(&db).await;

    // A fresh data directory: the CA is gone.
    let lost = tempfile::tempdir().expect("tempdir");
    let err = Server::start(config(&db, lost.path(), &[], true))
        .await
        .err()
        .expect("start must fail");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("CA files missing but 1 agents are enrolled")
            && msg.contains("MTR_CA_REGENERATE=true"),
        "{msg}"
    );
    assert!(
        !lost.path().join("ca").exists(),
        "no new CA may be written on refusal"
    );

    // The original directory (CA restored from backup) starts fine.
    let server = Server::start(config(&db, first_dir.path(), &[], true))
        .await
        .expect("restored CA starts");
    server.shutdown().await;

    // Explicit regeneration is allowed.
    let server = Server::start(config(&db, lost.path(), &["--ca-regenerate", "true"], true))
        .await
        .expect("regenerate starts");
    server.shutdown().await;
}

/// Runs one statement on the test database.
async fn exec(db: &TestDb, sql: &'static str) {
    let mut conn = PgConnection::connect(&db.url).await.expect("connect");
    sqlx::query(sql).execute(&mut conn).await.expect(sql);
    let _ = conn.close().await;
}

/// Rolling back to this server after a newer one migrated the database.
#[tokio::test]
async fn a_newer_database_is_used_only_when_it_allows_this_server() {
    let db = TestDb::create().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let start = || Server::start(config(&db, dir.path(), &[], true));
    start().await.expect("first start").shutdown().await;

    // A newer server added a column and left the minimum alone.
    exec(&db, "ALTER TABLE users ADD COLUMN added_later TEXT").await;
    exec(
        &db,
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
         VALUES (9999, 'from a newer server', true, '\\x00', 0)",
    )
    .await;
    let server = start().await.expect("a safe newer database starts");
    assert!(login_works(server.http_addr().port(), ADMIN_PASSWORD).await);
    server.shutdown().await;

    // A newer server changed something this one would ignore.
    exec(&db, "UPDATE schema_compat SET min_server_migration = 9999").await;
    let err = start().await.err().expect("start must fail");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("needs a newer mtr-server (migration 9999 or later"),
        "{msg}"
    );

    // No answer is not a yes.
    exec(&db, "DELETE FROM schema_compat").await;
    let err = start().await.err().expect("start must fail");
    assert!(format!("{err:#}").contains("schema_compat is empty"));
}

#[tokio::test]
async fn missing_ca_without_agents_starts_normally() {
    let db = TestDb::create().await;
    let first = tempfile::tempdir().expect("tempdir");
    Server::start(config(&db, first.path(), &[], true))
        .await
        .expect("first start")
        .shutdown()
        .await;
    let fresh = tempfile::tempdir().expect("tempdir");
    Server::start(config(&db, fresh.path(), &[], true))
        .await
        .expect("no agents: a new CA is fine")
        .shutdown()
        .await;
}

#[cfg(unix)]
#[tokio::test]
async fn generated_admin_password_goes_to_a_private_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let db = TestDb::create().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("admin-password.txt");
    let server = Server::start(config(&db, dir.path(), &[], false))
        .await
        .expect("start");
    let port = server.http_addr().port();

    let content = std::fs::read_to_string(&path).expect("password file");
    assert!(content.ends_with('\n'));
    let password = content.trim_end_matches('\n').to_owned();
    assert!(password.len() >= 20, "{} chars", password.len());
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // The file holds the real password.
    let http = login_works(port, &password).await;
    assert!(http, "the written password logs in");
    server.shutdown().await;

    // A restart never overwrites it (the admin exists already).
    std::fs::write(&path, "kept\n").unwrap();
    Server::start(config(&db, dir.path(), &[], false))
        .await
        .expect("restart")
        .shutdown()
        .await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "kept\n");
}

#[cfg(unix)]
#[tokio::test]
async fn an_explicit_password_writes_no_file() {
    let db = TestDb::create().await;
    let dir = tempfile::tempdir().expect("tempdir");
    Server::start(config(&db, dir.path(), &[], true))
        .await
        .expect("start")
        .shutdown()
        .await;
    assert!(!dir.path().join("admin-password.txt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn an_existing_password_file_is_never_overwritten() {
    let db = TestDb::create().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("admin-password.txt");
    std::fs::write(&path, "precious\n").unwrap();
    // The write fails (create_new); startup still succeeds and keeps the file.
    Server::start(config(&db, dir.path(), &[], false))
        .await
        .expect("start")
        .shutdown()
        .await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "precious\n");
}

/// Runs `mtr-server reset-password` against the database of a test server.
fn run_reset(db: &TestDb, extra: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_mtr-server"))
        .env("MTR_DATABASE_URL", &db.url)
        .arg("reset-password")
        .args(extra)
        .output()
        .expect("run mtr-server")
}

#[tokio::test]
async fn reset_password_replaces_a_lost_password_while_the_server_runs() {
    let db = TestDb::create().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let server = Server::start(config(&db, dir.path(), &[], true))
        .await
        .expect("start");
    let port = server.http_addr().port();
    let browser = common::Http::new(port);
    let login = serde_json::json!({"username": "admin", "password": ADMIN_PASSWORD});
    let r = browser.post("/api/v1/auth/login", &login).await;
    assert_eq!(r.status, hyper::StatusCode::OK);

    // An unknown user changes nothing and prints nothing on stdout.
    let out = run_reset(&db, &["--username", "nobody"]);
    assert!(!out.status.success() && out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("there is no user 'nobody'"), "{stderr}");
    let me = browser.get("/api/v1/auth/me").await;
    assert_eq!(me.status, hyper::StatusCode::OK);

    let out = run_reset(&db, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("1 sessions ended"), "{stderr}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let password = stdout.trim_end();
    assert!(password.len() >= 20 && !password.contains(char::is_whitespace));
    assert!(!stderr.contains(password));

    let me = browser.get("/api/v1/auth/me").await;
    assert_eq!(me.status, hyper::StatusCode::UNAUTHORIZED);
    assert!(!login_works(port, ADMIN_PASSWORD).await);
    assert!(login_works(port, password).await);
    server.shutdown().await;
}

/// Logs in as the bootstrap admin; whether it worked.
async fn login_works(port: u16, password: &str) -> bool {
    let http = common::Http::new(port);
    let r = http
        .post(
            "/api/v1/auth/login",
            &serde_json::json!({"username": "admin", "password": password}),
        )
        .await;
    r.status == hyper::StatusCode::OK
}
