//! The scheduler: one tokio task per target, reconciled against the
//! configuration.
//!
//! Each tick resolves the host, applies the safety policy, traces, enriches
//! with ASNs, feeds the route-change detector, stores the run in one
//! transaction and wakes the link.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Result;
use mtr_core::safety::{self, SafetyPolicy};
use mtr_core::{Detector, DetectorConfig};
use mtr_proto as pb;
use rand::Rng;
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::asn::AsnResolver;
use crate::config::{Settings, TargetSpec};
use crate::probe::{ProbeError, ProbeRequest, Prober};
use crate::resolve::resolve_host;
use crate::store::Store;
use crate::store::config_store::{self, load_detector_state};
use crate::store::runs::{RunRecord, store_run};

/// Everything a target task needs.
#[derive(Clone)]
struct Deps {
    store: Store,
    prober: Arc<dyn Prober>,
    asn: Arc<AsnResolver>,
    permits: Arc<Semaphore>,
    outbox_notify: Arc<Notify>,
    stagger: bool,
    /// Scheduled runs that never started because the previous run of the
    /// same target was still busy (see [`Scheduler::skipped_ticks`]).
    skipped_ticks: Arc<AtomicU64>,
}

/// What makes a running task obsolete.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskKey {
    spec: TargetSpec,
    confirm_runs: u32,
    allow_private: bool,
}

struct Running {
    key: TaskKey,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

/// Owns the per-target tasks.
pub struct Scheduler {
    deps: Deps,
    max_concurrent_traces: usize,
    local_allow_private: bool,
    server_allow_private: AtomicBool,
    root: CancellationToken,
    tasks: Mutex<HashMap<String, Running>>,
}

/// Builder options for [`Scheduler`].
pub struct SchedulerOptions {
    /// Maximum concurrent traces across all targets.
    pub max_concurrent_traces: usize,
    /// The agent-local `--allow-private-targets` ceiling.
    pub local_allow_private: bool,
    /// Spread the first run randomly over the interval (always on in
    /// production; tests turn it off).
    pub stagger: bool,
}

impl Scheduler {
    /// Creates an idle scheduler.
    pub fn new(
        store: Store,
        prober: Arc<dyn Prober>,
        asn: Arc<AsnResolver>,
        opts: &SchedulerOptions,
    ) -> Scheduler {
        let max_concurrent_traces = opts.max_concurrent_traces.max(1);
        Scheduler {
            deps: Deps {
                store,
                prober,
                asn,
                permits: Arc::new(Semaphore::new(max_concurrent_traces)),
                outbox_notify: Arc::new(Notify::new()),
                stagger: opts.stagger,
                skipped_ticks: Arc::new(AtomicU64::new(0)),
            },
            max_concurrent_traces,
            local_allow_private: opts.local_allow_private,
            server_allow_private: AtomicBool::new(false),
            root: CancellationToken::new(),
            tasks: Mutex::new(HashMap::new()),
        }
    }

    /// Notified whenever a run (and therefore outbox rows) was stored.
    pub fn outbox_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.deps.outbox_notify)
    }

    /// Runs that were skipped because the agent could not keep up with the
    /// configured intervals since it started.
    pub fn skipped_ticks(&self) -> u64 {
        self.deps.skipped_ticks.load(Ordering::Relaxed)
    }

    fn lock_tasks(&self) -> MutexGuard<'_, HashMap<String, Running>> {
        self.tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Number of targets currently scheduled.
    pub fn active_targets(&self) -> usize {
        self.lock_tasks().len()
    }

    /// The effective policy for the given server settings: private targets
    /// need both the server setting and the local flag.
    fn policy(&self, settings: &Settings) -> SafetyPolicy {
        SafetyPolicy {
            allow_private: settings.allow_private_targets && self.local_allow_private,
        }
    }

    /// The policy currently in force (used for ad-hoc traces too).
    pub fn current_policy(&self) -> SafetyPolicy {
        SafetyPolicy {
            allow_private: self.server_allow_private.load(Ordering::Relaxed)
                && self.local_allow_private,
        }
    }

    /// Starts the targets persisted by an earlier run, re-validating them
    /// against the current policy. Returns the persisted config version.
    ///
    /// # Errors
    /// Fails when the database cannot be read.
    pub async fn start_persisted(&self) -> Result<u64> {
        let cfg = self
            .deps
            .store
            .run(|c| config_store::load_config(c))
            .await?;
        let policy = self.policy(&cfg.settings);
        let mut valid = Vec::new();
        for t in cfg.targets {
            let verdict = t
                .revalidate(&policy)
                .and_then(|()| self.check_supported(&t));
            match verdict {
                Ok(()) => valid.push(t),
                Err(reason) => {
                    tracing::warn!(target_id = %t.id, host = %t.host, %reason, "not scheduling persisted target");
                }
            }
        }
        self.reconcile(valid, &cfg.settings);
        Ok(cfg.version)
    }

    /// Applies a `ConfigUpdate`: validates, persists, reconciles. Returns the
    /// rejected targets for the `ConfigAck`.
    ///
    /// # Errors
    /// Fails (and changes nothing) when the configuration cannot be persisted.
    pub async fn apply_config(&self, update: &pb::ConfigUpdate) -> Result<Vec<pb::RejectedTarget>> {
        let settings = Settings::from_proto(update.settings.as_ref());
        let policy = self.policy(&settings);
        let mut accepted: Vec<TargetSpec> = Vec::new();
        let mut rejected = Vec::new();
        for t in &update.targets {
            let verdict = if accepted.iter().any(|a| a.id == t.id) {
                Err("duplicate target id".to_string())
            } else if accepted.len() >= safety::limits::MAX_TARGETS_PER_AGENT {
                Err(format!(
                    "too many targets (limit {})",
                    safety::limits::MAX_TARGETS_PER_AGENT
                ))
            } else {
                TargetSpec::from_proto(t, &policy).and_then(|spec| {
                    self.check_supported(&spec)?;
                    Ok(spec)
                })
            };
            match verdict {
                Ok(spec) => {
                    if spec.multipath_ignored() {
                        tracing::warn!(
                            target_id = %spec.id,
                            protocol = spec.protocol.as_str(),
                            "multipath strategy has no effect on this protocol (UDP only)"
                        );
                    }
                    accepted.push(spec);
                }
                Err(reason) => {
                    tracing::warn!(target_id = %t.id, host = %t.host, %reason, "rejecting target");
                    rejected.push(pb::RejectedTarget {
                        target_id: t.id.clone(),
                        reason,
                    });
                }
            }
        }
        let version = update.version;
        let to_save = accepted.clone();
        // Once the scheduler is shut down nothing may change the persisted
        // configuration behind the back of the (stopped) tasks.
        let root = self.root.clone();
        self.deps
            .store
            .run(move |c| {
                anyhow::ensure!(!root.is_cancelled(), "scheduler is shut down");
                config_store::save_config(c, version, &to_save, &settings)
            })
            .await?;
        self.reconcile(accepted, &settings);
        Ok(rejected)
    }

    /// Refuses a target whose protocol cannot work with the prober's socket
    /// mode, instead of letting it record 100% loss on every run.
    fn check_supported(&self, spec: &TargetSpec) -> Result<(), String> {
        match self.deps.prober.unsupported(spec.protocol) {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    /// Starts new targets, stops removed ones and restarts changed ones.
    pub fn reconcile(&self, specs: Vec<TargetSpec>, settings: &Settings) {
        let allow_private = settings.allow_private_targets && self.local_allow_private;
        self.server_allow_private
            .store(settings.allow_private_targets, Ordering::Relaxed);
        let confirm_runs = settings.confirm_runs();
        let demand = capacity_demand(&specs);
        if demand > self.max_concurrent_traces as f64 {
            tracing::warn!(
                targets = specs.len(),
                needed_concurrent_traces = format!("{demand:.1}"),
                max_concurrent_traces = self.max_concurrent_traces,
                "the configured targets need more concurrent traces than allowed; runs will be \
                 skipped (raise --max-concurrent-traces or lengthen intervals)"
            );
        }
        let mut tasks = self.lock_tasks();

        let wanted: std::collections::HashSet<&str> = specs.iter().map(|s| s.id.as_str()).collect();
        tasks.retain(|id, running| {
            let keep = wanted.contains(id.as_str());
            if !keep {
                tracing::info!(target_id = %id, "stopping removed target");
                running.cancel.cancel();
                running.handle.abort();
            }
            keep
        });

        for spec in specs {
            let key = TaskKey {
                spec: spec.clone(),
                confirm_runs,
                allow_private,
            };
            if let Some(existing) = tasks.get(&spec.id) {
                if existing.key == key {
                    continue;
                }
                tracing::info!(target_id = %spec.id, "restarting changed target");
                existing.cancel.cancel();
                existing.handle.abort();
            } else {
                tracing::info!(target_id = %spec.id, host = %spec.host, "starting target");
            }
            let cancel = self.root.child_token();
            let handle = tokio::spawn(target_loop(self.deps.clone(), key.clone(), cancel.clone()));
            tasks.insert(
                spec.id.clone(),
                Running {
                    key,
                    cancel,
                    handle,
                },
            );
        }
    }

    /// Stops every target task.
    pub fn shutdown(&self) {
        self.root.cancel();
        let mut tasks = self.lock_tasks();
        for (_, running) in tasks.drain() {
            running.handle.abort();
        }
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn target_loop(deps: Deps, key: TaskKey, cancel: CancellationToken) {
    let spec = &key.spec;
    let policy = SafetyPolicy {
        allow_private: key.allow_private,
    };
    let config = DetectorConfig {
        confirm_runs: key.confirm_runs,
        ..DetectorConfig::default()
    };
    let target_id = spec.id.clone();
    let state = match deps
        .store
        .run(move |c| load_detector_state(c, &target_id))
        .await
    {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(target_id = %spec.id, error = %e, "cannot load detector state; starting fresh");
            None
        }
    };
    let mut detector = match state {
        Some(s) => Detector::with_state(config, s),
        None => Detector::new(config),
    };

    let period = Duration::from_secs(u64::from(spec.interval_s.max(1)));
    let offset = if deps.stagger {
        Duration::from_millis(rand::rng().random_range(0..period.as_millis().max(1) as u64))
    } else {
        Duration::ZERO
    };
    let mut ticker = tokio::time::interval_at(Instant::now() + offset, period);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut ticks = TickAccounting::new(period);

    loop {
        let scheduled = tokio::select! {
            () = cancel.cancelled() => return,
            scheduled = ticker.tick() => scheduled,
        };
        let missed = ticks.observe(scheduled);
        if missed > 0 {
            deps.skipped_ticks.fetch_add(missed, Ordering::Relaxed);
            if let Some(total) = ticks.should_warn(Instant::now()) {
                tracing::warn!(
                    target_id = %spec.id,
                    host = %spec.host,
                    interval_s = spec.interval_s,
                    skipped_runs = total,
                    "agent cannot keep up with this target's interval; runs were skipped \
                     (raise --max-concurrent-traces, lower rounds or lengthen the interval)"
                );
            }
        }
        let outcome = tokio::select! {
            () = cancel.cancelled() => return,
            r = run_target_once(&deps, spec, &policy, &mut detector, &cancel) => r,
        };
        match outcome {
            Ok(()) => deps.outbox_notify.notify_one(),
            Err(RunError::Cancelled) => return,
            Err(RunError::Skipped(reason)) => {
                tracing::warn!(target_id = %spec.id, host = %spec.host, %reason, "run skipped");
            }
        }
    }
}

/// Minimum time between two skipped-run warnings of one target.
const SKIP_WARN_EVERY: Duration = Duration::from_secs(600);

/// Counts the runs a target's ticker skipped. With
/// `MissedTickBehavior::Skip` ticks stay on the original grid, so the gap
/// between two consecutive scheduled instants says how many were dropped.
struct TickAccounting {
    period: Duration,
    previous: Option<Instant>,
    /// Skipped runs not yet reported in a warning.
    unreported: u64,
    last_warn: Option<Instant>,
}

impl TickAccounting {
    fn new(period: Duration) -> Self {
        Self {
            period,
            previous: None,
            unreported: 0,
            last_warn: None,
        }
    }

    /// Records the scheduled instant of a tick and returns how many ticks
    /// were skipped since the previous one.
    fn observe(&mut self, scheduled: Instant) -> u64 {
        let missed = self.previous.map_or(0, |prev| {
            let gap = scheduled.saturating_duration_since(prev);
            let periods = gap.as_nanos() / self.period.as_nanos().max(1);
            u64::try_from(periods.saturating_sub(1)).unwrap_or(u64::MAX)
        });
        self.previous = Some(scheduled);
        self.unreported = self.unreported.saturating_add(missed);
        missed
    }

    /// The number of skipped runs to put in a warning, or `None` when one
    /// was logged recently. The first skip is always reported.
    fn should_warn(&mut self, now: Instant) -> Option<u64> {
        if self.unreported == 0 {
            return None;
        }
        if self
            .last_warn
            .is_some_and(|at| now.saturating_duration_since(at) < SKIP_WARN_EVERY)
        {
            return None;
        }
        self.last_warn = Some(now);
        Some(std::mem::take(&mut self.unreported))
    }
}

/// Average number of traces running at the same time that `specs` need: a
/// trace takes about one second per round, so a target occupies
/// `rounds / interval` slots. With the demand above the concurrency limit,
/// ticks are skipped.
fn capacity_demand(specs: &[TargetSpec]) -> f64 {
    specs
        .iter()
        .map(|s| f64::from(s.rounds) / f64::from(s.interval_s.max(1)))
        .sum()
}

#[derive(Debug)]
enum RunError {
    Cancelled,
    Skipped(String),
}

async fn run_target_once(
    deps: &Deps,
    spec: &TargetSpec,
    policy: &SafetyPolicy,
    detector: &mut Detector,
    cancel: &CancellationToken,
) -> Result<(), RunError> {
    let ip = resolve_host(&spec.host, spec.address_family, policy)
        .await
        .map_err(RunError::Skipped)?;

    // The permit travels with the request: the prober keeps it until its
    // blocking work is over, so aborting this task (reconfiguration, shutdown)
    // cannot let more traces run than the cap allows.
    let permit = Arc::new(
        deps.permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| RunError::Cancelled)?,
    );
    let mut obs = deps
        .prober
        .trace(ProbeRequest {
            target_id: spec.id.clone(),
            flow_key: spec.id.clone(),
            first_sequence: None,
            ip,
            protocol: spec.protocol,
            port: spec.port,
            rounds: spec.rounds,
            max_ttl: spec.max_ttl,
            multipath: spec.multipath,
            cancel: cancel.clone(),
            on_round: None,
            hold: Some(Arc::clone(&permit)),
        })
        .await
        .map_err(|e| match e {
            ProbeError::Cancelled => RunError::Cancelled,
            ProbeError::Failed(msg) => RunError::Skipped(format!("trace failed: {msg}")),
        })?;
    drop(permit);

    deps.asn.enrich(&mut obs.hops).await;

    // Observe on a copy: the live detector only advances when the run was
    // durably stored, so state and database never diverge.
    let mut next = detector.clone();
    let out = next.observe(&obs);
    let record = RunRecord::new(obs, out, &next)
        .map_err(|e| RunError::Skipped(format!("cannot serialise run: {e}")))?;
    // A task that was cancelled meanwhile (target removed or changed) must
    // not write: its rows would outlive the target it belongs to. The check
    // runs on the database thread, right before the write.
    let store_cancel = cancel.clone();
    let stored = deps
        .store
        .run(move |c| {
            if store_cancel.is_cancelled() {
                return Ok(false);
            }
            store_run(c, &record).map(|_| true)
        })
        .await
        .map_err(|e| RunError::Skipped(format!("cannot store run: {e}")))?;
    if !stored {
        return Err(RunError::Cancelled);
    }
    *detector = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::asn::AsnResolver;
    use crate::config::{Family, Multipath, Proto};
    use crate::probe::fake::FakeProber;
    use crate::store::outbox;
    use crate::store::queries::query_runs;
    use crate::store::testutil::temp_store;

    fn target(id: &str, host: &str, interval: u32) -> pb::Target {
        TargetSpec {
            id: id.into(),
            host: host.into(),
            protocol: Proto::Icmp,
            port: 0,
            interval_s: interval,
            rounds: 3,
            max_ttl: 10,
            multipath: Multipath::Paris,
            address_family: Family::Any,
        }
        .to_proto()
    }

    fn update(version: u64, targets: Vec<pb::Target>, allow_private: bool) -> pb::ConfigUpdate {
        pb::ConfigUpdate {
            version,
            targets,
            settings: Some(pb::AgentSettings {
                retention_days: 7,
                confirm_runs: 2,
                allow_private_targets: allow_private,
            }),
        }
    }

    fn scheduler(store: &Store, prober: Arc<FakeProber>, local_private: bool) -> Scheduler {
        Scheduler::new(
            store.clone(),
            prober,
            Arc::new(AsnResolver::disabled()),
            &SchedulerOptions {
                max_concurrent_traces: 2,
                local_allow_private: local_private,
                stagger: false,
            },
        )
    }

    async fn wait_for<F: Fn() -> bool>(f: F) {
        for _ in 0..200 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("condition not reached in time");
    }

    async fn run_count(store: &Store, id: &str) -> usize {
        let id = id.to_string();
        store
            .run(move |c| query_runs(c, &id, 0, i64::MAX, 500, false))
            .await
            .expect("query")
            .len()
    }

    #[tokio::test]
    async fn runs_targets_and_fills_outbox() {
        let (_d, store) = temp_store();
        let prober = FakeProber::new();
        let sched = scheduler(&store, prober.clone(), true);
        let rejected = sched
            .apply_config(&update(5, vec![target("t1", "10.9.9.9", 10)], true))
            .await
            .expect("apply");
        assert!(rejected.is_empty());
        assert_eq!(sched.active_targets(), 1);
        wait_for(|| prober.count() >= 1).await;
        // Wait until the run is stored.
        for _ in 0..200 {
            if run_count(&store, "t1").await >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(run_count(&store, "t1").await >= 1);
        let events = store
            .run(|c| outbox::after(c, 0, 100))
            .await
            .expect("outbox");
        assert!(events.len() >= 2, "path_observed + run_summary expected");
        let cfg = store
            .run(|c| config_store::load_config(c))
            .await
            .expect("cfg");
        assert_eq!((cfg.version, cfg.targets.len()), (5, 1));
        sched.shutdown();
    }

    #[tokio::test]
    async fn rejects_unsafe_targets_but_keeps_valid_ones() {
        let (_d, store) = temp_store();
        let prober = FakeProber::new();
        let sched = scheduler(&store, prober, true);
        let mut bad_rounds = target("bad-rounds", "1.1.1.1", 30);
        bad_rounds.rounds = 1000;
        let rejected = sched
            .apply_config(&update(
                1,
                vec![
                    target("ok", "1.1.1.1", 30),
                    target("private", "192.168.1.1", 30),
                    bad_rounds,
                    target("ok", "8.8.8.8", 30),
                    target("fast", "1.1.1.1", 1),
                ],
                false,
            ))
            .await
            .expect("apply");
        let mut ids: Vec<&str> = rejected.iter().map(|r| r.target_id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["bad-rounds", "fast", "ok", "private"]);
        assert!(rejected.iter().all(|r| !r.reason.is_empty()));
        assert_eq!(sched.active_targets(), 1);
        sched.shutdown();
    }

    #[tokio::test]
    async fn targets_the_prober_cannot_serve_are_rejected_with_a_reason() {
        let (_d, store) = temp_store();
        let prober = FakeProber::new();
        prober.unsupported.lock().expect("lock").push(Proto::Udp);
        let sched = scheduler(&store, prober.clone(), true);
        let mut udp = target("udp", "1.1.1.1", 30);
        udp.protocol = pb::Protocol::Udp as i32;
        let rejected = sched
            .apply_config(&update(
                1,
                vec![target("icmp", "1.1.1.1", 30), udp.clone()],
                false,
            ))
            .await
            .expect("apply");
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].target_id, "udp");
        assert!(
            rejected[0].reason.contains("not supported"),
            "{}",
            rejected[0].reason
        );
        assert_eq!(sched.active_targets(), 1);

        // Targets persisted before the mode changed are not scheduled either.
        sched.shutdown();
        let (_d2, store2) = temp_store();
        let first = scheduler(&store2, FakeProber::new(), true);
        first
            .apply_config(&update(1, vec![udp], false))
            .await
            .expect("apply");
        first.shutdown();
        let second = scheduler(&store2, prober, true);
        second.start_persisted().await.expect("resume");
        assert_eq!(second.active_targets(), 0);
        second.shutdown();
    }

    fn spec(rounds: u32, interval_s: u32) -> TargetSpec {
        TargetSpec {
            id: "t".into(),
            host: "10.9.9.9".into(),
            protocol: Proto::Icmp,
            port: 0,
            interval_s,
            rounds,
            max_ttl: 10,
            multipath: Multipath::Paris,
            address_family: Family::Any,
        }
    }

    #[test]
    fn capacity_demand_is_rounds_over_interval() {
        // 50 targets, 10 rounds every 60 s need 8.3 concurrent traces:
        // more than the old default of 4, within the new one of 8 plus
        // headroom.
        let specs: Vec<TargetSpec> = (0..50).map(|_| spec(10, 60)).collect();
        let demand = capacity_demand(&specs);
        assert!((demand - 500.0 / 60.0).abs() < 1e-9, "{demand}");
        assert!(capacity_demand(&[]).abs() < f64::EPSILON);
    }

    #[test]
    fn tick_accounting_counts_skipped_grid_points() {
        let period = Duration::from_secs(10);
        let t0 = Instant::now();
        let mut ticks = TickAccounting::new(period);
        assert_eq!(ticks.observe(t0), 0, "the first tick skips nothing");
        assert_eq!(ticks.observe(t0 + period), 0);
        // Ticks at +20 and +30 were dropped.
        assert_eq!(ticks.observe(t0 + period * 4), 2);
        assert_eq!(ticks.observe(t0 + period * 5), 0);
    }

    #[test]
    fn skip_warnings_are_rate_limited_and_accumulate() {
        let period = Duration::from_secs(10);
        let t0 = Instant::now();
        let mut ticks = TickAccounting::new(period);
        ticks.observe(t0);
        assert_eq!(ticks.should_warn(t0), None, "nothing skipped yet");
        assert_eq!(ticks.observe(t0 + period * 3), 2);
        assert_eq!(ticks.should_warn(t0 + period * 3), Some(2));
        // A second skip right after is counted but not reported yet.
        assert_eq!(ticks.observe(t0 + period * 5), 1);
        assert_eq!(ticks.should_warn(t0 + period * 5), None);
        let later = t0 + period * 3 + SKIP_WARN_EVERY;
        assert_eq!(ticks.should_warn(later), Some(1));
        assert_eq!(ticks.should_warn(later), None);
    }

    #[tokio::test]
    async fn a_target_that_outlasts_its_interval_counts_skipped_runs() {
        let (_d, store) = temp_store();
        // One round takes 1.5 s but the target is due every second.
        let prober = FakeProber::with_delay(Duration::from_millis(1500));
        let sched = scheduler(&store, prober.clone(), true);
        let mut slow = spec(1, 1);
        slow.id = "slow".into();
        sched.reconcile(
            vec![slow],
            &Settings::from_proto(Some(&pb::AgentSettings {
                retention_days: 7,
                confirm_runs: 2,
                allow_private_targets: true,
            })),
        );
        for _ in 0..400 {
            if sched.skipped_ticks() > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(sched.skipped_ticks() > 0);
        sched.shutdown();
    }

    #[tokio::test]
    async fn private_targets_need_server_and_local_permission() {
        for (server, local, expect_rejected) in [
            (true, true, false),
            (true, false, true),
            (false, true, true),
        ] {
            let (_d, store) = temp_store();
            let sched = scheduler(&store, FakeProber::new(), local);
            let rejected = sched
                .apply_config(&update(1, vec![target("p", "10.0.0.5", 30)], server))
                .await
                .expect("apply");
            assert_eq!(
                !rejected.is_empty(),
                expect_rejected,
                "server={server} local={local}"
            );
            sched.shutdown();
        }
    }

    #[tokio::test]
    async fn reconcile_starts_stops_and_restarts() {
        let (_d, store) = temp_store();
        let prober = FakeProber::new();
        let sched = scheduler(&store, prober.clone(), true);
        sched
            .apply_config(&update(
                1,
                vec![target("a", "10.0.0.5", 30), target("b", "10.0.0.6", 30)],
                true,
            ))
            .await
            .expect("apply");
        assert_eq!(sched.active_targets(), 2);
        wait_for(|| prober.count() >= 2).await;

        // Remove b, keep a unchanged, add c.
        sched
            .apply_config(&update(
                2,
                vec![target("a", "10.0.0.5", 30), target("c", "10.0.0.7", 30)],
                true,
            ))
            .await
            .expect("apply");
        assert_eq!(sched.active_targets(), 2);
        {
            let tasks = sched.lock_tasks();
            assert!(tasks.contains_key("a") && tasks.contains_key("c") && !tasks.contains_key("b"));
        }
        wait_for(|| {
            prober
                .requests
                .lock()
                .expect("lock")
                .iter()
                .any(|r| r.target_id == "c")
        })
        .await;

        // An unchanged target is not restarted.
        let before = sched.lock_tasks().get("a").map(|r| r.handle.id());
        sched
            .apply_config(&update(
                3,
                vec![target("a", "10.0.0.5", 30), target("c", "10.0.0.7", 30)],
                true,
            ))
            .await
            .expect("apply");
        assert_eq!(sched.lock_tasks().get("a").map(|r| r.handle.id()), before);

        // A changed target is restarted (and probes again immediately).
        let count = prober.count();
        sched
            .apply_config(&update(
                4,
                vec![target("a", "10.0.0.5", 60), target("c", "10.0.0.7", 30)],
                true,
            ))
            .await
            .expect("apply");
        assert_ne!(sched.lock_tasks().get("a").map(|r| r.handle.id()), before);
        wait_for(|| prober.count() > count).await;

        sched
            .apply_config(&update(5, vec![], true))
            .await
            .expect("apply");
        assert_eq!(sched.active_targets(), 0);
    }

    #[tokio::test]
    async fn persisted_config_resumes_offline() {
        let (_d, store) = temp_store();
        {
            let sched = scheduler(&store, FakeProber::new(), true);
            sched
                .apply_config(&update(
                    7,
                    vec![target("a", "10.0.0.5", 30), target("gone", "10.0.0.6", 30)],
                    true,
                ))
                .await
                .expect("apply");
            sched.shutdown();
        }
        // New process, now without the local private permission: the private
        // targets are no longer allowed to run.
        let prober = FakeProber::new();
        let sched = scheduler(&store, prober.clone(), false);
        assert_eq!(sched.start_persisted().await.expect("start"), 7);
        assert_eq!(sched.active_targets(), 0);

        let prober2 = FakeProber::new();
        let sched2 = scheduler(&store, prober2.clone(), true);
        assert_eq!(sched2.start_persisted().await.expect("start"), 7);
        assert_eq!(sched2.active_targets(), 2);
        wait_for(|| prober2.count() >= 2).await;
        assert_eq!(prober.count(), 0);
        sched2.shutdown();
    }

    #[tokio::test]
    async fn failed_traces_record_nothing_and_do_not_stop_the_loop() {
        let (_d, store) = temp_store();
        let prober = FakeProber::new();
        *prober.fail_with.lock().expect("lock") = Some("no socket".into());
        let sched = scheduler(&store, prober.clone(), true);
        sched
            .apply_config(&update(1, vec![target("t", "10.0.0.5", 10)], true))
            .await
            .expect("apply");
        wait_for(|| prober.count() >= 1).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(run_count(&store, "t").await, 0);
        assert_eq!(sched.active_targets(), 1);
        sched.shutdown();
    }

    /// A prober whose "blocking work" outlives the awaiting future, like a
    /// Trippy trace on a `spawn_blocking` thread.
    struct DetachedProber {
        started: Arc<Notify>,
        release: Arc<Notify>,
    }

    impl Prober for DetachedProber {
        fn trace(
            &self,
            req: ProbeRequest,
        ) -> futures::future::BoxFuture<'static, Result<mtr_core::RunObservation, ProbeError>>
        {
            let started = Arc::clone(&self.started);
            let release = Arc::clone(&self.release);
            Box::pin(async move {
                let work = tokio::spawn(async move {
                    let _hold = req.hold;
                    started.notify_one();
                    release.notified().await;
                });
                let _ = work.await;
                Err(ProbeError::Failed("test".into()))
            })
        }
    }

    #[tokio::test]
    async fn permit_is_held_until_the_blocking_probe_work_ends() {
        let (_d, store) = temp_store();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let sched = Scheduler::new(
            store,
            Arc::new(DetachedProber {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            }),
            Arc::new(AsnResolver::disabled()),
            &SchedulerOptions {
                max_concurrent_traces: 1,
                local_allow_private: true,
                stagger: false,
            },
        );
        sched
            .apply_config(&update(1, vec![target("a", "10.0.0.5", 30)], true))
            .await
            .expect("apply");
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .expect("probe started");
        assert_eq!(sched.deps.permits.available_permits(), 0);

        // Removing the target aborts its task; the probe is still running.
        sched
            .apply_config(&update(2, vec![], true))
            .await
            .expect("apply");
        wait_for(|| sched.active_targets() == 0).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            sched.deps.permits.available_permits(),
            0,
            "an aborted task must not free the permit while the probe still runs"
        );

        release.notify_one();
        wait_for(|| sched.deps.permits.available_permits() == 1).await;
    }

    #[tokio::test]
    async fn config_is_not_persisted_after_shutdown() {
        let (_d, store) = temp_store();
        let sched = scheduler(&store, FakeProber::new(), true);
        sched.shutdown();
        let res = sched
            .apply_config(&update(9, vec![target("a", "10.0.0.5", 30)], true))
            .await;
        assert!(res.is_err());
        let cfg = store
            .run(|c| config_store::load_config(c))
            .await
            .expect("cfg");
        assert_eq!(cfg.version, 0);
    }
}
