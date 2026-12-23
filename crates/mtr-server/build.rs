//! Re-runs the build when the embedded web UI changes, so `rust-embed` picks
//! up a fresh `web/dist` (it may also be absent, see `src/web.rs`).

fn main() {
    println!("cargo:rerun-if-changed=../../web/dist");
    println!("cargo:rerun-if-changed=build.rs");
}
