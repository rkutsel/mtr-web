//! `GET /audit` (admins only).

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Q;
use crate::db::audit::{self, Action, AuditRow, Filter};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AuditQuery {
    q: Option<String>,
    action: Option<Action>,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    cursor: Option<i64>,
    limit: Option<u32>,
}

#[derive(Serialize)]
pub(super) struct AuditPage {
    entries: Vec<AuditRow>,
    /// Pass as `cursor` for the next, older page; `null` on the last one.
    next_cursor: Option<i64>,
}

/// `GET /audit`, newest first.
pub(super) async fn list(
    State(state): State<AppState>,
    Q(q): Q<AuditQuery>,
) -> ApiResult<Json<AuditPage>> {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::invalid(format!(
            "limit must be within 1..={MAX_LIMIT}"
        )));
    }
    let filter = Filter {
        q: q.q.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
        action: q.action,
        since: q.since,
        until: q.until,
        cursor: q.cursor,
    };
    // One extra row tells whether there is another page.
    let mut entries = audit::list(&state.pool, &filter, i64::from(limit) + 1).await?;
    let more = entries.len() > limit as usize;
    entries.truncate(limit as usize);
    let next_cursor = entries.last().filter(|_| more).map(|e| e.id);
    Ok(Json(AuditPage {
        entries,
        next_cursor,
    }))
}
