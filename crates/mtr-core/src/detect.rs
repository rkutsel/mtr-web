//! Per-target route-change detector.
//!
//! The agent keeps one [`Detector`] per target, feeds it every completed run
//! with [`Detector::observe`], persists [`DetectorState`] (serde JSON) after
//! each run, and turns the returned [`ChangeEvent`]s into outbox events.
//!
//! Behaviour (contract):
//!
//! * **Path identity.** Each run's [`Path`] is matched against the known paths
//!   of this target: an exact hash match wins, otherwise the equivalent known
//!   path with the highest [`Path::match_score`] (ties: most recently seen).
//!   A matched known path is refined with the observation
//!   ([`Path::refine_with`]: wildcard hops are filled, unknown ASNs are
//!   learned, a partial path grows); its id never changes, while its AS path
//!   and AS path hash follow. If nothing matches, a new
//!   [`KnownPath`] is created with `id = path.hash()`. New and refined paths are
//!   returned in [`DetectorOutput::new_paths`]. At most `max_known_paths` are
//!   kept (least recently seen evicted, never the current or candidate path).
//!   Runs where nothing replied are not attributed to any path.
//! * **Hysteresis.** The first attributed run sets the current path without an
//!   event. A different path only becomes current after it was observed in
//!   `confirm_runs` consecutive attributed runs; then one event is emitted:
//!   `AsPath` if the AS path hashes differ and both AS paths are non-empty,
//!   else `IpPath`. A run that matches the current path resets the candidate.
//!   Partial observations equivalent to the current path count as the current
//!   path.
//! * **Flapping.** A path-change event has `flapping = true` when, counting
//!   itself, at least `flap_threshold` path changes happened within
//!   `flap_window_ms`, or when its target path was the current path at any time
//!   within `flap_window_ms` before this change (A -> B -> A).
//! * **RTT.** A per-path EWMA baseline (`rtt_ewma_alpha`) of the destination
//!   `rtt_avg_ms` is kept; it resets when the current path changes. After
//!   `rtt_min_samples` samples, `RttDegradation` fires once when
//!   `rtt > baseline * rtt_ratio` AND `rtt > baseline + rtt_min_increase_ms`
//!   held for `rtt_confirm_runs` consecutive runs. The baseline is frozen while
//!   degraded. `RttRecovery` fires once when the condition was false for
//!   `rtt_confirm_runs` consecutive runs. Runs without an RTT are skipped.
//!   Details: `{"baseline_rtt_ms": f64, "current_rtt_ms": f64}`.
//! * **Reachability.** `Unreachable` fires once after `unreachable_confirm_runs`
//!   consecutive runs with `dest_reached == false`, but only if the destination
//!   had been reached before (a target that never answered is not "down").
//!   `Reachable` fires on the first run that reaches it again.
//! * Path-change details:
//!   `{"from_as_path": [u32], "to_as_path": [u32], "changed_ttls": [u8]}`.
//!
//! Implementation notes beyond the contract:
//!
//! * RTT samples come only from runs that reached the destination and were
//!   attributed to the current path; NaN, infinite and negative values are
//!   ignored. A sample that breaches the threshold is not folded into the
//!   baseline, so a slow ramp-up cannot drag the baseline along before the
//!   degradation is confirmed.
//! * When a partial known path is later matched by a complete observation, it
//!   is completed in place (same id), which counts as a refinement.
//! * RTT, unreachable and reachable events carry the current path id as both
//!   `from_path` and `to_path`.
//! * Counters of `0` for `confirm_runs`, `rtt_confirm_runs` and
//!   `unreachable_confirm_runs` behave like `1`.
//! * Event and bookkeeping timestamps come from `RunObservation::started_at_ms`.
//!   Observations may arrive out of order; `first_seen_ms` only moves back and
//!   `last_seen_ms` only forward.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::model::{RunObservation, sane_rtt};
use crate::path::{Path, hash_as_path};

/// Hard cap on the path-change history, on top of pruning to the flap window.
const MIN_HISTORY_CAP: usize = 256;
/// Used when `rtt_ewma_alpha` is not a usable number.
const DEFAULT_EWMA_ALPHA: f64 = 0.1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetectorConfig {
    pub confirm_runs: u32,
    pub flap_window_ms: i64,
    pub flap_threshold: u32,
    pub max_known_paths: usize,
    pub rtt_min_samples: u32,
    pub rtt_ratio: f64,
    pub rtt_min_increase_ms: f64,
    pub rtt_confirm_runs: u32,
    pub rtt_ewma_alpha: f64,
    pub unreachable_confirm_runs: u32,
}

impl Default for DetectorConfig {
    fn default() -> Self {
        Self {
            confirm_runs: 3,
            flap_window_ms: 3_600_000,
            flap_threshold: 3,
            max_known_paths: 32,
            rtt_min_samples: 5,
            rtt_ratio: 1.5,
            rtt_min_increase_ms: 20.0,
            rtt_confirm_runs: 3,
            rtt_ewma_alpha: 0.1,
            unreachable_confirm_runs: 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    IpPath,
    AsPath,
    RttDegradation,
    RttRecovery,
    Unreachable,
    Reachable,
}

impl ChangeKind {
    /// Stable string used in SQLite, Postgres and JSON: "ip_path", "as_path",
    /// "rtt_degradation", "rtt_recovery", "unreachable", "reachable".
    pub fn as_str(&self) -> &'static str {
        match self {
            ChangeKind::IpPath => "ip_path",
            ChangeKind::AsPath => "as_path",
            ChangeKind::RttDegradation => "rtt_degradation",
            ChangeKind::RttRecovery => "rtt_recovery",
            ChangeKind::Unreachable => "unreachable",
            ChangeKind::Reachable => "reachable",
        }
    }

    /// Inverse of [`ChangeKind::as_str`].
    pub fn parse(s: &str) -> Option<ChangeKind> {
        Some(match s {
            "ip_path" => ChangeKind::IpPath,
            "as_path" => ChangeKind::AsPath,
            "rtt_degradation" => ChangeKind::RttDegradation,
            "rtt_recovery" => ChangeKind::RttRecovery,
            "unreachable" => ChangeKind::Unreachable,
            "reachable" => ChangeKind::Reachable,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeEvent {
    pub kind: ChangeKind,
    pub at_ms: i64,
    pub from_path: Option<String>,
    pub to_path: Option<String>,
    pub flapping: bool,
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnownPath {
    /// `path.hash()` at first sight; never changes.
    pub id: String,
    pub path: Path,
    pub as_path: Vec<u32>,
    pub as_path_hash: String,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    pub seen_count: u64,
}

/// Serializable detector state. Fields are private to this crate so the
/// algorithm can change without touching callers; persist it with serde_json.
///
/// Memory is bounded: known paths are capped by
/// [`DetectorConfig::max_known_paths`] and the path-change history is pruned to
/// the flap window (and a hard cap).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DetectorState {
    pub(crate) paths: Vec<KnownPath>,
    /// Id of the confirmed current path.
    pub(crate) current: Option<String>,
    /// Path that differs from the current one and is being confirmed.
    pub(crate) candidate: Option<Candidate>,
    /// Confirmed path changes, oldest first.
    pub(crate) changes: Vec<PathChange>,
    pub(crate) rtt: RttState,
    pub(crate) reach: ReachState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Candidate {
    pub(crate) id: String,
    /// Consecutive attributed runs seen on this path.
    pub(crate) runs: u32,
}

/// One confirmed path change, kept for flap detection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PathChange {
    pub(crate) at_ms: i64,
    pub(crate) from: String,
    pub(crate) to: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RttState {
    pub(crate) baseline: Option<f64>,
    /// Samples folded into the baseline.
    pub(crate) samples: u32,
    pub(crate) degraded: bool,
    /// Consecutive breaching runs (while not degraded).
    pub(crate) breach_runs: u32,
    /// Consecutive non-breaching runs (while degraded).
    pub(crate) normal_runs: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ReachState {
    /// The destination answered at least once.
    pub(crate) ever_reached: bool,
    /// An `Unreachable` event is outstanding.
    pub(crate) down: bool,
    /// Consecutive runs without reaching the destination.
    pub(crate) missed_runs: u32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DetectorOutput {
    /// Known path this run was attributed to (`None` if nothing replied).
    pub path_id: Option<String>,
    pub as_path_hash: Option<String>,
    /// Paths created or refined by this run; the agent upserts them and emits
    /// a PathObserved outbox event for each.
    pub new_paths: Vec<KnownPath>,
    pub events: Vec<ChangeEvent>,
}

#[derive(Debug, Clone)]
pub struct Detector {
    config: DetectorConfig,
    state: DetectorState,
}

impl Detector {
    pub fn new(config: DetectorConfig) -> Self {
        Self {
            config,
            state: DetectorState::default(),
        }
    }

    pub fn with_state(config: DetectorConfig, state: DetectorState) -> Self {
        Self { config, state }
    }

    pub fn config(&self) -> &DetectorConfig {
        &self.config
    }

    pub fn state(&self) -> &DetectorState {
        &self.state
    }

    /// The confirmed current path, if any.
    pub fn current_path(&self) -> Option<&KnownPath> {
        let id = self.state.current.as_deref()?;
        self.state.paths.iter().find(|k| k.id == id)
    }

    /// All known paths, in the order they were first seen.
    pub fn known_paths(&self) -> Vec<&KnownPath> {
        self.state.paths.iter().collect()
    }

    /// Feeds one completed run and returns what changed.
    pub fn observe(&mut self, obs: &RunObservation) -> DetectorOutput {
        let at_ms = obs.started_at_ms;
        let mut out = DetectorOutput::default();
        self.repair_state();

        let path = Path::from_observation(obs);
        let mut attributed: Option<String> = None;
        let mut path_event = None;
        if !path.is_empty() {
            let (idx, changed) = self.attribute(&path, at_ms);
            let known = &self.state.paths[idx];
            attributed = Some(known.id.clone());
            out.path_id = Some(known.id.clone());
            out.as_path_hash = Some(known.as_path_hash.clone());
            if changed {
                out.new_paths.push(known.clone());
            }
            path_event = self.track_path(&known.id.clone(), at_ms);
        }
        out.events.extend(path_event);
        self.evict(attributed.as_deref());

        out.events
            .extend(self.track_reachability(obs.dest_reached, at_ms));

        if obs.dest_reached
            && attributed.is_some()
            && attributed == self.state.current
            && let Some(rtt) = sane_rtt(obs.dest_stats().rtt_avg_ms)
        {
            out.events.extend(self.track_rtt(rtt, at_ms));
        }
        out
    }

    /// Drops references that no longer resolve (hand-edited or truncated state)
    /// so the rest of the algorithm can rely on them.
    fn repair_state(&mut self) {
        let st = &mut self.state;
        if st
            .current
            .as_ref()
            .is_some_and(|id| !st.paths.iter().any(|k| &k.id == id))
        {
            st.current = None;
            st.rtt = RttState::default();
        }
        if st.current.is_none()
            || st
                .candidate
                .as_ref()
                .is_some_and(|c| !st.paths.iter().any(|k| k.id == c.id))
        {
            st.candidate = None;
        }
    }

    /// Matches `path` against the known paths (creating one if needed), refines
    /// the match and updates its bookkeeping. Returns the index of the known
    /// path and whether it was created or refined.
    fn attribute(&mut self, path: &Path, at_ms: i64) -> (usize, bool) {
        match self.find_match(path) {
            Some(idx) => {
                let known = &mut self.state.paths[idx];
                let changed = merge_observation(known, path);
                known.seen_count = known.seen_count.saturating_add(1);
                known.first_seen_ms = known.first_seen_ms.min(at_ms);
                known.last_seen_ms = known.last_seen_ms.max(at_ms);
                (idx, changed)
            }
            None => {
                let as_path = path.as_path();
                self.state.paths.push(KnownPath {
                    id: path.hash(),
                    path: path.clone(),
                    as_path_hash: hash_as_path(&as_path),
                    as_path,
                    first_seen_ms: at_ms,
                    last_seen_ms: at_ms,
                    seen_count: 1,
                });
                (self.state.paths.len() - 1, true)
            }
        }
    }

    fn find_match(&self, path: &Path) -> Option<usize> {
        let paths = &self.state.paths;
        // A partial observation that fits the current path is that path.
        if !path.dest_reached
            && let Some(ci) = self.current_index()
            && paths[ci].path.equivalent(path)
        {
            return Some(ci);
        }
        let hash = path.hash();
        let exact = paths
            .iter()
            .enumerate()
            .filter(|(_, k)| k.id == hash || k.path.hash() == hash)
            .max_by_key(|(i, k)| (k.last_seen_ms, std::cmp::Reverse(*i)))
            .map(|(i, _)| i);
        exact.or_else(|| {
            paths
                .iter()
                .enumerate()
                .filter(|(_, k)| k.path.equivalent(path))
                .max_by_key(|(i, k)| {
                    (
                        k.path.match_score(path),
                        k.last_seen_ms,
                        std::cmp::Reverse(*i),
                    )
                })
                .map(|(i, _)| i)
        })
    }

    fn current_index(&self) -> Option<usize> {
        let id = self.state.current.as_deref()?;
        self.state.paths.iter().position(|k| k.id == id)
    }

    /// Hysteresis: sets the first current path, tracks the candidate and emits
    /// the path-change event once the candidate is confirmed.
    fn track_path(&mut self, id: &str, at_ms: i64) -> Option<ChangeEvent> {
        let confirm = self.config.confirm_runs.max(1);
        let Some(current) = self.state.current.clone() else {
            self.state.current = Some(id.to_owned());
            self.state.candidate = None;
            self.state.rtt = RttState::default();
            return None;
        };
        if current == id {
            self.state.candidate = None;
            return None;
        }
        let runs = match &mut self.state.candidate {
            Some(c) if c.id == id => {
                c.runs = c.runs.saturating_add(1);
                c.runs
            }
            slot => {
                *slot = Some(Candidate {
                    id: id.to_owned(),
                    runs: 1,
                });
                1
            }
        };
        if runs < confirm {
            return None;
        }

        let from = self.state.paths.iter().find(|k| k.id == current)?;
        let to = self.state.paths.iter().find(|k| k.id == id)?;
        let kind = if from.as_path_hash != to.as_path_hash
            && !from.as_path.is_empty()
            && !to.as_path.is_empty()
        {
            ChangeKind::AsPath
        } else {
            ChangeKind::IpPath
        };
        let details = json!({
            "from_as_path": from.as_path,
            "to_as_path": to.as_path,
            "changed_ttls": from.path.diff_ttls(&to.path),
        });
        let flapping = self.is_flapping(id, at_ms);
        let event = ChangeEvent {
            kind,
            at_ms,
            from_path: Some(current.clone()),
            to_path: Some(id.to_owned()),
            flapping,
            details,
        };

        self.record_change(PathChange {
            at_ms,
            from: current,
            to: id.to_owned(),
        });
        self.state.current = Some(id.to_owned());
        self.state.candidate = None;
        self.state.rtt = RttState::default();
        Some(event)
    }

    fn flap_cutoff(&self, at_ms: i64) -> i64 {
        at_ms.saturating_sub(self.config.flap_window_ms)
    }

    /// Whether a change to `to` at `at_ms` is part of a flap, see module docs.
    fn is_flapping(&self, to: &str, at_ms: i64) -> bool {
        let cutoff = self.flap_cutoff(at_ms);
        let recent = || self.state.changes.iter().filter(|c| c.at_ms >= cutoff);
        let count = recent().count().saturating_add(1);
        count >= self.config.flap_threshold as usize || recent().any(|c| c.from == to)
    }

    fn record_change(&mut self, change: PathChange) {
        let cutoff = self.flap_cutoff(change.at_ms);
        let changes = &mut self.state.changes;
        changes.push(change);
        changes.retain(|c| c.at_ms >= cutoff);
        let cap = MIN_HISTORY_CAP.max((self.config.flap_threshold as usize).saturating_add(1));
        if changes.len() > cap {
            changes.drain(..changes.len() - cap);
        }
    }

    /// Evicts least recently seen paths down to `max_known_paths`, never the
    /// current path, the candidate or the path of this run.
    fn evict(&mut self, keep: Option<&str>) {
        let st = &mut self.state;
        while st.paths.len() > self.config.max_known_paths {
            let protected = |id: &str| {
                Some(id) == keep
                    || st.current.as_deref() == Some(id)
                    || st.candidate.as_ref().is_some_and(|c| c.id == id)
            };
            let victim = st
                .paths
                .iter()
                .enumerate()
                .filter(|(_, k)| !protected(&k.id))
                .min_by_key(|(i, k)| (k.last_seen_ms, k.first_seen_ms, *i))
                .map(|(i, _)| i);
            match victim {
                Some(i) => {
                    st.paths.remove(i);
                }
                None => break,
            }
        }
    }

    fn track_reachability(&mut self, reached: bool, at_ms: i64) -> Option<ChangeEvent> {
        let confirm = self.config.unreachable_confirm_runs.max(1);
        let reach = &mut self.state.reach;
        let kind = if reached {
            reach.ever_reached = true;
            reach.missed_runs = 0;
            std::mem::take(&mut reach.down).then_some(ChangeKind::Reachable)
        } else if reach.ever_reached && !reach.down {
            reach.missed_runs = reach.missed_runs.saturating_add(1);
            if reach.missed_runs >= confirm {
                reach.down = true;
                reach.missed_runs = 0;
                Some(ChangeKind::Unreachable)
            } else {
                None
            }
        } else {
            None
        }?;
        Some(self.current_event(kind, at_ms, json!({})))
    }

    fn track_rtt(&mut self, rtt: f64, at_ms: i64) -> Option<ChangeEvent> {
        let cfg = &self.config;
        let confirm = cfg.rtt_confirm_runs.max(1);
        let alpha = if cfg.rtt_ewma_alpha.is_finite() {
            cfg.rtt_ewma_alpha.clamp(0.0, 1.0)
        } else {
            DEFAULT_EWMA_ALPHA
        };
        let (ratio, min_increase, min_samples) =
            (cfg.rtt_ratio, cfg.rtt_min_increase_ms, cfg.rtt_min_samples);
        let st = &mut self.state.rtt;

        let Some(baseline) = st.baseline else {
            st.baseline = Some(rtt);
            st.samples = 1;
            return None;
        };
        let breached =
            st.samples >= min_samples && rtt > baseline * ratio && rtt > baseline + min_increase;

        let mut kind = None;
        if st.degraded {
            if breached {
                st.normal_runs = 0;
            } else {
                st.normal_runs = st.normal_runs.saturating_add(1);
                if st.normal_runs >= confirm {
                    st.degraded = false;
                    st.normal_runs = 0;
                    kind = Some(ChangeKind::RttRecovery);
                }
            }
        } else if breached {
            st.breach_runs = st.breach_runs.saturating_add(1);
            if st.breach_runs >= confirm {
                st.degraded = true;
                st.breach_runs = 0;
                st.normal_runs = 0;
                kind = Some(ChangeKind::RttDegradation);
            }
        } else {
            st.breach_runs = 0;
        }

        // The baseline follows healthy samples only: not while a breach is
        // pending and not while degraded (frozen).
        let was_degraded_or_breached = breached || (st.degraded && kind.is_none());
        if !was_degraded_or_breached && kind != Some(ChangeKind::RttDegradation) {
            let next = baseline + alpha * (rtt - baseline);
            if next.is_finite() {
                st.baseline = Some(next);
                st.samples = st.samples.saturating_add(1);
            }
        }
        let kind = kind?;
        let details = json!({ "baseline_rtt_ms": baseline, "current_rtt_ms": rtt });
        Some(self.current_event(kind, at_ms, details))
    }

    /// Non-path event attached to the current path.
    fn current_event(
        &self,
        kind: ChangeKind,
        at_ms: i64,
        details: serde_json::Value,
    ) -> ChangeEvent {
        let id = self.state.current.clone();
        ChangeEvent {
            kind,
            at_ms,
            from_path: id.clone(),
            to_path: id,
            flapping: false,
            details,
        }
    }
}

/// Refines a known path with an equivalent observation and, when the known
/// path was only partial, completes it. Returns true if anything changed.
fn merge_observation(known: &mut KnownPath, obs: &Path) -> bool {
    let mut changed = known.path.refine_with(obs);
    if !known.path.dest_reached && obs.dest_reached {
        known.path.hops.truncate(obs.hops.len());
        let have = known.path.hops.len();
        known.path.hops.extend(obs.hops.iter().skip(have).cloned());
        known.path.dest_reached = true;
        changed = true;
    }
    if changed {
        known.as_path = known.path.as_path();
        known.as_path_hash = hash_as_path(&known.as_path);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AddrObservation, HopObservation};

    const DEST: &str = "192.0.2.1";
    const MIN: i64 = 60_000;

    fn hop(ttl: u8, ips: &[&str], asn: Option<u32>, avg: Option<f64>) -> HopObservation {
        HopObservation {
            ttl,
            addrs: ips
                .iter()
                .map(|ip| AddrObservation {
                    ip: ip.parse().unwrap(),
                    replies: 1,
                    asn,
                    hostname: None,
                })
                .collect(),
            sent: 3,
            recv: if ips.is_empty() { 0 } else { 3 },
            last_ms: avg,
            best_ms: avg,
            avg_ms: avg,
            worst_ms: avg,
            stdev_ms: None,
        }
    }

    /// A reached run through `mid` (one router per ttl 2..), ending at DEST.
    fn run_via(at: i64, mid: &str, rtt: Option<f64>) -> RunObservation {
        RunObservation {
            target_id: "t".into(),
            started_at_ms: at,
            duration_ms: 1000,
            resolved_ip: DEST.parse().unwrap(),
            dest_reached: true,
            hops: vec![
                hop(1, &["10.0.0.1"], None, Some(1.0)),
                hop(2, &[mid], None, Some(5.0)),
                hop(3, &[DEST], None, rtt),
            ],
        }
    }

    fn run_as(at: i64, mid: &str, asn: u32) -> RunObservation {
        let mut r = run_via(at, mid, Some(10.0));
        r.hops[1] = hop(2, &[mid], Some(asn), Some(5.0));
        r
    }

    fn lost(at: i64) -> RunObservation {
        RunObservation {
            target_id: "t".into(),
            started_at_ms: at,
            duration_ms: 1000,
            resolved_ip: DEST.parse().unwrap(),
            dest_reached: false,
            hops: vec![hop(1, &[], None, None), hop(2, &[], None, None)],
        }
    }

    fn partial(at: i64, mid: &str) -> RunObservation {
        RunObservation {
            dest_reached: false,
            hops: vec![
                hop(1, &["10.0.0.1"], None, Some(1.0)),
                hop(2, &[mid], None, Some(5.0)),
                hop(3, &[], None, None),
            ],
            ..run_via(at, mid, None)
        }
    }

    fn detector() -> Detector {
        Detector::new(DetectorConfig::default())
    }

    /// Feeds `n` runs one minute apart starting at `*t`, returns all events.
    fn feed(
        d: &mut Detector,
        t: &mut i64,
        n: usize,
        f: impl Fn(i64) -> RunObservation,
    ) -> Vec<ChangeEvent> {
        let mut events = Vec::new();
        for _ in 0..n {
            events.extend(d.observe(&f(*t)).events);
            *t += MIN;
        }
        events
    }

    fn kinds(events: &[ChangeEvent]) -> Vec<ChangeKind> {
        events.iter().map(|e| e.kind).collect()
    }

    // --- ChangeKind --------------------------------------------------------

    #[test]
    fn change_kind_strings_round_trip() {
        let all = [
            (ChangeKind::IpPath, "ip_path"),
            (ChangeKind::AsPath, "as_path"),
            (ChangeKind::RttDegradation, "rtt_degradation"),
            (ChangeKind::RttRecovery, "rtt_recovery"),
            (ChangeKind::Unreachable, "unreachable"),
            (ChangeKind::Reachable, "reachable"),
        ];
        for (k, s) in all {
            assert_eq!(k.as_str(), s);
            assert_eq!(ChangeKind::parse(s), Some(k));
            assert_eq!(serde_json::to_string(&k).unwrap(), format!("\"{s}\""));
        }
        assert_eq!(ChangeKind::parse(""), None);
        assert_eq!(ChangeKind::parse("IP_PATH"), None);
        assert_eq!(ChangeKind::parse("nope"), None);
    }

    // --- path identity -----------------------------------------------------

    #[test]
    fn first_run_creates_current_path_without_event() {
        let mut d = detector();
        assert!(d.current_path().is_none());
        let out = d.observe(&run_via(0, "10.0.0.2", Some(10.0)));
        assert!(out.events.is_empty());
        assert_eq!(out.new_paths.len(), 1);
        let cur = d.current_path().unwrap();
        assert_eq!(out.path_id.as_deref(), Some(cur.id.as_str()));
        assert_eq!(out.as_path_hash.as_deref(), Some(cur.as_path_hash.as_str()));
        assert_eq!(cur.id, cur.path.hash());
        assert_eq!(cur.seen_count, 1);
        assert_eq!(d.known_paths().len(), 1);
    }

    #[test]
    fn repeated_runs_update_bookkeeping_only() {
        let mut d = detector();
        d.observe(&run_via(1000, "10.0.0.2", Some(10.0)));
        let out = d.observe(&run_via(5000, "10.0.0.2", Some(10.0)));
        assert!(out.events.is_empty());
        assert!(out.new_paths.is_empty());
        let cur = d.current_path().unwrap();
        assert_eq!(
            (cur.first_seen_ms, cur.last_seen_ms, cur.seen_count),
            (1000, 5000, 2)
        );
    }

    #[test]
    fn empty_run_is_not_attributed() {
        let mut d = detector();
        let out = d.observe(&lost(0));
        assert_eq!(out, DetectorOutput::default());
        assert!(d.current_path().is_none());
        assert!(d.known_paths().is_empty());
        let out = d.observe(&RunObservation {
            hops: vec![],
            ..lost(1)
        });
        assert_eq!(out, DetectorOutput::default());
    }

    #[test]
    fn lost_run_does_not_reset_candidate_or_current() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        let cur = d.current_path().unwrap().id.clone();
        feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.9", Some(10.0)));
        feed(&mut d, &mut t, 1, lost);
        let ev = feed(&mut d, &mut t, 2, |t| run_via(t, "10.0.0.9", Some(10.0)));
        assert_eq!(kinds(&ev), vec![ChangeKind::IpPath]);
        assert_ne!(d.current_path().unwrap().id, cur);
    }

    #[test]
    fn wildcard_noise_matches_the_known_path_and_refines_it() {
        let mut d = detector();
        let mut r = run_via(0, "10.0.0.2", Some(10.0));
        r.hops[1] = hop(2, &[], None, None);
        d.observe(&r);
        let id = d.current_path().unwrap().id.clone();
        assert!(d.current_path().unwrap().path.hops[1].is_wildcard());

        // The same route with the middle hop answering refines the known path.
        let out = d.observe(&run_via(1000, "10.0.0.2", Some(10.0)));
        assert_eq!(out.path_id.as_deref(), Some(id.as_str()));
        assert_eq!(out.new_paths.len(), 1);
        assert_eq!(out.new_paths[0].id, id);
        assert!(!out.new_paths[0].path.hops[1].is_wildcard());
        assert_eq!(d.known_paths().len(), 1);
        assert!(out.events.is_empty());

        // Nothing left to refine.
        let out = d.observe(&run_via(2000, "10.0.0.2", Some(10.0)));
        assert!(out.new_paths.is_empty());
    }

    #[test]
    fn ecmp_member_already_seen_is_not_a_new_path() {
        let mut d = detector();
        let mut r = run_via(0, "10.0.0.2", Some(10.0));
        r.hops[1] = hop(2, &["10.0.0.2", "10.0.0.3"], None, Some(5.0));
        d.observe(&r);
        let out = d.observe(&run_via(1000, "10.0.0.3", Some(10.0)));
        assert!(out.new_paths.is_empty());
        assert_eq!(d.known_paths().len(), 1);
    }

    #[test]
    fn partial_observation_of_current_path_counts_as_current() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        let cur = d.current_path().unwrap().id.clone();
        let out = d.observe(&partial(t, "10.0.0.2"));
        assert_eq!(out.path_id.as_deref(), Some(cur.as_str()));
        assert!(out.events.is_empty());
        assert_eq!(d.known_paths().len(), 1);
    }

    #[test]
    fn partial_known_path_is_completed_by_a_full_observation() {
        let mut d = detector();
        let out = d.observe(&partial(0, "10.0.0.2"));
        let id = out.path_id.unwrap();
        assert!(!d.current_path().unwrap().path.dest_reached);
        let out = d.observe(&run_via(MIN, "10.0.0.2", Some(10.0)));
        assert_eq!(out.path_id.as_deref(), Some(id.as_str()));
        assert_eq!(out.new_paths.len(), 1);
        assert!(out.new_paths[0].path.dest_reached);
        assert!(out.events.is_empty());
        assert_eq!(d.known_paths().len(), 1);
    }

    #[test]
    fn asns_missing_at_first_sight_are_learned_later() {
        let mut d = detector();
        // Lookup failure: the path is stored with an empty AS path.
        let first = d.observe(&run_via(0, "10.0.0.2", Some(10.0)));
        let id = first.path_id.unwrap();
        assert!(d.current_path().unwrap().as_path.is_empty());
        let empty_hash = first.as_path_hash.unwrap();

        let out = d.observe(&run_as(MIN, "10.0.0.2", 174));
        assert_eq!(out.path_id.as_deref(), Some(id.as_str()));
        assert_eq!(out.new_paths.len(), 1);
        assert_eq!(out.new_paths[0].as_path, vec![174]);
        assert_ne!(out.as_path_hash.as_deref(), Some(empty_hash.as_str()));
        assert_eq!(d.known_paths().len(), 1);
        assert_eq!(d.current_path().unwrap().as_path, vec![174]);

        // Settled: nothing more to report.
        let out = d.observe(&run_as(2 * MIN, "10.0.0.2", 174));
        assert!(out.new_paths.is_empty());

        // A later lookup failure does not erase the ASN.
        d.observe(&run_via(3 * MIN, "10.0.0.2", Some(10.0)));
        assert_eq!(d.current_path().unwrap().as_path, vec![174]);

        // So a confirmed move to another AS is an AS path change.
        let mut t = 4 * MIN;
        let ev = feed(&mut d, &mut t, 3, |t| run_as(t, "10.0.0.9", 3356));
        assert_eq!(kinds(&ev), vec![ChangeKind::AsPath]);
        assert_eq!(ev[0].details["from_as_path"], serde_json::json!([174]));
        assert_eq!(ev[0].details["to_as_path"], serde_json::json!([3356]));
    }

    #[test]
    fn partial_known_path_grows_with_longer_partial_observations() {
        let mut d = detector();
        d.observe(&partial(0, "10.0.0.2"));
        let id = d.current_path().unwrap().id.clone();
        assert_eq!(d.current_path().unwrap().path.hops.len(), 2);

        let mut longer = partial(MIN, "10.0.0.2");
        longer.hops[2] = hop(3, &["10.0.0.3"], Some(200), None);
        let out = d.observe(&longer);
        assert_eq!(out.path_id.as_deref(), Some(id.as_str()));
        assert_eq!(out.new_paths.len(), 1);
        assert_eq!(out.new_paths[0].path.hops.len(), 3);
        assert_eq!(out.new_paths[0].as_path, vec![200]);
        assert_eq!(d.known_paths().len(), 1);
        assert!(out.events.is_empty());
    }

    #[test]
    fn partial_run_beyond_the_destination_ttl_is_a_route_change() {
        let mut d = detector();
        let mut t = 0;
        // Known route: the destination answers at TTL 2.
        let direct = |at: i64| RunObservation {
            hops: vec![
                hop(1, &["10.0.0.1"], None, Some(1.0)),
                hop(2, &[DEST], None, Some(5.0)),
            ],
            ..run_via(at, "10.0.0.2", Some(5.0))
        };
        feed(&mut d, &mut t, 3, direct);
        let old = d.current_path().unwrap().id.clone();
        // Now the destination is silent and replies appear at TTL 3 and 4.
        let detour = |at: i64| RunObservation {
            dest_reached: false,
            hops: vec![
                hop(1, &["10.0.0.1"], None, Some(1.0)),
                hop(2, &[], None, None),
                hop(3, &["9.9.9.9"], None, Some(9.0)),
                hop(4, &["9.9.9.10"], None, Some(9.0)),
            ],
            ..run_via(at, "10.0.0.2", None)
        };
        let ev = feed(&mut d, &mut t, 3, detour);
        assert!(kinds(&ev).contains(&ChangeKind::IpPath), "{ev:?}");
        assert_ne!(d.current_path().unwrap().id, old);
        assert_eq!(d.known_paths().len(), 2);
    }

    // --- hysteresis --------------------------------------------------------

    #[test]
    fn change_needs_confirm_runs_consecutive_observations() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 5, |t| run_via(t, "10.0.0.2", Some(10.0)));
        let a = d.current_path().unwrap().id.clone();

        assert!(feed(&mut d, &mut t, 2, |t| run_via(t, "10.0.0.9", Some(10.0))).is_empty());
        assert_eq!(d.current_path().unwrap().id, a);

        let ev = feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.9", Some(10.0)));
        assert_eq!(ev.len(), 1);
        let e = &ev[0];
        assert_eq!(e.kind, ChangeKind::IpPath);
        assert_eq!(e.at_ms, t - MIN);
        assert_eq!(e.from_path.as_deref(), Some(a.as_str()));
        let b = d.current_path().unwrap().id.clone();
        assert_ne!(a, b);
        assert_eq!(e.to_path.as_deref(), Some(b.as_str()));
        assert!(!e.flapping);
        assert_eq!(e.details["changed_ttls"], serde_json::json!([2]));
        assert_eq!(e.details["from_as_path"], serde_json::json!([]));
        assert_eq!(e.details["to_as_path"], serde_json::json!([]));

        // No repeat events while staying on the new path.
        assert!(feed(&mut d, &mut t, 5, |t| run_via(t, "10.0.0.9", Some(10.0))).is_empty());
    }

    #[test]
    fn returning_to_the_current_path_resets_the_candidate() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        for _ in 0..5 {
            assert!(feed(&mut d, &mut t, 2, |t| run_via(t, "10.0.0.9", Some(10.0))).is_empty());
            assert!(feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(10.0))).is_empty());
        }
        assert!(d.state().changes.is_empty());
    }

    #[test]
    fn alternating_candidates_never_confirm() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        for _ in 0..4 {
            let ev = feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.8", Some(10.0)));
            let ev2 = feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.9", Some(10.0)));
            assert!(ev.is_empty() && ev2.is_empty());
        }
    }

    #[test]
    fn confirm_runs_one_reacts_immediately_and_zero_behaves_like_one() {
        for confirm in [0, 1] {
            let mut d = Detector::new(DetectorConfig {
                confirm_runs: confirm,
                ..Default::default()
            });
            d.observe(&run_via(0, "10.0.0.2", Some(10.0)));
            let out = d.observe(&run_via(MIN, "10.0.0.9", Some(10.0)));
            assert_eq!(kinds(&out.events), vec![ChangeKind::IpPath]);
        }
    }

    #[test]
    fn as_path_change_is_reported_with_both_as_paths() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_as(t, "10.0.0.2", 174));
        let ev = feed(&mut d, &mut t, 3, |t| run_as(t, "10.0.0.9", 3356));
        assert_eq!(kinds(&ev), vec![ChangeKind::AsPath]);
        assert_eq!(ev[0].details["from_as_path"], serde_json::json!([174]));
        assert_eq!(ev[0].details["to_as_path"], serde_json::json!([3356]));
        assert_eq!(ev[0].details["changed_ttls"], serde_json::json!([2]));
    }

    #[test]
    fn same_as_path_with_different_ips_is_an_ip_path_change() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_as(t, "10.0.0.2", 174));
        let ev = feed(&mut d, &mut t, 3, |t| run_as(t, "10.0.0.9", 174));
        assert_eq!(kinds(&ev), vec![ChangeKind::IpPath]);
    }

    #[test]
    fn unknown_asns_never_make_an_as_path_event() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        let ev = feed(&mut d, &mut t, 3, |t| run_as(t, "10.0.0.9", 174));
        // from-path has an empty AS path: IP change.
        assert_eq!(kinds(&ev), vec![ChangeKind::IpPath]);
    }

    // --- flapping ----------------------------------------------------------

    #[test]
    fn a_b_a_within_window_is_flapping() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        let ev = feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.9", Some(10.0)));
        assert!(!ev[0].flapping);
        let ev = feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        assert_eq!(ev.len(), 1);
        assert!(ev[0].flapping);
    }

    #[test]
    fn a_b_a_outside_window_is_not_flapping() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.9", Some(10.0)));
        t += 2 * d.config().flap_window_ms;
        let ev = feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        assert_eq!(ev.len(), 1);
        assert!(!ev[0].flapping);
    }

    #[test]
    fn threshold_changes_within_window_are_flapping() {
        let mut d = detector();
        let mut t = 0;
        let mut flags = Vec::new();
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        for mid in ["10.0.0.3", "10.0.0.4", "10.0.0.5", "10.0.0.6"] {
            let ev = feed(&mut d, &mut t, 3, |t| run_via(t, mid, Some(10.0)));
            assert_eq!(ev.len(), 1);
            flags.push(ev[0].flapping);
        }
        // threshold 3: the third change (counting itself) onwards flaps.
        assert_eq!(flags, vec![false, false, true, true]);
    }

    #[test]
    fn spread_out_changes_do_not_flap() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        for mid in ["10.0.0.3", "10.0.0.4", "10.0.0.5", "10.0.0.6"] {
            t += 2 * d.config().flap_window_ms;
            let ev = feed(&mut d, &mut t, 3, |t| run_via(t, mid, Some(10.0)));
            assert!(!ev[0].flapping);
        }
    }

    #[test]
    fn change_history_stays_bounded() {
        let cfg = DetectorConfig {
            confirm_runs: 1,
            flap_window_ms: i64::MAX,
            max_known_paths: 4,
            ..Default::default()
        };
        let mut d = Detector::new(cfg);
        for i in 0..2000i64 {
            let mid = format!("10.0.{}.{}", (i % 7) / 4, i % 7);
            d.observe(&run_via(i, &mid, Some(10.0)));
        }
        assert!(d.state().changes.len() <= 256);
        assert!(d.state().paths.len() <= 4);
    }

    // --- bounded memory ----------------------------------------------------

    #[test]
    fn known_paths_are_bounded_and_evict_least_recently_seen() {
        let cfg = DetectorConfig {
            max_known_paths: 3,
            confirm_runs: 1,
            ..Default::default()
        };
        let mut d = Detector::new(cfg);
        let mut t = 0;
        feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(10.0)));
        let first = d.current_path().unwrap().id.clone();
        for i in 3..40 {
            let mid = format!("10.0.0.{i}");
            feed(&mut d, &mut t, 1, |t| run_via(t, &mid, Some(10.0)));
            assert!(d.known_paths().len() <= 3);
            let cur = d.current_path().unwrap();
            assert_eq!(cur.path.hops[1].addrs[0].to_string(), mid);
        }
        assert!(d.known_paths().iter().all(|k| k.id != first));
    }

    #[test]
    fn current_and_candidate_are_never_evicted() {
        let cfg = DetectorConfig {
            max_known_paths: 2,
            confirm_runs: 3,
            ..Default::default()
        };
        let mut d = Detector::new(cfg);
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        let cur = d.current_path().unwrap().id.clone();
        // Old current path is the least recently seen one while a candidate builds up.
        for i in 0..2 {
            feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.9", Some(10.0)));
            assert!(d.known_paths().iter().any(|k| k.id == cur), "run {i}");
        }
        let ev = feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.9", Some(10.0)));
        assert_eq!(ev.len(), 1);
        assert_eq!(d.known_paths().len(), 2);
    }

    #[test]
    fn max_known_paths_zero_does_not_panic_or_lose_current() {
        let cfg = DetectorConfig {
            max_known_paths: 0,
            confirm_runs: 1,
            ..Default::default()
        };
        let mut d = Detector::new(cfg);
        for i in 0..10 {
            d.observe(&run_via(i, &format!("10.0.0.{i}"), Some(10.0)));
            assert!(d.current_path().is_some());
        }
        assert_eq!(d.known_paths().len(), 1);
    }

    // --- RTT ---------------------------------------------------------------

    fn warm(d: &mut Detector, t: &mut i64, n: usize, rtt: f64) {
        let ev = feed(d, t, n, |t| run_via(t, "10.0.0.2", Some(rtt)));
        assert!(ev.is_empty());
    }

    #[test]
    fn rtt_degradation_fires_once_after_confirm_runs() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 10.0);
        assert!(feed(&mut d, &mut t, 2, |t| run_via(t, "10.0.0.2", Some(60.0))).is_empty());
        let ev = feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(60.0)));
        assert_eq!(kinds(&ev), vec![ChangeKind::RttDegradation]);
        let e = &ev[0];
        let id = d.current_path().unwrap().id.clone();
        assert_eq!(e.from_path.as_deref(), Some(id.as_str()));
        assert_eq!(e.to_path.as_deref(), Some(id.as_str()));
        assert!(!e.flapping);
        assert!((e.details["baseline_rtt_ms"].as_f64().unwrap() - 10.0).abs() < 1e-9);
        assert_eq!(e.details["current_rtt_ms"].as_f64(), Some(60.0));
        assert!(feed(&mut d, &mut t, 10, |t| run_via(t, "10.0.0.2", Some(60.0))).is_empty());
    }

    #[test]
    fn rtt_needs_consecutive_breaches() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 10.0);
        for _ in 0..5 {
            feed(&mut d, &mut t, 2, |t| run_via(t, "10.0.0.2", Some(60.0)));
            let ev = feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(10.0)));
            assert!(ev.is_empty());
        }
    }

    #[test]
    fn rtt_needs_both_ratio_and_absolute_increase() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 1.0);
        // 10x the baseline but only +9 ms: below rtt_min_increase_ms.
        assert!(feed(&mut d, &mut t, 10, |t| run_via(t, "10.0.0.2", Some(10.0))).is_empty());

        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 100.0);
        // +30 ms but only 1.3x: below rtt_ratio.
        assert!(feed(&mut d, &mut t, 10, |t| run_via(t, "10.0.0.2", Some(130.0))).is_empty());
    }

    #[test]
    fn rtt_waits_for_min_samples() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 1, 10.0);
        // Only one sample so far: a spike is not evaluated.
        assert!(feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(500.0))).is_empty());
    }

    #[test]
    fn rtt_recovery_fires_once_after_confirm_runs() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 10.0);
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(60.0)));
        assert!(feed(&mut d, &mut t, 2, |t| run_via(t, "10.0.0.2", Some(11.0))).is_empty());
        let ev = feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(11.0)));
        assert_eq!(kinds(&ev), vec![ChangeKind::RttRecovery]);
        assert!(feed(&mut d, &mut t, 10, |t| run_via(t, "10.0.0.2", Some(11.0))).is_empty());
    }

    #[test]
    fn rtt_baseline_is_frozen_while_degraded() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 10.0);
        feed(&mut d, &mut t, 50, |t| run_via(t, "10.0.0.2", Some(80.0)));
        let b = d.state().rtt.baseline.unwrap();
        assert!((b - 10.0).abs() < 1e-9, "{b}");
        // Interrupted recovery does not move the baseline either.
        feed(&mut d, &mut t, 2, |t| run_via(t, "10.0.0.2", Some(10.0)));
        feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(80.0)));
        assert!((d.state().rtt.baseline.unwrap() - 10.0).abs() < 1e-9);
        // Recovery needs three consecutive normal runs after that.
        let ev = feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        assert_eq!(kinds(&ev), vec![ChangeKind::RttRecovery]);
    }

    #[test]
    fn slow_drift_is_absorbed_by_the_baseline() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 10.0);
        let mut rtt = 10.0;
        let mut ev = Vec::new();
        for _ in 0..300 {
            rtt += 0.05;
            ev.extend(feed(&mut d, &mut t, 1, |t| {
                run_via(t, "10.0.0.2", Some(rtt))
            }));
        }
        assert!(ev.is_empty(), "{ev:?}");
    }

    #[test]
    fn rtt_baseline_resets_on_path_change() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 10.0);
        let ev = feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.9", Some(200.0)));
        assert_eq!(kinds(&ev), vec![ChangeKind::IpPath]);
        // The new path's baseline starts at the new level: no degradation.
        assert!(feed(&mut d, &mut t, 20, |t| run_via(t, "10.0.0.9", Some(200.0))).is_empty());
        assert!((d.state().rtt.baseline.unwrap() - 200.0).abs() < 1e-9);
    }

    #[test]
    fn rtt_not_sampled_from_candidate_or_unreached_runs() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 10.0);
        let samples = d.state().rtt.samples;
        feed(&mut d, &mut t, 2, |t| run_via(t, "10.0.0.9", Some(500.0)));
        feed(&mut d, &mut t, 1, |t| partial(t, "10.0.0.2"));
        assert_eq!(d.state().rtt.samples, samples);
        assert!((d.state().rtt.baseline.unwrap() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn garbage_rtt_is_ignored() {
        let mut d = detector();
        let mut t = 0;
        warm(&mut d, &mut t, 10, 10.0);
        let before = d.state().clone();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -5.0] {
            let ev = feed(&mut d, &mut t, 5, |t| run_via(t, "10.0.0.2", Some(bad)));
            assert!(ev.is_empty());
        }
        assert_eq!(d.state().rtt, before.rtt);
        let ev = feed(&mut d, &mut t, 5, |t| run_via(t, "10.0.0.2", None));
        assert!(ev.is_empty());
        assert_eq!(d.state().rtt, before.rtt);
    }

    #[test]
    fn nan_baseline_cannot_be_created_from_first_sample() {
        let mut d = detector();
        d.observe(&run_via(0, "10.0.0.2", Some(f64::NAN)));
        assert_eq!(d.state().rtt.baseline, None);
        d.observe(&run_via(1, "10.0.0.2", Some(7.0)));
        assert_eq!(d.state().rtt.baseline, Some(7.0));
    }

    #[test]
    fn broken_config_values_do_not_panic() {
        let cfg = DetectorConfig {
            rtt_ewma_alpha: f64::NAN,
            rtt_ratio: f64::NAN,
            rtt_min_increase_ms: f64::INFINITY,
            rtt_confirm_runs: 0,
            unreachable_confirm_runs: 0,
            flap_window_ms: i64::MAX,
            ..Default::default()
        };
        let mut d = Detector::new(cfg);
        let mut t = i64::MIN + 1;
        for i in 0..20 {
            d.observe(&run_via(
                t,
                if i % 2 == 0 { "10.0.0.2" } else { "10.0.0.3" },
                Some(10.0),
            ));
            t = t.saturating_add(MIN);
        }
        d.observe(&lost(i64::MAX));
    }

    // --- reachability ------------------------------------------------------

    #[test]
    fn unreachable_fires_once_then_reachable_on_first_success() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        assert!(feed(&mut d, &mut t, 2, |t| partial(t, "10.0.0.2")).is_empty());
        let ev = feed(&mut d, &mut t, 1, |t| partial(t, "10.0.0.2"));
        assert_eq!(kinds(&ev), vec![ChangeKind::Unreachable]);
        let id = d.current_path().unwrap().id.clone();
        assert_eq!(ev[0].from_path.as_deref(), Some(id.as_str()));
        assert!(feed(&mut d, &mut t, 10, lost).is_empty());
        let ev = feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(10.0)));
        assert_eq!(kinds(&ev), vec![ChangeKind::Reachable]);
        assert!(feed(&mut d, &mut t, 5, |t| run_via(t, "10.0.0.2", Some(10.0))).is_empty());
    }

    #[test]
    fn single_miss_is_not_unreachable() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        for _ in 0..5 {
            assert!(feed(&mut d, &mut t, 2, lost).is_empty());
            assert!(feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(10.0))).is_empty());
        }
    }

    #[test]
    fn never_reached_target_is_not_down() {
        let mut d = detector();
        let mut t = 0;
        assert!(feed(&mut d, &mut t, 20, |t| partial(t, "10.0.0.2")).is_empty());
        assert!(feed(&mut d, &mut t, 20, lost).is_empty());
        let ev = feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(10.0)));
        assert!(
            ev.is_empty(),
            "first success of a never-reached target is not a recovery"
        );
    }

    #[test]
    fn unreachable_without_any_hops_works_without_a_current_path_change() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 1, |t| run_via(t, "10.0.0.2", Some(10.0)));
        let ev = feed(&mut d, &mut t, 3, lost);
        assert_eq!(kinds(&ev), vec![ChangeKind::Unreachable]);
    }

    #[test]
    fn partial_path_change_while_unreachable_needs_confirmation_too() {
        let mut d = detector();
        let mut t = 0;
        feed(&mut d, &mut t, 3, |t| run_via(t, "10.0.0.2", Some(10.0)));
        // Blackholed at a different router: the partial path is not equivalent.
        let ev = feed(&mut d, &mut t, 3, |t| partial(t, "10.0.0.77"));
        assert_eq!(
            kinds(&ev),
            vec![ChangeKind::IpPath, ChangeKind::Unreachable]
        );
    }

    // --- robustness --------------------------------------------------------

    #[test]
    fn out_of_order_timestamps_do_not_panic_or_regress_bookkeeping() {
        let mut d = detector();
        d.observe(&run_via(10_000, "10.0.0.2", Some(10.0)));
        d.observe(&run_via(5_000, "10.0.0.2", Some(10.0)));
        d.observe(&run_via(20_000, "10.0.0.2", Some(10.0)));
        d.observe(&run_via(15_000, "10.0.0.2", Some(10.0)));
        let cur = d.current_path().unwrap();
        assert_eq!(
            (cur.first_seen_ms, cur.last_seen_ms, cur.seen_count),
            (5_000, 20_000, 4)
        );
        let mut t = 100_000;
        feed(&mut d, &mut t, 3, |t| run_via(-t, "10.0.0.9", Some(10.0)));
    }

    #[test]
    fn extreme_timestamps_do_not_overflow() {
        let mut d = detector();
        for at in [i64::MIN, i64::MAX, 0, i64::MIN, i64::MAX] {
            for mid in ["10.0.0.2", "10.0.0.3", "10.0.0.3", "10.0.0.3"] {
                d.observe(&run_via(at, mid, Some(10.0)));
            }
        }
    }

    #[test]
    fn odd_observations_do_not_panic() {
        let mut d = detector();
        let mut weird = run_via(0, "10.0.0.2", Some(10.0));
        weird.hops.reverse();
        weird.hops.push(hop(0, &["10.9.9.9"], None, None));
        weird
            .hops
            .push(hop(200, &["10.9.9.8", "10.9.9.8"], Some(0), Some(f64::NAN)));
        d.observe(&weird);
        d.observe(&RunObservation {
            hops: vec![],
            dest_reached: true,
            ..lost(1)
        });
        let mut v6 = run_via(2, "2001:db8::1", Some(10.0));
        v6.resolved_ip = "2001:db8::99".parse().unwrap();
        v6.hops[2] = hop(3, &["2001:db8::99"], None, Some(3.0));
        v6.hops[0] = hop(1, &["fe80::1"], None, None);
        d.observe(&v6);
        let mut dup = run_via(3, "10.0.0.2", Some(10.0));
        dup.hops[1] = hop(2, &["10.0.0.2", "10.0.0.2", "10.0.0.2"], None, None);
        d.observe(&dup);
    }

    #[test]
    fn deterministic_for_the_same_input() {
        let script: Vec<RunObservation> = (0..60)
            .map(|i| match i % 7 {
                0..=2 => run_via(i * MIN, "10.0.0.2", Some(10.0 + i as f64)),
                3 => lost(i * MIN),
                4 => partial(i * MIN, "10.0.0.2"),
                _ => run_via(i * MIN, "10.0.0.9", Some(10.0)),
            })
            .collect();
        let play = || {
            let mut d = detector();
            let outs: Vec<_> = script.iter().map(|r| d.observe(r)).collect();
            (outs, d.state().clone())
        };
        assert_eq!(play(), play());
    }

    // --- persistence -------------------------------------------------------

    #[test]
    fn state_deserializes_from_empty_object_and_default_round_trips() {
        let s: DetectorState = serde_json::from_str("{}").unwrap();
        assert_eq!(s, DetectorState::default());
        let json = serde_json::to_string(&DetectorState::default()).unwrap();
        assert_eq!(serde_json::from_str::<DetectorState>(&json).unwrap(), s);
        let d = Detector::with_state(DetectorConfig::default(), s);
        assert!(d.current_path().is_none());
    }

    #[test]
    fn state_ignores_unknown_fields_and_partial_objects() {
        let s: DetectorState = serde_json::from_str(r#"{"future_field": 1, "rtt": {}}"#).unwrap();
        assert_eq!(s, DetectorState::default());
    }

    #[test]
    fn serde_round_trip_preserves_behaviour_exactly() {
        let script: Vec<RunObservation> = (0..80)
            .map(|i| {
                let rtt = 10.0 + (i as f64 * 0.37).sin() * 3.0 + if i > 50 { 70.0 } else { 0.0 };
                match i {
                    20..=22 => run_via(i * MIN, "10.0.0.9", Some(rtt)),
                    30..=33 => lost(i * MIN),
                    _ => run_via(i * MIN, "10.0.0.2", Some(rtt)),
                }
            })
            .collect();

        let mut straight = detector();
        let expected: Vec<_> = script.iter().map(|r| straight.observe(r)).collect();

        let mut restarted = detector();
        let mut got = Vec::new();
        for r in &script {
            got.push(restarted.observe(r));
            let json = serde_json::to_string(restarted.state()).unwrap();
            let state: DetectorState = serde_json::from_str(&json).unwrap();
            assert_eq!(&state, restarted.state(), "state changed in round trip");
            restarted = Detector::with_state(DetectorConfig::default(), state);
        }
        assert_eq!(expected, got);
        assert_eq!(straight.state(), restarted.state());
        assert!(expected.iter().any(|o| !o.events.is_empty()));
    }

    #[test]
    fn state_json_is_bounded_after_many_runs() {
        let mut d = detector();
        let mut t = 0;
        for i in 0..3000 {
            let mid = format!("10.0.{}.{}", (i / 200) % 50, i % 200);
            feed(&mut d, &mut t, 1, |t| run_via(t, &mid, Some(10.0)));
        }
        let json = serde_json::to_string(d.state()).unwrap();
        assert!(json.len() < 100_000, "{}", json.len());
        assert!(d.known_paths().len() <= 32);
    }

    #[test]
    fn corrupt_state_with_dangling_ids_is_repaired() {
        let mut d = detector();
        d.observe(&run_via(0, "10.0.0.2", Some(10.0)));
        let mut state = d.state().clone();
        state.current = Some("deadbeefdeadbeef".into());
        state.candidate = Some(Candidate {
            id: "feedfeedfeedfeed".into(),
            runs: 9,
        });
        let mut d = Detector::with_state(DetectorConfig::default(), state);
        assert!(d.current_path().is_none());
        let out = d.observe(&run_via(1, "10.0.0.2", Some(10.0)));
        assert!(out.events.is_empty());
        assert!(d.current_path().is_some());
    }

    #[test]
    fn accessors_reflect_construction() {
        let cfg = DetectorConfig {
            confirm_runs: 7,
            ..Default::default()
        };
        let d = Detector::new(cfg.clone());
        assert_eq!(d.config(), &cfg);
        assert_eq!(d.state(), &DetectorState::default());
    }
}
