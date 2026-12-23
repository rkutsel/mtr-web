//! Server-sent event streams: the fleet stream and per-session ad-hoc streams.

use std::convert::Infallible;
use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use super::P;
use super::auth::SessionHash;
use crate::db::users;
use crate::error::{ApiError, ApiResult};
use crate::events::{AdhocUpdateJson, UiEvent};
use crate::hub::SerializedEvent;
use crate::state::AppState;

/// The interval of keep-alives and of the session re-check.
fn keep_alive(state: &AppState) -> Duration {
    Duration::from_secs(state.config.sse_keepalive_s.clamp(1, 15))
}

/// Whether the session behind a stream is still valid (exists, not expired).
/// A database hiccup does not end the stream.
async fn session_valid(state: &AppState, hash: &[u8]) -> bool {
    match users::session_user(&state.pool, hash).await {
        Ok(user) => user.is_some(),
        Err(err) => {
            tracing::debug!(error = %err, "session re-check failed; keeping the stream");
            true
        }
    }
}

fn update_event(update: &AdhocUpdateJson) -> Event {
    Event::default()
        .event("update")
        .data(serde_json::to_string(update).unwrap_or_else(|_| "{}".to_owned()))
}

fn ui_event(event: &SerializedEvent) -> Event {
    Event::default().event(event.name).data(event.data.as_str())
}

/// Tells the UI that events were lost and everything must be refetched.
fn resync_event() -> Event {
    let event = UiEvent::ConfigChanged {
        reason: "resync".to_owned(),
    };
    Event::default().event(event.name()).data(event.data())
}

/// `GET /mtr/{sid}/events`: the latest update right away, then every later
/// one; the stream ends after the update with `done: true`.
pub(super) async fn adhoc_events(
    State(state): State<AppState>,
    Extension(SessionHash(hash)): Extension<SessionHash>,
    P(session_id): P<Uuid>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let (latest, mut rx) = state
        .hub
        .subscribe_adhoc(session_id)
        .ok_or_else(|| ApiError::not_found("session"))?;
    let shutdown = state.shutdown.clone();
    let guard = state.session_watch.subscribe(&hash);
    let tick = keep_alive(&state);
    let checker = state.clone();
    let stream = async_stream::stream! {
        let mut done = latest.done;
        yield Ok(update_event(&latest));
        let mut ticker = tokio::time::interval(tick);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        while !done {
            let next = tokio::select! {
                () = shutdown.cancelled() => break,
                () = guard.token.cancelled() => break,
                _ = ticker.tick() => {
                    if session_valid(&checker, &hash).await { continue; }
                    break;
                }
                next = rx.recv() => next,
            };
            match next {
                Ok(update) => {
                    done = update.done;
                    yield Ok(update_event(&update));
                }
                // Updates are cumulative: the next one supersedes the lost ones.
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(tick)))
}

/// `GET /events`: the fleet stream (`agent_status`, `route_change`,
/// `run_summary`, `config_changed`). Ends when the session ends (logout or
/// expiry), noticed within one keep-alive tick.
pub(super) async fn fleet_events(
    State(state): State<AppState>,
    Extension(SessionHash(hash)): Extension<SessionHash>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut rx = state.hub.subscribe();
    let shutdown = state.shutdown.clone();
    let guard = state.session_watch.subscribe(&hash);
    let tick = keep_alive(&state);
    let checker = state.clone();
    let stream = async_stream::stream! {
        let mut ticker = tokio::time::interval(tick);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            let next = tokio::select! {
                () = shutdown.cancelled() => break,
                () = guard.token.cancelled() => break,
                _ = ticker.tick() => {
                    if session_valid(&checker, &hash).await { continue; }
                    break;
                }
                next = rx.recv() => next,
            };
            match next {
                Ok(event) => yield Ok(ui_event(&event)),
                // Events were dropped: tell the UI to refetch everything.
                Err(RecvError::Lagged(_)) => yield Ok(resync_event()),
                Err(RecvError::Closed) => break,
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::new().interval(tick))
}
