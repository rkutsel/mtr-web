//! Events published to UI subscribers over `GET /api/v1/events`, and the
//! ad-hoc update shape streamed over `GET /api/v1/mtr/{id}/events`.

use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::api::types::{HopStatJson, RouteChangeJson, RunSummaryJson};

/// One fleet-stream event. The SSE `event:` name comes from [`UiEvent::name`].
#[derive(Debug, Clone)]
pub enum UiEvent {
    /// An agent connected, disconnected or sent a heartbeat.
    AgentStatus(AgentStatusEvent),
    /// A route change was stored.
    RouteChange(Box<RouteChangeJson>),
    /// A run summary was stored.
    RunSummary(Box<RunSummaryJson>),
    /// Targets or agents changed; UIs refetch.
    ConfigChanged {
        /// Short machine readable reason, e.g. `target_created`.
        reason: String,
    },
}

/// Payload of the `agent_status` event.
#[derive(Debug, Clone, Serialize)]
pub struct AgentStatusEvent {
    /// The agent.
    pub agent_id: Uuid,
    /// Whether the agent currently has a live Session.
    pub online: bool,
    /// Last time the server heard from the agent.
    pub last_seen_at: Option<DateTime<Utc>>,
    /// Agent version string.
    pub version: String,
    /// Events the agent still has to deliver.
    pub outbox_backlog: i64,
}

impl UiEvent {
    /// The SSE event name.
    pub fn name(&self) -> &'static str {
        match self {
            Self::AgentStatus(_) => "agent_status",
            Self::RouteChange(_) => "route_change",
            Self::RunSummary(_) => "run_summary",
            Self::ConfigChanged { .. } => "config_changed",
        }
    }

    /// The JSON payload of the event.
    pub fn data(&self) -> String {
        let result = match self {
            Self::AgentStatus(e) => serde_json::to_string(e),
            Self::RouteChange(e) => serde_json::to_string(e),
            Self::RunSummary(e) => serde_json::to_string(e),
            Self::ConfigChanged { reason } => {
                serde_json::to_string(&serde_json::json!({ "reason": reason }))
            }
        };
        // Serialising plain data structures cannot fail; fall back to an empty
        // object rather than dropping the event.
        result.unwrap_or_else(|_| "{}".to_owned())
    }
}

/// Payload of `event: update` on an ad-hoc stream.
#[derive(Debug, Clone, Serialize)]
pub struct AdhocUpdateJson {
    /// The ad-hoc session.
    pub session_id: Uuid,
    /// The agent running it.
    pub agent_id: Uuid,
    /// Round just completed (1-based); `0` before the first round.
    pub round: u32,
    /// Rounds requested.
    pub total_rounds: u32,
    /// IP actually probed, once known.
    pub resolved_ip: Option<String>,
    /// Cumulative per-hop statistics.
    pub hops: Vec<HopStatJson>,
    /// Whether the session ended.
    pub done: bool,
    /// Failure description, when the session failed.
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_changed_serialises_reason() {
        let ev = UiEvent::ConfigChanged {
            reason: "target_created".into(),
        };
        assert_eq!(ev.name(), "config_changed");
        assert_eq!(ev.data(), r#"{"reason":"target_created"}"#);
    }

    #[test]
    fn agent_status_has_contract_fields() {
        let ev = UiEvent::AgentStatus(AgentStatusEvent {
            agent_id: Uuid::nil(),
            online: true,
            last_seen_at: None,
            version: "1.0".into(),
            outbox_backlog: 3,
        });
        let v: serde_json::Value = serde_json::from_str(&ev.data()).expect("json");
        assert_eq!(v["online"], true);
        assert_eq!(v["outbox_backlog"], 3);
        assert!(v["last_seen_at"].is_null());
        assert_eq!(ev.name(), "agent_status");
    }
}
