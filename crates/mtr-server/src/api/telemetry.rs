//! Read-only telemetry endpoints: route changes, time series, paths and the
//! per-run detail that is fetched live from an agent.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Utc};
use mtr_core::ChangeKind;
use mtr_core::safety::limits::MAX_QUERY_LIMIT;
use mtr_proto::v1 as pb;
use serde::Deserialize;
use uuid::Uuid;

use super::{MAX_SERIES_WINDOW_DAYS, P, Q, window};
use crate::api::types::{
    HopStatJson, PathInfoJson, RouteChangeJson, RunDetailJson, RunSummaryJson, SeriesResponse,
};
use crate::db::{agents, telemetry};
use crate::error::{ApiError, ApiResult};
use crate::hub::QueryError;
use crate::state::AppState;

const DEFAULT_ROUTE_CHANGE_LIMIT: u32 = 200;
const MAX_ROUTE_CHANGE_LIMIT: u32 = 1000;
const DEFAULT_MAX_POINTS: u32 = 500;
const MAX_MAX_POINTS: u32 = 5000;
const DEFAULT_RUN_LIMIT: u32 = 50;
const DEFAULT_PATHS_LIMIT: u32 = 200;
const MAX_PATHS_LIMIT: u32 = 1000;
const PATHS_DEFAULT_WINDOW_DAYS: i64 = 7;
const SERIES_DEFAULT_WINDOW_HOURS: i64 = 24;
const RUNS_DEFAULT_WINDOW_HOURS: i64 = 24;
const AGENT_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Resolves an optional `limit` against its default and maximum.
fn limit(requested: Option<u32>, default: u32, max: u32) -> ApiResult<u32> {
    match requested {
        None => Ok(default),
        Some(v) if (1..=max).contains(&v) => Ok(v),
        Some(_) => Err(ApiError::invalid(format!("limit must be within 1..={max}"))),
    }
}

/// Query of `GET /route-changes`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RouteChangeQuery {
    agent_id: Option<Uuid>,
    target_id: Option<Uuid>,
    kind: Option<String>,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    limit: Option<u32>,
}

/// `GET /route-changes`, newest first.
pub(super) async fn route_changes(
    State(state): State<AppState>,
    Q(q): Q<RouteChangeQuery>,
) -> ApiResult<Json<Vec<RouteChangeJson>>> {
    if let Some(kind) = q.kind.as_deref()
        && ChangeKind::parse(kind).is_none()
    {
        return Err(ApiError::invalid(format!("unknown change kind {kind:?}")));
    }
    let filter = telemetry::RouteChangeFilter {
        agent_id: q.agent_id,
        target_id: q.target_id,
        kind: q.kind,
        since: q.since,
        until: q.until,
        limit: i64::from(limit(
            q.limit,
            DEFAULT_ROUTE_CHANGE_LIMIT,
            MAX_ROUTE_CHANGE_LIMIT,
        )?),
    };
    Ok(Json(
        telemetry::list_route_changes(&state.pool, &filter).await?,
    ))
}

/// Query of `GET /series`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SeriesQuery {
    agent_id: Uuid,
    target_id: Uuid,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    max_points: Option<u32>,
}

/// Bucket width in seconds that keeps a window within `max_points` buckets.
fn bucket_stride(since: DateTime<Utc>, until: DateTime<Utc>, max_points: u32) -> u32 {
    let window_s = (until - since).num_seconds().max(1);
    let points = i64::from(max_points.max(1));
    let stride = (window_s + points - 1) / points;
    u32::try_from(stride.max(1)).unwrap_or(u32::MAX)
}

/// How long a heavy query may wait for a slot before the request is shed.
const HEAVY_WAIT: Duration = Duration::from_millis(250);

/// Takes one of the heavy-query slots, waiting briefly; `busy` when none
/// frees up in time.
async fn heavy_permit(state: &AppState) -> ApiResult<tokio::sync::SemaphorePermit<'_>> {
    match tokio::time::timeout(HEAVY_WAIT, state.heavy.acquire()).await {
        Ok(Ok(permit)) => Ok(permit),
        _ => Err(ApiError::Busy),
    }
}

/// `GET /series`: raw points when they fit in `max_points`, else buckets
/// aggregated with `date_bin`. The window is at most 30 days: older `since`
/// values are moved forward.
pub(super) async fn series(
    State(state): State<AppState>,
    Q(q): Q<SeriesQuery>,
) -> ApiResult<Json<SeriesResponse>> {
    let max_points = limit(q.max_points, DEFAULT_MAX_POINTS, MAX_MAX_POINTS)?;
    let (since, until) = window(
        q.since,
        q.until,
        chrono::Duration::hours(SERIES_DEFAULT_WINDOW_HOURS),
    )?;
    let since = since.max(until - chrono::Duration::days(MAX_SERIES_WINDOW_DAYS));
    let _permit = heavy_permit(&state).await?;
    // One bounded probe replaces a separate count(*): at most max_points + 1
    // rows tell whether the raw points fit.
    let mut points = telemetry::series_raw(
        &state.pool,
        q.agent_id,
        q.target_id,
        since,
        until,
        i64::from(max_points) + 1,
    )
    .await?;
    if points.len() <= max_points as usize {
        return Ok(Json(SeriesResponse {
            points,
            bucket_s: None,
        }));
    }
    points.clear();
    let stride = bucket_stride(since, until, max_points);
    let points =
        telemetry::series_bucketed(&state.pool, q.agent_id, q.target_id, since, until, stride)
            .await?;
    Ok(Json(SeriesResponse {
        points,
        bucket_s: Some(stride),
    }))
}

/// Query of `GET /paths`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PathsQuery {
    agent_id: Uuid,
    target_id: Uuid,
    since: Option<DateTime<Utc>>,
    limit: Option<u32>,
}

/// `GET /paths`: paths seen since `since` (default 7 days), newest first.
/// Statistics only cover runs in that window. Answers are cached for 10 s.
pub(super) async fn paths(
    State(state): State<AppState>,
    Q(q): Q<PathsQuery>,
) -> ApiResult<Json<Arc<Vec<PathInfoJson>>>> {
    let limit = limit(q.limit, DEFAULT_PATHS_LIMIT, MAX_PATHS_LIMIT)?;
    let since = q
        .since
        .unwrap_or_else(|| Utc::now() - chrono::Duration::days(PATHS_DEFAULT_WINDOW_DAYS));
    // Minute buckets: requests for "the last 7 days" share a cache entry.
    let bucket = since.timestamp().div_euclid(60);
    let since = DateTime::from_timestamp(bucket * 60, 0).unwrap_or(since);
    let key = (q.agent_id, q.target_id, bucket, limit);
    if let Some(hit) = state.paths_cache.get(&key) {
        return Ok(Json(hit));
    }
    let _permit = heavy_permit(&state).await?;
    let found = Arc::new(
        telemetry::paths(
            &state.pool,
            q.agent_id,
            q.target_id,
            since,
            i64::from(limit),
        )
        .await?,
    );
    state.paths_cache.put(key, Arc::clone(&found));
    Ok(Json(found))
}

/// Query of `GET /agents/{id}/runs`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RunsQuery {
    target_id: Uuid,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    limit: Option<u32>,
    include_hops: Option<bool>,
}

/// Response of `GET /agents/{id}/runs`.
#[derive(Debug, serde::Serialize)]
pub(super) struct RunsResponse {
    runs: Vec<RunDetailJson>,
}

/// Converts the agent's answer, dropping runs the server cannot represent.
fn runs_to_json(agent_id: Uuid, runs: &[pb::RunDetail], include_hops: bool) -> Vec<RunDetailJson> {
    runs.iter()
        .filter_map(|r| {
            let summary = RunSummaryJson::from_proto(agent_id, r.summary.as_ref()?)?;
            let hops = if include_hops {
                r.hops.iter().map(HopStatJson::from).collect()
            } else {
                Vec::new()
            };
            Some(RunDetailJson { summary, hops })
        })
        .collect()
}

/// `GET /agents/{id}/runs`: asks the agent for run detail from its local
/// database.
pub(super) async fn agent_runs(
    State(state): State<AppState>,
    P(agent_id): P<Uuid>,
    Q(q): Q<RunsQuery>,
) -> ApiResult<Json<RunsResponse>> {
    let max = MAX_QUERY_LIMIT;
    let limit = limit(q.limit, DEFAULT_RUN_LIMIT, max)?;
    let (since, until) = window(
        q.since,
        q.until,
        chrono::Duration::hours(RUNS_DEFAULT_WINDOW_HOURS),
    )?;
    if agents::get(&state.pool, agent_id).await?.is_none() {
        return Err(ApiError::not_found("agent"));
    }
    let include_hops = q.include_hops.unwrap_or(true);
    let query = pb::RunsQuery {
        target_id: q.target_id.to_string(),
        since_ms: since.timestamp_millis(),
        until_ms: until.timestamp_millis(),
        limit,
        include_hops,
    };
    let runs = state
        .hub
        .query_runs(agent_id, query, AGENT_QUERY_TIMEOUT)
        .await
        .map_err(|err| match err {
            QueryError::Offline => ApiError::AgentOffline,
            QueryError::Timeout => ApiError::AgentTimeout,
            QueryError::Agent(msg) => ApiError::internal(format!("agent query failed: {msg}")),
        })?;
    Ok(Json(RunsResponse {
        runs: runs_to_json(agent_id, &runs, include_hops),
    }))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn limits_use_defaults_and_bounds() {
        assert_eq!(limit(None, 200, 1000).expect("default"), 200);
        assert_eq!(limit(Some(1000), 200, 1000).expect("max"), 1000);
        assert!(limit(Some(0), 200, 1000).is_err());
        assert!(limit(Some(1001), 200, 1000).is_err());
    }

    #[test]
    fn stride_keeps_buckets_within_max_points() {
        let since = Utc
            .with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
            .single()
            .expect("date");
        for (hours, max) in [(24, 500), (24 * 30, 500), (1, 5000), (24, 7)] {
            let until = since + chrono::Duration::hours(hours);
            let stride = bucket_stride(since, until, max);
            let buckets =
                ((until - since).num_seconds() + i64::from(stride) - 1) / i64::from(stride);
            assert!(
                buckets <= i64::from(max),
                "{hours}h/{max}: {buckets} buckets"
            );
            assert!(stride >= 1);
        }
        // 24h at 500 points: 86400 / 500 = 172.8 -> 173 s.
        let until = since + chrono::Duration::hours(24);
        assert_eq!(bucket_stride(since, until, 500), 173);
    }

    #[test]
    fn agent_runs_drop_unrepresentable_entries_and_hops_on_request() {
        let good = pb::RunDetail {
            summary: Some(pb::RunSummary {
                target_id: Uuid::new_v4().to_string(),
                ..Default::default()
            }),
            hops: vec![pb::HopStat {
                ttl: 1,
                ..Default::default()
            }],
        };
        let no_summary = pb::RunDetail::default();
        let bad_target = pb::RunDetail {
            summary: Some(pb::RunSummary {
                target_id: "x".into(),
                ..Default::default()
            }),
            hops: vec![],
        };
        let runs = [good, no_summary, bad_target];
        let with = runs_to_json(Uuid::nil(), &runs, true);
        assert_eq!(with.len(), 1);
        assert_eq!(with[0].hops.len(), 1);
        let without = runs_to_json(Uuid::nil(), &runs, false);
        assert!(without[0].hops.is_empty());
    }
}
