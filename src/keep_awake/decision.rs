//! The decision itself, a pure function of what is known now.

use std::time::Duration;

use tokio::time::Instant;
use wakezilla_common::{AwakeState, KeepAwakeRules, ProcessRule, RuleStatus};

use super::processes::{Process, Sample};
use super::short;

/// A shorter retry could not learn anything new.
const MIN_RETRY_SECS: u64 = super::SAMPLE_INTERVAL.as_secs();

/// What is known about the last work on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    None,
    Active,
    Ended(Instant),
}

pub struct Snapshot<'a> {
    pub now: Instant,
    pub rules: &'a KeepAwakeRules,
    pub file_has_error: bool,
    pub processes: &'a [Process],
    pub sample: Option<&'a Sample>,
    pub holds: Vec<&'a str>,
    pub locks: &'a [String],
    pub work: Work,
}

#[derive(Debug)]
pub struct Decision {
    pub state: AwakeState,
    pub reasons: Vec<String>,
    pub retry_after_secs: u64,
    pub rule_status: Vec<RuleStatus>,
    /// Goes into the next snapshot.
    pub work: Work,
}

pub fn decide(snapshot: &Snapshot<'_>) -> Decision {
    let now = snapshot.now;
    let mut reasons = Vec::new();
    if snapshot.file_has_error {
        reasons.push("keep-awake.toml has an error".to_owned());
    }
    let rule_status = snapshot
        .rules
        .process
        .iter()
        .map(|rule| {
            let status = rule_status(rule, snapshot);
            if status.active {
                reasons.push(short(rule_reason(rule, status.io_kbps)));
            }
            status
        })
        .collect();
    reasons.extend(
        snapshot
            .holds
            .iter()
            .map(|reason| format!("hold: {reason}")),
    );
    reasons.extend(
        snapshot
            .locks
            .iter()
            .map(|lock| short(format!("system lock: {lock}"))),
    );

    let work = match snapshot.work {
        _ if !reasons.is_empty() => Work::Active,
        Work::Active => Work::Ended(now),
        earlier => earlier,
    };
    let grace = Duration::from_secs(u64::from(snapshot.rules.grace_minutes) * 60);
    let grace_left = match work {
        Work::Ended(at) => (at + grace).saturating_duration_since(now),
        _ => Duration::ZERO,
    };
    let (state, retry_after_secs) = if work == Work::Active {
        (AwakeState::Busy, grace.as_secs().max(MIN_RETRY_SECS))
    } else if grace_left > Duration::ZERO {
        (AwakeState::Grace, whole_secs(grace_left))
    } else {
        (AwakeState::Idle, 0)
    };
    Decision {
        state,
        reasons,
        retry_after_secs,
        rule_status,
        work,
    }
}

/// Rounds up, so that a caller who waits this long does not come back too early.
pub fn whole_secs(time: Duration) -> u64 {
    time.as_secs() + u64::from(time.subsec_nanos() > 0)
}

fn rule_status(rule: &ProcessRule, snapshot: &Snapshot<'_>) -> RuleStatus {
    let found: Vec<_> = snapshot
        .processes
        .iter()
        .filter(|process| process.matches(rule))
        .collect();
    if found.is_empty() {
        return RuleStatus::default();
    }
    let io_kbps = snapshot.sample.and_then(|sample| {
        let rates = found.iter().map(|p| sample.rate(p, snapshot.now));
        rates.sum::<Option<u64>>().map(|bytes| bytes / 1000)
    });
    RuleStatus {
        running: true,
        // Until it is measured, a running process may be working.
        active: match (rule.min_io_kbps, io_kbps) {
            (Some(min), Some(current)) => current >= min,
            _ => true,
        },
        io_kbps,
    }
}

fn rule_reason(rule: &ProcessRule, io_kbps: Option<u64>) -> String {
    let name = &rule.name;
    match (rule.min_io_kbps, io_kbps) {
        (Some(_), Some(kbps)) => format!("process {name} I/O {kbps} KB/s"),
        (Some(_), None) => format!("process {name} running, disk use not measured yet"),
        (None, _) => format!("process {name} running"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::processes::tests::{process, rule};
    use super::*;

    fn rules(process: Vec<ProcessRule>) -> KeepAwakeRules {
        KeepAwakeRules {
            process,
            ..Default::default()
        }
    }

    fn snapshot(rules: &KeepAwakeRules, now: Instant, work: Work) -> Snapshot<'_> {
        Snapshot {
            now,
            rules,
            file_has_error: false,
            processes: &[],
            sample: None,
            holds: Vec::new(),
            locks: &[],
            work,
        }
    }

    #[tokio::test]
    async fn busy_then_grace_then_idle() {
        let rules = rules(vec![rule("restic")]);
        let start = Instant::now();
        let running = [process(1, "restic")];

        let busy = decide(&Snapshot {
            processes: &running,
            ..snapshot(&rules, start, Work::None)
        });
        assert_eq!(busy.state, AwakeState::Busy);
        assert_eq!(busy.reasons, ["process restic running"]);
        assert_eq!(busy.retry_after_secs, 600);

        let ended = start + Duration::from_secs(30);
        let grace = decide(&snapshot(&rules, ended, busy.work));
        assert_eq!(grace.state, AwakeState::Grace);
        assert_eq!(grace.retry_after_secs, 600);

        let later = ended + Duration::from_millis(359_500);
        let grace = decide(&snapshot(&rules, later, grace.work));
        assert_eq!(grace.state, AwakeState::Grace);
        assert_eq!(grace.retry_after_secs, 241);

        let idle = decide(&snapshot(
            &rules,
            later + Duration::from_secs(grace.retry_after_secs),
            grace.work,
        ));
        assert_eq!(idle.state, AwakeState::Idle);
        assert!(idle.reasons.is_empty());
    }

    #[tokio::test]
    async fn work_that_comes_back_starts_the_wait_again() {
        let rules = rules(vec![rule("restic")]);
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let running = [process(1, "restic")];
        let busy = decide(&Snapshot {
            processes: &running,
            ..snapshot(&rules, at(500), Work::Ended(start))
        });
        let grace = decide(&snapshot(&rules, at(515), busy.work));
        assert_eq!(grace.retry_after_secs, 600);
    }

    #[tokio::test]
    async fn no_wait_when_grace_is_zero() {
        let rules = KeepAwakeRules {
            grace_minutes: 0,
            ..rules(vec![rule("restic")])
        };
        let now = Instant::now();
        let running = [process(1, "restic")];
        let busy = decide(&Snapshot {
            processes: &running,
            ..snapshot(&rules, now, Work::None)
        });
        assert_eq!(busy.retry_after_secs, 15);
        assert_eq!(
            decide(&snapshot(&rules, now, busy.work)).state,
            AwakeState::Idle
        );
    }

    #[tokio::test]
    async fn io_rule_needs_the_rate() {
        let rules = rules(vec![ProcessRule {
            min_io_kbps: Some(50),
            ..rule("qbittorrent")
        }]);
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let read = |a, b| {
            let mut found = [process(1, "qbittorrent"), process(2, "qbittorrent")];
            found[0].io_total = a;
            found[1].io_total = b;
            found
        };
        let status = |sample: Option<&Sample>, processes: &[Process], now| {
            let mut decision = decide(&Snapshot {
                processes,
                sample,
                ..snapshot(&rules, now, Work::None)
            });
            (decision.rule_status.remove(0), decision.reasons)
        };

        let first = Sample::take(None, &read(1_000_000, 0), start);
        let (unmeasured, _) = status(Some(&first), &read(1_000_000, 0), start);
        assert!(unmeasured.running && unmeasured.active);
        assert_eq!(unmeasured.io_kbps, None);

        // 30 KB/s and 20 KB/s: only the sum reaches the limit.
        let working = read(1_450_000, 300_000);
        let second = Sample::take(Some(&first), &working, at(15));
        let (busy, reasons) = status(Some(&second), &working, at(16));
        assert!(busy.active);
        assert_eq!(busy.io_kbps, Some(50));
        assert_eq!(reasons, ["process qbittorrent I/O 50 KB/s"]);

        let third = Sample::take(Some(&second), &working, at(30));
        let (idle, reasons) = status(Some(&third), &working, at(31));
        assert!(idle.running && !idle.active);
        assert_eq!(idle.io_kbps, Some(0));
        assert!(reasons.is_empty());

        // The rate of the last sample does not keep a process that is gone.
        let (gone, _) = status(Some(&second), &[], at(16));
        assert_eq!(gone, RuleStatus::default());
    }

    #[tokio::test]
    async fn holds_locks_and_a_broken_file_are_work() {
        let rules = rules(Vec::new());
        let now = Instant::now();
        let locks = ["Unattended Upgrades (upgrade in progress)".to_owned()];
        let decision = decide(&Snapshot {
            file_has_error: true,
            holds: vec!["rsync"],
            locks: &locks,
            ..snapshot(&rules, now, Work::None)
        });
        assert_eq!(decision.state, AwakeState::Busy);
        assert_eq!(
            decision.reasons,
            [
                "keep-awake.toml has an error",
                "hold: rsync",
                "system lock: Unattended Upgrades (upgrade in progress)",
            ]
        );
    }

    #[tokio::test]
    async fn long_names_do_not_make_a_long_refusal() {
        let name = "x".repeat(70_000);
        let rules = rules(vec![rule(&name)]);
        let now = Instant::now();
        let decision = decide(&Snapshot {
            processes: &[process(1, &name)],
            locks: std::slice::from_ref(&name),
            ..snapshot(&rules, now, Work::None)
        });
        assert_eq!(decision.reasons.len(), 2);
        for reason in decision.reasons {
            assert!(reason.chars().count() <= 101, "{}", reason.len());
        }
    }

    #[tokio::test]
    async fn nothing_to_protect_is_idle() {
        let rules = rules(Vec::new());
        let decision = decide(&snapshot(&rules, Instant::now(), Work::None));
        assert_eq!(decision.state, AwakeState::Idle);
        assert_eq!(decision.work, Work::None);
    }
}
