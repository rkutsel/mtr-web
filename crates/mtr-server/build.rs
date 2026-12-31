//! Re-runs the build when the embedded web UI changes, so `rust-embed` picks
//! up a fresh `web/dist` (it may also be absent, see `src/web.rs`), and when a
//! migration is added, so `sqlx::migrate!` embeds it.

fn main() {
    println!("cargo:rerun-if-changed=../../web/dist");
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=build.rs");
}
