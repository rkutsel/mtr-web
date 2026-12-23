//! Argon2id password hashing for UI users.
//!
//! Hashing is CPU and memory hard, so the async wrappers run it on the
//! blocking pool.

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use std::time::Duration;
use tokio::sync::Semaphore;

/// Password verifications running at once. Each needs about 19 MiB and a CPU
/// core, and anyone who can reach the login endpoint can trigger one.
static VERIFY_SLOTS: Semaphore = Semaphore::const_new(4);
/// How long a verification waits for a slot.
const VERIFY_WAIT: Duration = Duration::from_secs(5);

/// Hashes `password` into a PHC string with a fresh random salt.
///
/// # Errors
/// Fails when the hasher rejects the input or the blocking task dies.
pub async fn hash(password: String) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || hash_blocking(&password)).await?
}

/// Verifies `password` against a PHC string. A malformed stored hash counts
/// as a mismatch (and is logged), never as an error for the caller. `None`
/// when too many verifications are running and no slot frees up in time.
pub async fn verify(password: String, phc: String) -> Option<bool> {
    let permit = tokio::time::timeout(VERIFY_WAIT, VERIFY_SLOTS.acquire())
        .await
        .ok()?
        .ok()?;
    let valid = tokio::task::spawn_blocking(move || {
        // Held by the work itself: a client that disconnects drops the
        // request, but not the hashing it started.
        let _permit = permit;
        verify_blocking(&password, &phc)
    })
    .await
    .unwrap_or(false);
    Some(valid)
}

fn hash_blocking(password: &str) -> anyhow::Result<String> {
    let hash: PasswordHash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow::anyhow!("hashing password: {e}"))?;
    Ok(hash.to_string())
}

fn verify_blocking(password: &str, phc: &str) -> bool {
    let parsed = match PasswordHash::new(phc) {
        Ok(p) => p,
        Err(err) => {
            tracing::error!(error = %err, "stored password hash is malformed");
            return false;
        }
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// A random URL-safe token with `bytes` bytes of entropy.
pub fn random_token(bytes: usize) -> String {
    use base64::Engine as _;
    let mut buf = vec![0u8; bytes];
    rand::fill(&mut buf[..]);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hash_and_verify_roundtrip() {
        let phc = hash("correct horse".into()).await.expect("hash");
        assert!(phc.starts_with("$argon2id$"));
        assert_eq!(
            verify("correct horse".into(), phc.clone()).await,
            Some(true)
        );
        assert_eq!(verify("wrong".into(), phc).await, Some(false));
    }

    #[tokio::test]
    async fn malformed_hash_is_a_mismatch() {
        assert_eq!(verify("x".into(), "not a hash".into()).await, Some(false));
    }

    #[test]
    fn tokens_are_unique_and_url_safe() {
        let a = random_token(32);
        let b = random_token(32);
        assert_ne!(a, b);
        assert_eq!(a.len(), 43);
        assert!(
            a.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
    }
}
