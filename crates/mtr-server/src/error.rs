//! REST error type: maps domain failures onto the `{"error", "message"}`
//! envelope and status codes from the contract.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// An error returned by a REST handler.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// `400 invalid_input`.
    #[error("{0}")]
    InvalidInput(String),
    /// `401 unauthorized`.
    #[error("{0}")]
    Unauthorized(String),
    /// `401 invalid_credentials` (login only).
    #[error("invalid username or password")]
    InvalidCredentials,
    /// `403 forbidden`.
    #[error("{0}")]
    Forbidden(String),
    /// `404 not_found`.
    #[error("{0}")]
    NotFound(String),
    /// `409 conflict`.
    #[error("{0}")]
    Conflict(String),
    /// `429 rate_limited`.
    #[error("{0}")]
    RateLimited(String),
    /// `503 agent_offline`.
    #[error("the agent is not connected")]
    AgentOffline,
    /// `503 busy`: a heavy query slot was not free in time, or the statement
    /// was cancelled by the statement timeout. Sent with `Retry-After: 2`.
    #[error("the server is busy, retry shortly")]
    Busy,
    /// `503 unavailable`: the database could not be reached. Sent with
    /// `Retry-After: 5`.
    #[error("the database is unavailable")]
    Unavailable,
    /// `504 agent_timeout`.
    #[error("the agent did not answer in time")]
    AgentTimeout,
    /// `500 internal`. The cause is logged, never sent to the client.
    #[error("internal error: {0}")]
    Internal(String),
}

/// Result alias for REST handlers.
pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    /// Shorthand for [`ApiError::InvalidInput`].
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::InvalidInput(msg.into())
    }

    /// Shorthand for [`ApiError::NotFound`].
    pub fn not_found(what: &str) -> Self {
        Self::NotFound(format!("{what} not found"))
    }

    /// Shorthand for [`ApiError::Internal`].
    pub fn internal(err: impl std::fmt::Display) -> Self {
        Self::Internal(err.to_string())
    }

    fn status(&self) -> StatusCode {
        match self {
            Self::InvalidInput(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) | Self::InvalidCredentials => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::RateLimited(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::AgentOffline | Self::Busy | Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::AgentTimeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn retry_after(&self) -> Option<&'static str> {
        match self {
            Self::Busy => Some("2"),
            Self::Unavailable => Some("5"),
            _ => None,
        }
    }

    fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "invalid_input",
            Self::Unauthorized(_) => "unauthorized",
            Self::InvalidCredentials => "invalid_credentials",
            Self::Forbidden(_) => "forbidden",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::RateLimited(_) => "rate_limited",
            Self::AgentOffline => "agent_offline",
            Self::Busy => "busy",
            Self::Unavailable => "unavailable",
            Self::AgentTimeout => "agent_timeout",
            Self::Internal(_) => "internal",
        }
    }
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a str,
    message: &'a str,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        let message = match &self {
            Self::Internal(cause) => {
                tracing::error!(error = %cause, "internal error while handling request");
                "internal server error".to_owned()
            }
            other => other.to_string(),
        };
        let body = ErrorBody {
            error: self.code(),
            message: &message,
        };
        let mut response = (status, Json(body)).into_response();
        if let Some(seconds) = self.retry_after() {
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static(seconds),
            );
        }
        response
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        match &err {
            sqlx::Error::RowNotFound => Self::NotFound("resource not found".to_owned()),
            sqlx::Error::PoolTimedOut | sqlx::Error::Io(_) | sqlx::Error::PoolClosed => {
                tracing::warn!(error = %err, "database unavailable");
                Self::Unavailable
            }
            // 57014: query_canceled, raised by `statement_timeout`.
            sqlx::Error::Database(db) if db.code().as_deref() == Some("57014") => {
                tracing::warn!("statement cancelled by the API statement timeout");
                Self::Busy
            }
            // 22021 / 22P05: text Postgres cannot store, such as a NUL character.
            sqlx::Error::Database(db)
                if matches!(db.code().as_deref(), Some("22021" | "22P05")) =>
            {
                Self::InvalidInput("text contains an unsupported character".to_owned())
            }
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                Self::Conflict("a resource with the same unique value already exists".to_owned())
            }
            sqlx::Error::Database(db) if db.is_foreign_key_violation() => {
                Self::InvalidInput("a referenced resource does not exist".to_owned())
            }
            _ => Self::Internal(err.to_string()),
        }
    }
}

impl From<mtr_core::TargetError> for ApiError {
    fn from(err: mtr_core::TargetError) -> Self {
        Self::InvalidInput(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_and_codes_follow_the_contract() {
        let cases = [
            (ApiError::invalid("x"), 400, "invalid_input"),
            (ApiError::Unauthorized("x".into()), 401, "unauthorized"),
            (ApiError::InvalidCredentials, 401, "invalid_credentials"),
            (ApiError::Forbidden("x".into()), 403, "forbidden"),
            (ApiError::not_found("agent"), 404, "not_found"),
            (ApiError::Conflict("x".into()), 409, "conflict"),
            (ApiError::RateLimited("x".into()), 429, "rate_limited"),
            (ApiError::AgentOffline, 503, "agent_offline"),
            (ApiError::Busy, 503, "busy"),
            (ApiError::Unavailable, 503, "unavailable"),
            (ApiError::AgentTimeout, 504, "agent_timeout"),
            (ApiError::internal("boom"), 500, "internal"),
        ];
        for (err, status, code) in cases {
            assert_eq!(err.status().as_u16(), status);
            assert_eq!(err.code(), code);
        }
    }

    #[test]
    fn unavailable_and_busy_carry_retry_after() {
        let busy = ApiError::Busy.into_response();
        assert_eq!(busy.status(), 503);
        assert_eq!(busy.headers()["retry-after"], "2");
        let unavailable = ApiError::Unavailable.into_response();
        assert_eq!(unavailable.status(), 503);
        assert_eq!(unavailable.headers()["retry-after"], "5");
        assert!(
            ApiError::NotFound("x".into())
                .into_response()
                .headers()
                .get("retry-after")
                .is_none()
        );
    }

    #[test]
    fn database_failures_map_to_unavailable() {
        for err in [
            sqlx::Error::PoolTimedOut,
            sqlx::Error::PoolClosed,
            sqlx::Error::Io(std::io::Error::other("reset")),
        ] {
            let mapped = ApiError::from(err);
            assert!(matches!(mapped, ApiError::Unavailable), "{mapped:?}");
        }
        assert!(matches!(
            ApiError::from(sqlx::Error::RowNotFound),
            ApiError::NotFound(_)
        ));
        assert!(matches!(
            ApiError::from(sqlx::Error::WorkerCrashed),
            ApiError::Internal(_)
        ));
    }
}
