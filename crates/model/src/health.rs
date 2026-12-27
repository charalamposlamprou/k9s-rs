//! Health of a row, read from its printed cells. The rules key on column names
//! (STATUS, READY, TYPE, ...) rather than on kinds, so CRDs with the usual
//! printer columns are classified too.

/// How a row is doing. Drives the row colour and the faults-only filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Health {
    #[default]
    Ok,
    Warn,
    Error,
    /// Finished on purpose: completed pods and jobs.
    Done,
}

impl Health {
    /// What `ctrl-z` keeps.
    pub fn is_fault(self) -> bool {
        matches!(self, Health::Warn | Health::Error)
    }

    fn rank(self) -> u8 {
        match self {
            Health::Done => 0,
            Health::Ok => 1,
            Health::Warn => 2,
            Health::Error => 3,
        }
    }

    fn worst(self, other: Health) -> Health {
        if other.rank() > self.rank() { other } else { self }
    }
}

/// Column positions looked up once per table, then used for every row.
#[derive(Debug, Clone, Default)]
pub struct Classifier {
    status: Option<usize>,
    ready: Option<usize>,
    kind: Option<usize>,
    desired: Option<usize>,
    restarts: Option<usize>,
    /// `:can-i`'s answers.
    allowed: Option<usize>,
    /// Argo CD Applications: their health, sync and last sync.
    app_health: Option<usize>,
    sync: Option<usize>,
    last_sync: Option<usize>,
}

impl Classifier {
    pub fn new(columns: &[String]) -> Self {
        let find = |name: &str| columns.iter().position(|c| c.eq_ignore_ascii_case(name));
        Classifier {
            status: find("STATUS").or_else(|| find("PHASE")),
            ready: find("READY"),
            kind: find("TYPE"),
            desired: find("DESIRED"),
            restarts: find("RESTARTS"),
            allowed: find("ALLOWED"),
            app_health: find("HEALTH"),
            sync: find("SYNC"),
            last_sync: find("LAST SYNC"),
        }
    }

    pub fn classify(&self, cells: &[String]) -> Health {
        let cell = |i: Option<usize>| i.and_then(|i| cells.get(i)).map(String::as_str);
        match cell(self.allowed) {
            Some("no") => return Health::Error,
            Some("unknown") => return Health::Warn,
            _ => {}
        }
        if self.app_health.is_some() {
            // A failed latest sync stays an error until one succeeds.
            if matches!(cell(self.last_sync), Some("Failed" | "Error")) {
                return Health::Error;
            }
            let health = match cell(self.app_health) {
                Some("Degraded" | "Missing" | "Unknown") => Health::Error,
                Some("Progressing" | "Suspended") => Health::Warn,
                _ => Health::Ok,
            };
            let sync = if cell(self.sync) == Some("OutOfSync") { Health::Warn } else { Health::Ok };
            return health.worst(sync);
        }
        let status = cell(self.status).map(status_health);
        match status {
            Some(Health::Error) => return Health::Error,
            Some(Health::Done) => return Health::Done,
            _ => {}
        }
        let mut health = status.unwrap_or_default();
        if let Some(ready) = cell(self.ready) {
            health = health.worst(ready_health(ready));
        }
        if cell(self.kind) == Some("Warning") {
            health = health.worst(Health::Warn);
        }
        // A pod that restarted in the last ten minutes: `3 (44s ago)`.
        if cell(self.restarts).and_then(restarted_ago).is_some_and(|age| age <= RECENT_RESTART_SECS)
        {
            health = health.worst(Health::Warn);
        }
        // Daemon sets print READY as a count beside DESIRED.
        let count = |c: Option<&str>| c.and_then(|c| c.trim().parse::<u64>().ok());
        if let (Some(desired), Some(ready)) = (count(cell(self.desired)), count(cell(self.ready)))
            && ready < desired
        {
            health = health.worst(Health::Warn);
        }
        health
    }
}

/// A restart this recent turns the row amber.
const RECENT_RESTART_SECS: f64 = 600.0;

/// Seconds since the last restart, from a RESTARTS cell like `3 (44s ago)`.
fn restarted_ago(cell: &str) -> Option<f64> {
    let inner = cell.split_once('(')?.1.strip_suffix(" ago)")?;
    crate::table::age_seconds(inner.trim())
}

/// The STATUS shown beside READY for deployments, stateful sets and daemon
/// sets, from their counts: `Ready`, `Progressing`, `Unavailable` or
/// `ScaledDown`.
pub fn workload_status(columns: &[String], cells: &[String]) -> Option<&'static str> {
    let cell = |name: &str| {
        let i = columns.iter().position(|c| c.eq_ignore_ascii_case(name))?;
        cells.get(i).map(|c| c.trim())
    };
    let count = |name: &str| cell(name).and_then(|c| c.parse::<u64>().ok());
    let (ready, desired) = match cell("READY")?.split_once('/') {
        Some((have, want)) => (have.parse::<u64>().ok()?, want.parse::<u64>().ok()?),
        None => (count("READY")?, count("DESIRED")?),
    };
    Some(if desired == 0 {
        "ScaledDown"
    } else if ready == 0 {
        "Unavailable"
    } else if ready < desired || count("UP-TO-DATE").is_some_and(|u| u < desired) {
        "Progressing"
    } else {
        "Ready"
    })
}

/// A STATUS cell may list several words (`Ready,SchedulingDisabled`); the
/// worst one wins.
fn status_health(status: &str) -> Health {
    status.split(',').map(|word| word_health(word.trim())).reduce(Health::worst).unwrap_or_default()
}

fn word_health(word: &str) -> Health {
    if let Some(rest) = word.strip_prefix("Init:") {
        return if is_fraction(rest) { Health::Warn } else { word_health(rest) };
    }
    match word {
        "Completed" | "Complete" | "Succeeded" | "ScaledDown" => Health::Done,
        "Unavailable" => Health::Error,
        "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating"
        | "SchedulingDisabled" | "Suspended" | "Unschedulable" | "NotReady:Pending"
        | "Progressing" | "Paused" => Health::Warn,
        "CrashLoopBackOff" | "ImagePullBackOff" | "ErrImagePull" | "Error" | "OOMKilled"
        | "Failed" | "Evicted" | "Unknown" | "NotReady" | "Lost" | "InvalidImageName"
        | "RunContainerError" | "ContainerCannotRun" | "DeadlineExceeded" | "StartError"
        | "Degraded" => Health::Error,
        w if w.ends_with("Error") || w.ends_with("BackOff") => Health::Error,
        _ => Health::Ok,
    }
}

/// The health a word stands for in free text (describe output, log lines),
/// or `None` for ordinary words.
pub fn state_word(word: &str) -> Option<Health> {
    match word {
        "Running" | "Ready" | "True" | "Active" | "Bound" | "Available" | "Normal" | "Healthy" => {
            Some(Health::Ok)
        }
        "False" | "Warning" => Some(Health::Warn),
        "Completed" | "Complete" | "Succeeded" => Some(Health::Done),
        w => match word_health(w) {
            Health::Ok => None,
            other => Some(other),
        },
    }
}

/// How a status condition is: most are good when `True`, `DiskPressure` and
/// the like when `False`.
pub fn condition_health(kind: &str, status: &str) -> Health {
    // Said while it is so; its absence is the normal state.
    let notice = matches!(kind, "Paused" | "Suspended" | "ScalingLimited" | "DisruptionTarget");
    let trouble =
        ["Pressure", "Unavailable", "Failure", "Failed", "Degraded", "Stalled", "Error", "Warning"]
            .iter()
            .any(|end| kind.ends_with(end));
    match status {
        "True" if notice => Health::Warn,
        "True" if trouble => Health::Error,
        "True" => Health::Ok,
        "False" if notice || trouble => Health::Ok,
        // A rollout under way.
        "False" if matches!(kind, "Completed" | "Healthy") => Health::Warn,
        _ => Health::Error,
    }
}

fn ready_health(ready: &str) -> Health {
    if let Some((have, want)) = ready.split_once('/') {
        return match (have.trim().parse::<u64>(), want.trim().parse::<u64>()) {
            (Ok(have), Ok(want)) if have < want => Health::Warn,
            _ => Health::Ok,
        };
    }
    match ready {
        "False" | "Unknown" => Health::Warn,
        _ => Health::Ok,
    }
}

fn is_fraction(s: &str) -> bool {
    s.split_once('/').is_some_and(|(a, b)| a.parse::<u64>().is_ok() && b.parse::<u64>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(cols: &[&str], cells: &[&str]) -> Health {
        let cols: Vec<String> = cols.iter().map(|s| s.to_string()).collect();
        let cells: Vec<String> = cells.iter().map(|s| s.to_string()).collect();
        Classifier::new(&cols).classify(&cells)
    }

    const POD: &[&str] = &["NAME", "READY", "STATUS", "RESTARTS", "AGE"];

    #[test]
    fn running_and_ready_pods_are_ok() {
        assert_eq!(h(POD, &["a", "1/1", "Running", "0", "1h"]), Health::Ok);
    }

    #[test]
    fn running_pods_that_are_not_ready_warn() {
        assert_eq!(h(POD, &["a", "1/2", "Running", "0", "1h"]), Health::Warn);
    }

    #[test]
    fn waiting_pods_warn() {
        for s in ["Pending", "ContainerCreating", "PodInitializing", "Init:0/2", "Terminating"] {
            assert_eq!(h(POD, &["a", "0/1", s, "0", "1h"]), Health::Warn, "{s}");
        }
    }

    #[test]
    fn broken_pods_are_errors() {
        for s in [
            "CrashLoopBackOff",
            "ImagePullBackOff",
            "ErrImagePull",
            "Error",
            "OOMKilled",
            "Failed",
            "CreateContainerConfigError",
            "Evicted",
            "Init:CrashLoopBackOff",
            "Unknown",
        ] {
            assert_eq!(h(POD, &["a", "0/1", s, "3", "1h"]), Health::Error, "{s}");
        }
    }

    #[test]
    fn completed_pods_are_done_even_though_not_ready() {
        assert_eq!(h(POD, &["a", "0/1", "Completed", "0", "1h"]), Health::Done);
    }

    #[test]
    fn deployments_short_of_replicas_warn() {
        let cols = &["NAME", "READY", "UP-TO-DATE", "AVAILABLE", "AGE"];
        assert_eq!(h(cols, &["d", "3/3", "3", "3", "1h"]), Health::Ok);
        assert_eq!(h(cols, &["d", "1/3", "3", "1", "1h"]), Health::Warn);
        assert_eq!(h(cols, &["d", "0/0", "0", "0", "1h"]), Health::Ok);
    }

    #[test]
    fn jobs_by_status() {
        let cols = &["NAME", "STATUS", "COMPLETIONS", "DURATION", "AGE"];
        assert_eq!(h(cols, &["j", "Complete", "1/1", "5s", "1h"]), Health::Done);
        assert_eq!(h(cols, &["j", "Failed", "0/1", "5m", "1h"]), Health::Error);
        assert_eq!(h(cols, &["j", "Running", "0/1", "5s", "1h"]), Health::Ok);
    }

    #[test]
    fn nodes_volumes_namespaces() {
        let st = &["NAME", "STATUS", "AGE"];
        assert_eq!(h(st, &["n", "Ready", "1h"]), Health::Ok);
        assert_eq!(h(st, &["n", "NotReady", "1h"]), Health::Error);
        assert_eq!(h(st, &["n", "Ready,SchedulingDisabled", "1h"]), Health::Warn);
        assert_eq!(h(st, &["v", "Bound", "1h"]), Health::Ok);
        assert_eq!(h(st, &["v", "Lost", "1h"]), Health::Error);
        assert_eq!(h(st, &["ns", "Active", "1h"]), Health::Ok);
    }

    #[test]
    fn warning_events_warn() {
        let cols = &["LAST SEEN", "TYPE", "REASON", "OBJECT", "MESSAGE"];
        assert_eq!(h(cols, &["1m", "Warning", "BackOff", "pod/a", "x"]), Health::Warn);
        assert_eq!(h(cols, &["1m", "Normal", "Pulled", "pod/a", "x"]), Health::Ok);
    }

    #[test]
    fn daemon_sets_short_of_desired_warn() {
        let cols = &["NAME", "DESIRED", "CURRENT", "READY", "UP-TO-DATE", "AVAILABLE", "AGE"];
        assert_eq!(h(cols, &["ds", "3", "3", "3", "3", "3", "1h"]), Health::Ok);
        assert_eq!(h(cols, &["ds", "3", "3", "1", "3", "1", "1h"]), Health::Warn);
    }

    #[test]
    fn recent_restarts_warn() {
        assert_eq!(h(POD, &["a", "1/1", "Running", "3 (44s ago)", "1h"]), Health::Warn);
        assert_eq!(h(POD, &["a", "1/1", "Running", "3 (9m50s ago)", "1h"]), Health::Warn);
        assert_eq!(h(POD, &["a", "1/1", "Running", "3 (2h ago)", "1h"]), Health::Ok);
        assert_eq!(h(POD, &["a", "1/1", "Running", "3", "1h"]), Health::Ok);
    }

    #[test]
    fn workload_status_from_counts() {
        let cols = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let deploy = cols(&["NAME", "READY", "UP-TO-DATE", "AVAILABLE", "AGE"]);
        let st = |cells: &[&str]| workload_status(&deploy, &cols(cells));
        assert_eq!(st(&["d", "3/3", "3", "3", "1h"]), Some("Ready"));
        assert_eq!(st(&["d", "1/3", "3", "1", "1h"]), Some("Progressing"));
        assert_eq!(st(&["d", "3/3", "1", "3", "1h"]), Some("Progressing"));
        assert_eq!(st(&["d", "0/1", "1", "0", "1h"]), Some("Unavailable"));
        assert_eq!(st(&["d", "0/0", "0", "0", "1h"]), Some("ScaledDown"));
        let ds = cols(&["NAME", "DESIRED", "CURRENT", "READY", "UP-TO-DATE"]);
        assert_eq!(workload_status(&ds, &cols(&["ds", "2", "2", "2", "2"])), Some("Ready"));
        assert_eq!(h(&["NAME", "READY", "STATUS"], &["d", "0/1", "Unavailable"]), Health::Error);
        assert_eq!(h(&["NAME", "READY", "STATUS"], &["d", "0/0", "ScaledDown"]), Health::Done);
    }

    #[test]
    fn crd_ready_condition_columns() {
        let cols = &["NAME", "READY", "SECRET", "AGE"];
        assert_eq!(h(cols, &["c", "True", "s", "1h"]), Health::Ok);
        assert_eq!(h(cols, &["c", "False", "s", "1h"]), Health::Warn);
    }

    #[test]
    fn kinds_without_health_columns_are_ok() {
        assert_eq!(h(&["NAME", "DATA", "AGE"], &["cm", "3", "1h"]), Health::Ok);
    }

    #[test]
    fn short_rows_do_not_panic() {
        assert_eq!(h(POD, &["a"]), Health::Ok);
    }

    #[test]
    fn state_words_in_free_text() {
        assert_eq!(state_word("Running"), Some(Health::Ok));
        assert_eq!(state_word("CrashLoopBackOff"), Some(Health::Error));
        assert_eq!(state_word("Pending"), Some(Health::Warn));
        assert_eq!(state_word("Warning"), Some(Health::Warn));
        assert_eq!(state_word("Completed"), Some(Health::Done));
        assert_eq!(state_word("nginx"), None);
    }

    #[test]
    fn conditions_that_are_good_when_false() {
        assert_eq!(condition_health("Ready", "True"), Health::Ok);
        assert_eq!(condition_health("Ready", "False"), Health::Error);
        assert_eq!(condition_health("Ready", "Unknown"), Health::Error);
        assert_eq!(condition_health("DiskPressure", "False"), Health::Ok);
        assert_eq!(condition_health("DiskPressure", "True"), Health::Error);
        assert_eq!(condition_health("ReplicaFailure", "True"), Health::Error);
        assert_eq!(condition_health("ScalingLimited", "True"), Health::Warn);
        assert_eq!(condition_health("Paused", "False"), Health::Ok);
    }

    #[test]
    fn faults_are_warn_and_error() {
        assert!(Health::Warn.is_fault() && Health::Error.is_fault());
        assert!(!Health::Ok.is_fault() && !Health::Done.is_fault());
    }
}
