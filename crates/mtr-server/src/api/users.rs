//! User management (admins only). Passwords are generated here and returned
//! exactly once; users are disabled, never deleted.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::{J, P};
use crate::GENERATED_PASSWORD_BYTES;
use crate::db::audit::{self, Action, Actor};
use crate::db::users::{self, Role, UpdateOutcome, UserRow};
use crate::error::{ApiError, ApiResult};
use crate::password;
use crate::state::AppState;

const MAX_USERNAME: usize = 64;

#[derive(Deserialize)]
pub(super) struct NewUser {
    username: String,
    role: Role,
}

#[derive(Deserialize)]
pub(super) struct UserPatch {
    role: Option<Role>,
    disabled: Option<bool>,
}

#[derive(Serialize)]
pub(super) struct NewUserResponse {
    user: UserRow,
    password: String,
}

#[derive(Serialize)]
pub(super) struct PasswordResponse {
    password: String,
}

fn validate_username(name: &str) -> ApiResult<&str> {
    let name = name.trim();
    let valid = (1..=MAX_USERNAME).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'));
    valid.then_some(name).ok_or_else(|| {
        ApiError::invalid("username must be 1..=64 letters, digits, '.', '_', '-' or '@'")
    })
}

/// A new random password and its hash.
async fn generate_password() -> ApiResult<(String, String)> {
    let password = password::random_token(GENERATED_PASSWORD_BYTES);
    let hash = password::hash(password.clone())
        .await
        .map_err(ApiError::internal)?;
    Ok((password, hash))
}

/// `GET /users`.
pub(super) async fn list(State(state): State<AppState>) -> ApiResult<Json<Vec<UserRow>>> {
    Ok(Json(users::list(&state.pool).await?))
}

/// `POST /users`. The password is returned exactly once.
pub(super) async fn create(
    State(state): State<AppState>,
    actor: Actor,
    J(req): J<NewUser>,
) -> ApiResult<(StatusCode, Json<NewUserResponse>)> {
    let username = validate_username(&req.username)?;
    let (password, hash) = generate_password().await?;
    let mut tx = state.pool.begin().await?;
    let user = users::create(&mut tx, Uuid::new_v4(), username, &hash, req.role)
        .await?
        .ok_or_else(|| ApiError::Conflict(format!("the username '{username}' is taken")))?;
    let subject = Some((user.id, user.username.as_str()));
    let details = json!({"role": user.role});
    audit::commit(tx, &actor, Action::UserCreated, subject, details).await?;
    Ok((
        StatusCode::CREATED,
        Json(NewUserResponse { user, password }),
    ))
}

/// `PATCH /users/{id}`: changes the role, disables or enables. A new role
/// applies from the user's next request; disabling ends all sessions.
pub(super) async fn patch(
    State(state): State<AppState>,
    actor: Actor,
    P(id): P<Uuid>,
    J(req): J<UserPatch>,
) -> ApiResult<Json<UserRow>> {
    let mut tx = state.pool.begin().await?;
    match users::update(&mut tx, id, req.role, req.disabled).await? {
        UpdateOutcome::NotFound => Err(ApiError::not_found("user")),
        UpdateOutcome::LastAdmin => Err(ApiError::Conflict(
            "this is the last active admin; make someone else an admin first".to_owned(),
        )),
        UpdateOutcome::Updated {
            before,
            user,
            ended,
        } => {
            let subject = Some((id, user.username.as_str()));
            audit::commit_change(tx, &actor, Action::UserUpdated, subject, &before, &user).await?;
            for hash in &ended {
                state.session_watch.end(hash);
            }
            Ok(Json(user))
        }
    }
}

/// `POST /users/{id}/password`: replaces the password with a random one,
/// returned exactly once, and ends the user's sessions.
pub(super) async fn reset_password(
    State(state): State<AppState>,
    actor: Actor,
    P(id): P<Uuid>,
) -> ApiResult<Json<PasswordResponse>> {
    if actor.id == Some(id) {
        return Err(ApiError::invalid(
            "use the password change to replace your own password",
        ));
    }
    let (password, hash) = generate_password().await?;
    let mut tx = state.pool.begin().await?;
    let missing = || ApiError::not_found("user");
    let username = users::username(&mut tx, id).await?.ok_or_else(missing)?;
    let ended = users::reset_password(&mut tx, id, &hash)
        .await?
        .ok_or_else(missing)?;
    let subject = Some((id, username.as_str()));
    audit::commit(tx, &actor, Action::PasswordReset, subject, json!({})).await?;
    for hash in &ended {
        state.session_watch.end(hash);
    }
    Ok(Json(PasswordResponse { password }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames_are_plain_and_bounded() {
        assert_eq!(validate_username(" jo.doe@x ").expect("valid"), "jo.doe@x");
        for bad in ["", "  ", "a b", "a/b", "zoë", "a\u{0}", &"x".repeat(65)] {
            assert!(validate_username(bad).is_err(), "{bad:?}");
        }
    }
}
