//! Clustering of scheduled tasks: the settings, the identity of an occurrence, the keys of the
//! coordination records and the rules that need no cache.
//!
//! A clustered task runs on one node per occurrence. The nodes share a cache, and each occurrence has
//! one record in it (`running` while a node works, then `success`, `failed`, `interrupted` or
//! `abandoned`). The protocol that writes the records sleeps, so it lives in the prelude and runs in
//! the task's fiber; this module is what it asks the native side. The port follows BoxLang's
//! `TaskClusterClaim`, in its `eager` mode.

use chrono::{DateTime, NaiveDateTime, Utc};

use super::cron::CronExpression;
use super::task::TaskSpec;
use super::time::ZoneId;

/// How long a node waits after writing a claim before it reads the claim back, in milliseconds.
pub const SETTLE_MILLIS: u64 = 1_000;
/// How many times a node reads its claim back before it believes it owns the occurrence.
pub const VERIFY_ROUNDS: u64 = 2;
/// How many times a node writes a claim that could not be confirmed.
pub const ATTEMPTS: u32 = 3;
/// The longest random wait before a node claims an occurrence, in milliseconds.
pub const RANDOM_DELAY_MILLIS: u64 = 1_000;
/// The longest random wait between two attempts to claim, in milliseconds.
pub const TIE_JITTER_MILLIS: u64 = 250;
/// How long a record lives in the cache at least, in seconds.
pub const RECORD_TTL_SECONDS: u64 = 86_400;

/// The longest wait of the busiest node before it claims an occurrence in balanced mode, in milliseconds.
pub const MAX_PUSHBACK_MILLIS: u64 = 5_000;
/// How many seconds of task load a node publishes.
pub const LOAD_WINDOW_SECONDS: usize = 60;

/// The prefix of every key the cluster writes.
const ROOT: &str = "bxcluster";
/// The part of a task key that names the scheduler subsystem.
const SUBSYSTEM: &str = "bxtasks";

/// How the nodes of a cluster share the occurrences of a task out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClusterMode {
    /// Every node waits a short random moment, then claims.
    Eager,
    /// Nodes are ranked by the load they publish, and the busiest waits longest.
    Balanced,
}

impl ClusterMode {
    /// The name of the mode as `scheduler.clusterMode` spells it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Eager => "eager",
            Self::Balanced => "balanced",
        }
    }
}

/// The `cluster` and `scheduler` settings of `boxlang.json` that clustering reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterConfig {
    /// `cluster.enabled`: whether this node belongs to a cluster.
    pub enabled: bool,
    /// `cluster.nodeId`, or `{hostname}-{pid}` when it is not set.
    pub node_id: String,
    /// `cluster.name`: nodes with the same name share work.
    pub name: String,
    /// `cluster.cacheName`: the cache the nodes coordinate through.
    pub cache_name: String,
    /// `cluster.heartbeatSeconds`: how often a node rewrites the record of a run it works on.
    pub heartbeat_seconds: u64,
    /// `scheduler.clusterTasks`: whether a task that states no preference is clustered.
    pub tasks_by_default: bool,
    /// `scheduler.taskOverlapPolicy`: `skip` or `run`.
    pub overlap: String,
    /// `scheduler.clusterMode`: `eager` or `balanced`.
    pub mode: ClusterMode,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            node_id: default_node_id(),
            name: "default".to_string(),
            cache_name: "bxcluster".to_string(),
            heartbeat_seconds: 5,
            tasks_by_default: true,
            overlap: "skip".to_string(),
            mode: ClusterMode::Eager,
        }
    }
}

/// The name of this machine, as the cluster records it: `HOSTNAME`, then `/etc/hostname`, and
/// `localhost` when neither says. Read once.
pub fn local_hostname() -> &'static str {
    static HOSTNAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOSTNAME.get_or_init(|| {
        std::env::var("HOSTNAME")
            .ok()
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|h| h.trim().to_string()).filter(|h| !h.is_empty()))
            .unwrap_or_else(|| "localhost".to_string())
    })
}

/// The address this machine's name resolves to, an IPv4 one when there is one, and `127.0.0.1` when
/// the name does not resolve. Read once.
pub fn local_ip() -> &'static str {
    static IP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    IP.get_or_init(|| {
        use std::net::ToSocketAddrs;
        let addresses: Vec<std::net::SocketAddr> = (local_hostname(), 0).to_socket_addrs().map(Iterator::collect).unwrap_or_default();
        addresses
            .iter()
            .find(|a| a.is_ipv4())
            .or_else(|| addresses.first())
            .map_or_else(|| "127.0.0.1".to_string(), |a| a.ip().to_string())
    })
}

/// The node id used when none is configured: the host name and the process id, which is unique per
/// process.
///
/// # Examples
///
/// ```
/// use matchbox_vm::scheduler::cluster::{default_node_id, local_hostname};
/// assert_eq!(default_node_id(), format!("{}-{}", local_hostname(), std::process::id()));
/// ```
pub fn default_node_id() -> String {
    format!("{}-{}", local_hostname(), std::process::id())
}

impl ClusterConfig {
    /// Reads the settings from the parsed `boxlang.json`, whose `cluster` and `scheduler` blocks may
    /// be missing. Anything not set keeps BoxLang's default.
    ///
    /// # Errors
    ///
    /// Fails when `heartbeatSeconds` is not a positive number or `taskOverlapPolicy` is not `skip` or `run`.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::cluster::ClusterConfig;
    /// let json: serde_json::Value = serde_json::from_str(r#"{"cluster":{"enabled":true,"nodeId":"a","heartbeatSeconds":2}}"#).unwrap();
    /// let config = ClusterConfig::from_json(&json).unwrap();
    /// assert!(config.enabled);
    /// assert_eq!(config.node_id, "a");
    /// assert_eq!(config.stale_after_seconds(), 6);
    /// ```
    pub fn from_json(json: &serde_json::Value) -> Result<Self, String> {
        let mut config = Self::default();
        if let Some(cluster) = json.get("cluster") {
            if let Some(v) = cluster.get("enabled").and_then(serde_json::Value::as_bool) {
                config.enabled = v;
            }
            if let Some(v) = cluster.get("nodeId").and_then(serde_json::Value::as_str).filter(|s| !s.trim().is_empty()) {
                config.node_id = v.to_string();
            }
            if let Some(v) = cluster.get("name").and_then(serde_json::Value::as_str).filter(|s| !s.trim().is_empty()) {
                config.name = v.to_string();
            }
            if let Some(v) = cluster.get("cacheName").and_then(serde_json::Value::as_str).filter(|s| !s.trim().is_empty()) {
                config.cache_name = v.to_string();
            }
            if let Some(v) = cluster.get("heartbeatSeconds") {
                config.heartbeat_seconds = v.as_u64().filter(|n| *n > 0).ok_or_else(|| "cluster.heartbeatSeconds must be a positive number".to_string())?;
            }
        }
        if let Some(scheduler) = json.get("scheduler") {
            if let Some(v) = scheduler.get("clusterTasks").and_then(serde_json::Value::as_bool) {
                config.tasks_by_default = v;
            }
            if let Some(v) = scheduler.get("taskOverlapPolicy").and_then(serde_json::Value::as_str).filter(|s| !s.trim().is_empty()) {
                let lower = v.to_ascii_lowercase();
                if lower != "skip" && lower != "run" {
                    return Err(format!("scheduler.taskOverlapPolicy must be [skip] or [run], found [{v}]"));
                }
                config.overlap = lower;
            }
            if let Some(v) = scheduler.get("clusterMode").and_then(serde_json::Value::as_str).filter(|s| !s.trim().is_empty()) {
                config.mode = match v.to_ascii_lowercase().as_str() {
                    "eager" => ClusterMode::Eager,
                    "balanced" => ClusterMode::Balanced,
                    _ => return Err(format!("scheduler.clusterMode must be [eager] or [balanced], found [{v}]")),
                };
            }
        }
        Ok(config)
    }

    /// How long a record may go without a heartbeat before its node is presumed gone: three beats.
    pub fn stale_after_seconds(&self) -> u64 {
        self.heartbeat_seconds * 3
    }

    /// How long the cache keeps a record.
    pub fn record_ttl_seconds(&self) -> u64 {
        RECORD_TTL_SECONDS.max(self.heartbeat_seconds * 4)
    }
}

/// The shortest period, in seconds, of a clustered task: the claim protocol needs that long to
/// settle, verify and run, and in balanced mode the busiest node's pushback on top.
pub fn minimum_period_seconds(mode: ClusterMode) -> u64 {
    let delay = if mode == ClusterMode::Balanced { MAX_PUSHBACK_MILLIS } else { RANDOM_DELAY_MILLIS };
    (VERIFY_ROUNDS * SETTLE_MILLIS + delay + 1_000) / 1_000
}

/// How long a node waits before it claims an occurrence in balanced mode: its rank among the
/// loads of all live nodes, spread over [`MAX_PUSHBACK_MILLIS`] (the least busy waits nothing).
/// `loads` holds every node's published task seconds, this node's included. A rank is used, not a
/// ratio, because one outlier would otherwise push everyone else to zero and they would all tie.
///
/// # Examples
///
/// ```
/// use matchbox_vm::scheduler::cluster::balanced_pushback_millis;
/// assert_eq!(balanced_pushback_millis(0.0, &[0.0, 10.0, 20.0]), 0);
/// assert_eq!(balanced_pushback_millis(10.0, &[0.0, 10.0, 20.0]), 2_500);
/// assert_eq!(balanced_pushback_millis(20.0, &[0.0, 10.0, 20.0]), 5_000);
/// assert_eq!(balanced_pushback_millis(5.0, &[5.0]), 0);
/// ```
pub fn balanced_pushback_millis(mine: f64, loads: &[f64]) -> u64 {
    let mut sorted: Vec<f64> = loads.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let last = sorted.len().saturating_sub(1);
    if last == 0 {
        return 0;
    }
    let rank = sorted.iter().position(|load| (*load - mine).abs() < f64::EPSILON).unwrap_or(0);
    (MAX_PUSHBACK_MILLIS as f64 * rank as f64 / last as f64).round() as u64
}

/// The runs in progress, sampled once a second over [`LOAD_WINDOW_SECONDS`]: the load a node
/// publishes, and what balanced mode ranks nodes by.
#[derive(Debug, Clone)]
pub struct LoadWindow {
    /// One slot per second of the window.
    buckets: Vec<u64>,
    /// The slot of the latest sample.
    cursor: usize,
}

impl Default for LoadWindow {
    fn default() -> Self {
        Self { buckets: vec![0; LOAD_WINDOW_SECONDS], cursor: 0 }
    }
}

impl LoadWindow {
    /// Records the number of runs in progress for the next second, which pushes the oldest second out.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::cluster::LoadWindow;
    /// let mut window = LoadWindow::default();
    /// for _ in 0..60 { window.sample(2); }
    /// assert_eq!(window.task_seconds(), 120);
    /// for _ in 0..60 { window.sample(0); }
    /// assert_eq!(window.task_seconds(), 0);
    /// ```
    pub fn sample(&mut self, running: u64) {
        self.cursor = (self.cursor + 1) % self.buckets.len();
        self.buckets[self.cursor] = running;
    }

    /// The runs in progress added up over the window: one run for 25 seconds is 25.
    pub fn task_seconds(&self) -> u64 {
        self.buckets.iter().sum()
    }

    /// How many seconds the window covers.
    pub fn window_seconds(&self) -> usize {
        self.buckets.len()
    }
}

/// The key of a node's record.
pub fn node_key(config: &ClusterConfig, node: &str) -> String {
    format!("{ROOT}:{}:node:{node}", config.name)
}

/// The key of the member list: the ids of the live nodes, one per line.
pub fn nodes_key(config: &ClusterConfig) -> String {
    format!("{ROOT}:{}:nodes", config.name)
}

/// Whether a task takes part in coordination. A task that states a preference (`onOneServer()`,
/// `setCluster()`) follows it; any other follows `scheduler.clusterTasks`, but only on a node that
/// is itself clustered.
pub fn is_clustered(task_flag: Option<bool>, config: Option<&ClusterConfig>) -> bool {
    match (task_flag, config) {
        (Some(flag), _) => flag,
        (None, Some(config)) => config.enabled && config.tasks_by_default,
        (None, None) => false,
    }
}

/// BoxLang's check when a task starts: a task that asks to be clustered on a node that is not
/// clustered, or whose period is shorter than the claim protocol can serve, is refused.
///
/// # Errors
///
/// Returns BoxLang's message in both cases.
pub fn validate_task(spec: &TaskSpec, scheduler: &str, config: Option<&ClusterConfig>) -> Result<(), String> {
    let enabled = config.is_some_and(|c| c.enabled);
    if spec.cluster == Some(true) && !enabled {
        return Err(format!(
            "Task [{}] in scheduler [{scheduler}] is marked as clustered, but clustering is not enabled on this node. Enable it with cluster.enabled=true and set cluster.cacheName to a cache backed by a store every node can see, or set the task's cluster=false.",
            spec.name
        ));
    }
    if !enabled || !is_clustered(spec.cluster, config) {
        return Ok(());
    }
    let floor = minimum_period_seconds(config.map_or(ClusterMode::Eager, |c| c.mode));
    let period = period_seconds(spec);
    if period == 0 || period >= floor {
        return Ok(());
    }
    Err(format!(
        "Task [{}] in scheduler [{scheduler}] is clustered with a period of {period}s, below the minimum of {floor}s for cluster mode [{mode}]. Raise the task period, or set the task's cluster=false. The period is not silently clamped because that would change the claim geometry.",
        spec.name,
        mode = config.map_or(ClusterMode::Eager, |c| c.mode).name()
    ))
}

/// The seconds a cron expression waits between fires, averaged over ten minutes (a `*/8` expression
/// is not uniform across the minute), or 0 when it fires less than twice in that time.
pub fn cron_interval_seconds(expression: &CronExpression, from: NaiveDateTime) -> u64 {
    let Some(window) = expression.fire_times_between(from, from + chrono::Duration::minutes(10)) else { return 0 };
    if window.count < 2 {
        return 0;
    }
    ((600.0 / window.count as f64).round() as u64).max(1)
}

/// The seconds between two runs of a task, 0 for a task that runs once. A cron task reports its
/// expression's own cadence, not the cadence of its polls.
pub fn period_seconds(spec: &TaskSpec) -> u64 {
    if let Some(gate) = &spec.cron {
        let now = spec.timezone.to_local(Utc::now());
        return cron_interval_seconds(&gate.expression, now);
    }
    let seconds = |amount: i64| -> u64 {
        let millis = (i128::from(amount.max(0)) * spec.time_unit.nanos() / 1_000_000) as u64;
        (millis / 1_000).max(1)
    };
    if spec.spaced_delay > 0 {
        return seconds(spec.spaced_delay);
    }
    if spec.period > 0 { seconds(spec.period) } else { 0 }
}

/// The identity of one run of a task, the same on every node: the calendar second a cron or
/// calendar task fired for, or for an interval task the number of the period bucket the due instant
/// falls in (so a late tick still lands in its own bucket).
///
/// # Examples
///
/// ```
/// use chrono::{TimeZone, Utc};
/// use matchbox_vm::scheduler::{cluster::occurrence_id, task::TaskSpec, time::{TimeUnit, ZoneId}};
/// let mut spec = TaskSpec::new("t", "", ZoneId::utc());
/// spec.period = 10;
/// spec.time_unit = TimeUnit::Seconds;
/// let due = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 25).unwrap();
/// assert_eq!(occurrence_id(&spec, due, None), (due.timestamp_millis() / 10_000).to_string());
/// ```
pub fn occurrence_id(spec: &TaskSpec, due: DateTime<Utc>, fire_time: Option<NaiveDateTime>) -> String {
    if let Some(fire) = fire_time {
        return fire.format("%Y-%m-%dT%H:%M:%S").to_string();
    }
    let period_millis = (i128::from(spec.period.max(0)) * spec.time_unit.nanos() / 1_000_000) as i64;
    if spec.cron.is_some() || period_millis <= 0 {
        return local_second(&spec.timezone, due);
    }
    (due.timestamp_millis() / period_millis).to_string()
}

/// The local calendar second of an instant in `zone`, as an occurrence id.
fn local_second(zone: &ZoneId, instant: DateTime<Utc>) -> String {
    zone.to_local(instant).format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// The key of a task's record, or of one of its occurrences. `application` is empty outside an
/// application.
pub fn task_key(config: &ClusterConfig, application: &str, scheduler: &str, task: &str, occurrence: Option<&str>) -> String {
    let scope = if application.is_empty() { "global".to_string() } else { format!("application:{application}") };
    let base = format!("{ROOT}:{}:{SUBSYSTEM}:{scope}:scheduler:{scheduler}:task:{task}", config.name);
    match occurrence {
        Some(id) => format!("{base}:occurrence:{id}"),
        None => base,
    }
}

/// Whether a record's status means a node is working on the occurrence.
pub fn is_in_flight(status: &str) -> bool {
    status == "running" || status == "claimed"
}

/// Whether a heartbeat, in milliseconds since the epoch, is recent enough for its node to be alive.
pub fn is_fresh(heartbeat_millis: i64, now_millis: i64, config: &ClusterConfig) -> bool {
    heartbeat_millis + (config.stale_after_seconds() as i64) * 1_000 > now_millis
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn config() -> ClusterConfig {
        ClusterConfig { enabled: true, node_id: "a".into(), ..ClusterConfig::default() }
    }

    #[test]
    fn the_machine_has_a_name_and_an_address() {
        assert!(!local_hostname().is_empty());
        assert!(local_ip().parse::<std::net::IpAddr>().is_ok(), "{}", local_ip());
    }

    #[test]
    fn the_floor_depends_on_the_mode() {
        assert_eq!(minimum_period_seconds(ClusterMode::Eager), 4);
        assert_eq!(minimum_period_seconds(ClusterMode::Balanced), 8);
    }

    #[test]
    fn a_balanced_node_waits_by_rank() {
        assert_eq!(balanced_pushback_millis(3.0, &[3.0]), 0);
        assert_eq!(balanced_pushback_millis(1.0, &[1.0, 9.0]), 0);
        assert_eq!(balanced_pushback_millis(9.0, &[1.0, 9.0]), 5_000);
        // Equal loads tie at the first rank of that value.
        assert_eq!(balanced_pushback_millis(4.0, &[4.0, 4.0, 8.0]), 0);
    }

    #[test]
    fn periods_follow_boxlangs_task_overlap_and_floor_test() {
        let now = Utc.with_ymd_and_hms(2026, 12, 9, 10, 0, 0).unwrap();
        let mut nightly = TaskSpec::new("nightly", "", ZoneId::utc());
        nightly.cron("0 3 * * *", now).unwrap();
        assert_eq!(period_seconds(&nightly), 0);
        let mut every_second = TaskSpec::new("fast", "", ZoneId::utc());
        every_second.cron("* * * * * *", now).unwrap();
        assert_eq!(period_seconds(&every_second), 1);
        // A task that runs once has no period.
        assert_eq!(period_seconds(&TaskSpec::new("once", "", ZoneId::utc())), 0);
        // A fixed delay counts as a period.
        let mut spaced = TaskSpec::new("spaced", "", ZoneId::utc());
        spaced.time_unit = super::super::time::TimeUnit::Seconds;
        spaced.spaced_delay = 2;
        assert_eq!(period_seconds(&spaced), 2);
    }

    #[test]
    fn the_overlap_policy_comes_from_the_task_then_the_configuration() {
        let mut config = config();
        assert_eq!(config.overlap, "skip");
        config.overlap = "run".into();
        let spec = TaskSpec::new("t", "", ZoneId::utc());
        // The glue picks the task's own policy first, which `claim_info` does with `spec.overlap`.
        assert_eq!(spec.overlap.clone().unwrap_or_else(|| config.overlap.clone()), "run");
        let mut own = spec.clone();
        own.overlap = Some("skip".into());
        assert_eq!(own.overlap.unwrap_or_else(|| config.overlap.clone()), "skip");
    }

    #[test]
    fn the_load_window_counts_task_seconds() {
        // BoxLang's SchedulerLoadTrackingTest.
        let mut window = LoadWindow::default();
        for _ in 0..60 {
            window.sample(1);
        }
        assert_eq!(window.task_seconds(), 60);
        let mut two = LoadWindow::default();
        for _ in 0..60 {
            two.sample(2);
        }
        assert_eq!(two.task_seconds(), 120);
        let mut short = LoadWindow::default();
        for _ in 0..25 {
            short.sample(1);
        }
        assert_eq!(short.task_seconds(), 25);
        for _ in 0..60 {
            window.sample(0);
        }
        assert_eq!(window.task_seconds(), 0);
        let mut one = LoadWindow::default();
        one.sample(3);
        assert_eq!((one.task_seconds(), one.window_seconds()), (3, 60));
    }

    #[test]
    fn the_scheduler_block_has_boxlangs_defaults_and_rules() {
        // BoxLang's SchedulerConfigTest.
        let none: serde_json::Value = serde_json::json!({});
        let defaults = ClusterConfig::from_json(&none).unwrap();
        assert!(defaults.tasks_by_default);
        assert_eq!(defaults.overlap, "skip");
        assert_eq!(defaults.mode, ClusterMode::Eager);
        assert!(ClusterConfig::from_json(&serde_json::json!({"scheduler": {"taskOverlapPolicy": "skpi"}})).is_err());
        assert_eq!(ClusterConfig::from_json(&serde_json::json!({"scheduler": {"taskOverlapPolicy": "SKIP"}})).unwrap().overlap, "skip");
        assert_eq!(ClusterConfig::from_json(&serde_json::json!({"scheduler": {"taskOverlapPolicy": "run"}})).unwrap().overlap, "run");
        assert!(!ClusterConfig::from_json(&serde_json::json!({"scheduler": {"clusterTasks": false}})).unwrap().tasks_by_default);
        // A partial block keeps what it does not set.
        let partial = ClusterConfig::from_json(&serde_json::json!({"scheduler": {}})).unwrap();
        assert!(partial.tasks_by_default);
    }

    #[test]
    fn node_keys_follow_the_cluster_name() {
        let c = config();
        assert_eq!(node_key(&c, "a"), "bxcluster:default:node:a");
        assert_eq!(nodes_key(&c), "bxcluster:default:nodes");
    }

    #[test]
    fn balanced_mode_is_read_from_the_scheduler_block() {
        let json: serde_json::Value = serde_json::from_str(r#"{"scheduler":{"clusterMode":"balanced"}}"#).unwrap();
        assert_eq!(ClusterConfig::from_json(&json).unwrap().mode, ClusterMode::Balanced);
        let bad: serde_json::Value = serde_json::from_str(r#"{"scheduler":{"clusterMode":"x"}}"#).unwrap();
        assert!(ClusterConfig::from_json(&bad).is_err());
    }

    #[test]
    fn a_task_follows_its_flag_then_the_default() {
        assert!(is_clustered(Some(true), None));
        assert!(!is_clustered(Some(false), Some(&config())));
        assert!(is_clustered(None, Some(&config())));
        assert!(!is_clustered(None, None));
        assert!(!is_clustered(None, Some(&ClusterConfig::default())));
        let local = ClusterConfig { tasks_by_default: false, ..config() };
        assert!(!is_clustered(None, Some(&local)));
    }

    #[test]
    fn a_task_that_asks_for_a_cluster_needs_one() {
        let mut spec = TaskSpec::new("report", "", ZoneId::utc());
        spec.cluster = Some(true);
        let message = validate_task(&spec, "main", None).unwrap_err();
        assert_eq!(
            message,
            "Task [report] in scheduler [main] is marked as clustered, but clustering is not enabled on this node. Enable it with cluster.enabled=true and set cluster.cacheName to a cache backed by a store every node can see, or set the task's cluster=false."
        );
        assert!(validate_task(&spec, "main", Some(&config())).is_ok());
    }

    #[test]
    fn a_clustered_task_needs_a_period_the_protocol_can_serve() {
        let mut spec = TaskSpec::new("fast", "", ZoneId::utc());
        spec.period = 2;
        spec.time_unit = super::super::time::TimeUnit::Seconds;
        let message = validate_task(&spec, "main", Some(&config())).unwrap_err();
        assert!(message.starts_with("Task [fast] in scheduler [main] is clustered with a period of 2s, below the minimum of 4s for cluster mode [eager]."), "{message}");
        spec.period = 4;
        assert!(validate_task(&spec, "main", Some(&config())).is_ok());
        // A task that is not clustered is never refused for its period.
        spec.period = 1;
        spec.cluster = Some(false);
        assert!(validate_task(&spec, "main", Some(&config())).is_ok());
        assert_eq!(period_seconds(&spec), 1);
    }

    #[test]
    fn a_cron_task_reports_its_own_cadence() {
        let expression = CronExpression::parse("*/10 * * * * *").unwrap();
        let from = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(0, 0, 0).unwrap();
        assert_eq!(cron_interval_seconds(&expression, from), 10);
        let nightly = CronExpression::parse("0 3 * * *").unwrap();
        assert_eq!(cron_interval_seconds(&nightly, from), 0);
    }

    #[test]
    fn an_interval_occurrence_is_its_bucket() {
        let mut spec = TaskSpec::new("t", "", ZoneId::utc());
        spec.period = 5;
        spec.time_unit = super::super::time::TimeUnit::Seconds;
        let due = Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 7).unwrap();
        let late = due + chrono::Duration::milliseconds(900);
        assert_eq!(occurrence_id(&spec, due, None), occurrence_id(&spec, late, None));
        let next = due + chrono::Duration::seconds(5);
        assert_ne!(occurrence_id(&spec, due, None), occurrence_id(&spec, next, None));
    }

    #[test]
    fn a_cron_occurrence_is_the_fire_time() {
        let spec = TaskSpec::new("t", "", ZoneId::utc());
        let fire = chrono::NaiveDate::from_ymd_opt(2026, 3, 1).unwrap().and_hms_opt(12, 30, 0).unwrap();
        assert_eq!(occurrence_id(&spec, Utc::now(), Some(fire)), "2026-03-01T12:30:00");
    }

    #[test]
    fn keys_name_the_cluster_scheduler_and_task() {
        let c = config();
        assert_eq!(task_key(&c, "", "main", "t", None), "bxcluster:default:bxtasks:global:scheduler:main:task:t");
        assert_eq!(task_key(&c, "app", "main", "t", Some("7")), "bxcluster:default:bxtasks:application:app:scheduler:main:task:t:occurrence:7");
    }

    #[test]
    fn freshness_is_three_beats() {
        let c = config();
        assert!(is_fresh(1_000, 15_000, &c));
        assert!(!is_fresh(1_000, 16_000, &c));
        assert!(is_in_flight("claimed") && is_in_flight("running") && !is_in_flight("success"));
    }

    #[test]
    fn the_config_reads_the_two_blocks() {
        let json: serde_json::Value = serde_json::from_str(r#"{"cluster":{"enabled":true,"name":"x","cacheName":"shared","heartbeatSeconds":3},"scheduler":{"clusterTasks":false,"taskOverlapPolicy":"run"}}"#).unwrap();
        let c = ClusterConfig::from_json(&json).unwrap();
        assert_eq!((c.name.as_str(), c.cache_name.as_str(), c.heartbeat_seconds, c.tasks_by_default, c.overlap.as_str()), ("x", "shared", 3, false, "run"));
        let bad: serde_json::Value = serde_json::from_str(r#"{"scheduler":{"taskOverlapPolicy":"maybe"}}"#).unwrap();
        assert!(ClusterConfig::from_json(&bad).is_err());
        assert_eq!(c.record_ttl_seconds(), 86_400);
    }
}
