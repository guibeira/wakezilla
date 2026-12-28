//! Decides on the target machine whether an automatic shutdown must wait.

mod decision;
pub(crate) mod locks;
mod processes;
mod rules;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior};
use wakezilla_common::{
    AwakeState, Hold, HoldSource, KeepAwakeErrorCode, KeepAwakeView, NewHold, RunningProgram,
    TurnOffRefusal, UpdateKeepAwake, MAX_HOLD_SECS,
};

use decision::{decide, whole_secs, Decision, Snapshot, Work};
use processes::{Process, ProcessId, Sample};
use rules::RulesFile;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(15);
/// Longer than the wait before the suspend, so no hold is accepted and then cut.
const SHUTDOWN_COUNTDOWN: Duration = Duration::from_secs(10);
/// Together these keep a refusal below the 64 KiB that the proxy reads.
const MAX_HOLDS: usize = 100;
const MAX_REASON_CHARS: usize = 100;

#[derive(Debug)]
pub enum Error {
    Invalid(String),
    NotFound(&'static str),
    Conflict(KeepAwakeErrorCode, &'static str),
    Write(std::io::Error),
}

/// Reads the system locks. `None` where this computer has none to read.
type LockReader = Arc<dyn Fn() -> Option<anyhow::Result<Vec<String>>> + Send + Sync>;

#[derive(Clone)]
pub struct KeepAwake {
    state: Arc<Mutex<State>>,
    read_locks: LockReader,
}

struct State {
    file: RulesFile,
    holds: BTreeMap<u64, ActiveHold>,
    last_hold_id: u64,
    sample: Option<Sample>,
    work: Work,
    countdown: Option<Countdown>,
    locks_failed: bool,
}

struct Countdown {
    until: Instant,
    ignore_locks: bool,
}

struct ActiveHold {
    reason: String,
    source: HoldSource,
    owner: Option<ProcessId>,
    expires: Option<Instant>,
}

impl ActiveHold {
    fn is_active(&self, now: Instant) -> bool {
        self.expires.is_none_or(|end| now < end)
            && self
                .owner
                .is_none_or(|owner| processes::find(owner.pid) == Some(owner))
    }
}

impl KeepAwake {
    /// Loads the rules and samples until the last clone is dropped. Needs a Tokio runtime.
    pub fn start(rules_path: PathBuf) -> Self {
        let read_locks = || locks::supported().then(locks::active);
        Self::with_lock_reader(rules_path, Arc::new(read_locks))
    }

    fn with_lock_reader(rules_path: PathBuf, read_locks: LockReader) -> Self {
        let state = Arc::new(Mutex::new(State::new(RulesFile::load(rules_path))));
        let guard = Self { state, read_locks };
        let weak = Arc::downgrade(&guard.state);
        let read_locks = guard.read_locks.clone();
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(SAMPLE_INTERVAL);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                let Some(state) = weak.upgrade() else { return };
                let read_locks = read_locks.clone();
                let guard = Self { state, read_locks };
                // One failed sample must not end the ones after it.
                let sample = async move { guard.with_locks(State::sample).await };
                if let Err(error) = tokio::spawn(sample).await {
                    tracing::error!("Could not sample the processes: {error}");
                }
            }
        });
        guard
    }

    pub async fn view(&self) -> KeepAwakeView {
        self.with_locks(State::view).await
    }

    pub async fn update(&self, update: UpdateKeepAwake) -> Result<KeepAwakeView, Error> {
        self.with_state(|state| state.file.save(update)).await?;
        Ok(self.view().await)
    }

    /// Accepts an automatic shutdown or says why it must wait. `power` learns
    /// whether the suspend must ignore system locks. It runs with the decision, so
    /// a caller that leaves cannot separate them.
    pub async fn request_shutdown(
        &self,
        power: impl FnOnce(bool) + Send + 'static,
    ) -> Result<(), TurnOffRefusal> {
        self.with_locks(|state, locks| {
            let ignore_locks = !state.file.rules.respect_system_locks;
            if !state.is_shutting_down(ignore_locks) {
                let decision = state.evaluate(&locks);
                if decision.state != AwakeState::Idle {
                    return Err(TurnOffRefusal {
                        state: decision.state,
                        reasons: decision.reasons,
                        retry_after_secs: decision.retry_after_secs,
                    });
                }
                state.shut_down(ignore_locks, power);
            }
            Ok(())
        })
        .await
    }

    /// Ends timed holds too. The machine would wake up tomorrow still held by them.
    pub async fn force_shutdown(&self, power: impl FnOnce(bool) + Send + 'static) {
        self.with_state(|state| {
            state.holds.retain(|_, hold| hold.owner.is_some());
            if !state.is_shutting_down(true) {
                state.shut_down(true, power);
            }
        })
        .await
    }

    pub async fn hold(&self, new: NewHold) -> Result<u64, Error> {
        if new.pid.is_none() && new.ttl_secs.is_none() {
            return Err(Error::Invalid("A hold needs a pid or ttl_secs".into()));
        }
        if new
            .ttl_secs
            .is_some_and(|ttl| !(1..=MAX_HOLD_SECS).contains(&ttl))
        {
            return Err(Error::Invalid(format!(
                "ttl_secs must be between 1 and {MAX_HOLD_SECS}"
            )));
        }
        self.with_state(|state| state.hold(new)).await
    }

    pub async fn release(&self, id: u64) -> Result<(), Error> {
        self.with_state(move |state| state.holds.remove(&id))
            .await
            .map(|_| ())
            .ok_or(Error::NotFound("No such hold"))
    }

    pub async fn programs(&self) -> Vec<RunningProgram> {
        let recent = self.with_state(|state| {
            let sample = state.sample.as_ref()?;
            let processes = sample.has_rates(Instant::now()).then(processes::running)?;
            Some(processes::programs(&processes, sample, Instant::now()))
        });
        if let Some(programs) = recent.await {
            return programs;
        }
        let first = blocking(|| Sample::take(None, &processes::running(), Instant::now())).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        blocking(move || {
            let (processes, now) = (processes::running(), Instant::now());
            let sample = Sample::take(Some(&first), &processes, now);
            processes::programs(&processes, &sample, now)
        })
        .await
    }

    async fn with_state<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut State) -> T + Send + 'static,
    ) -> T {
        let state = self.state.clone();
        blocking(move || work(&mut lock(&state))).await
    }

    async fn with_locks<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut State, Vec<String>) -> T + Send + 'static,
    ) -> T {
        let (state, read_locks) = (self.state.clone(), self.read_locks.clone());
        blocking(move || {
            // Asked while the state is free, because systemd can be slow to answer.
            let wanted = lock(&state).file.rules.respect_system_locks;
            let locks = if wanted { read_locks() } else { None };
            let mut state = lock(&state);
            let locks = state.known_locks(locks);
            work(&mut state, locks)
        })
        .await
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work)
        .await
        .expect("keep-awake work must not panic")
}

/// Cuts a long reason. The proxy does not read an answer that is too long, and to refuse
/// the hold would leave its work without protection.
fn short(mut reason: String) -> String {
    if let Some((end, _)) = reason.char_indices().nth(MAX_REASON_CHARS) {
        reason.truncate(end);
        reason.push('…');
    }
    reason
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|error| error.into_inner())
}

impl State {
    fn new(file: RulesFile) -> Self {
        // Disk use is not measured yet, so the rules start with the final wait.
        let work = if file.rules.process.is_empty() {
            Work::None
        } else {
            Work::Ended(Instant::now())
        };
        Self {
            file,
            holds: BTreeMap::new(),
            last_hold_id: 0,
            sample: None,
            work,
            countdown: None,
            locks_failed: false,
        }
    }

    fn known_locks(&mut self, locks: Option<anyhow::Result<Vec<String>>>) -> Vec<String> {
        let failed_before = self.locks_failed;
        self.locks_failed = matches!(locks, Some(Err(_)));
        match locks {
            Some(Err(error)) if !failed_before => {
                tracing::warn!("Continuing without system locks: {error:#}");
                Vec::new()
            }
            Some(Ok(locks)) => locks,
            _ => Vec::new(),
        }
    }

    fn processes(&self) -> Vec<Process> {
        if self.file.rules.process.is_empty() {
            Vec::new()
        } else {
            processes::running()
        }
    }

    fn sample(&mut self, locks: Vec<String>) {
        let processes = self.processes();
        self.sample = (!self.file.rules.process.is_empty())
            .then(|| Sample::take(self.sample.as_ref(), &processes, Instant::now()));
        self.decide(&processes, &locks);
    }

    fn evaluate(&mut self, locks: &[String]) -> Decision {
        let processes = self.processes();
        self.decide(&processes, locks)
    }

    fn decide(&mut self, processes: &[Process], locks: &[String]) -> Decision {
        let now = Instant::now();
        self.holds.retain(|_, hold| hold.is_active(now));
        let decision = decide(&Snapshot {
            now,
            rules: &self.file.rules,
            file_has_error: self.file.error.is_some(),
            processes,
            sample: self.sample.as_ref(),
            holds: self.holds.values().map(|h| h.reason.as_str()).collect(),
            locks,
            work: self.work,
        });
        self.work = decision.work;
        decision
    }

    /// Whether a countdown already does what a new request wants. A second suspend
    /// would come just after the next wake.
    fn is_shutting_down(&self, ignore_locks: bool) -> bool {
        self.countdown.as_ref().is_some_and(|countdown| {
            Instant::now() < countdown.until && (countdown.ignore_locks || !ignore_locks)
        })
    }

    fn shut_down(&mut self, ignore_locks: bool, power: impl FnOnce(bool)) {
        self.countdown = Some(Countdown {
            until: Instant::now() + SHUTDOWN_COUNTDOWN,
            ignore_locks,
        });
        power(ignore_locks);
    }

    fn hold(&mut self, new: NewHold) -> Result<u64, Error> {
        let now = Instant::now();
        if self.is_shutting_down(false) {
            return Err(Error::Conflict(
                KeepAwakeErrorCode::ShuttingDown,
                "This computer is shutting down",
            ));
        }
        if self.holds.len() >= MAX_HOLDS {
            self.holds.retain(|_, hold| hold.is_active(now));
        }
        if self.holds.len() >= MAX_HOLDS {
            return Err(Error::Invalid(format!(
                "This computer already has {MAX_HOLDS} holds. End one first"
            )));
        }
        let owner = match new.pid {
            Some(pid) => {
                Some(processes::find(pid).ok_or(Error::NotFound("No process has this PID"))?)
            }
            None => None,
        };
        self.last_hold_id += 1;
        self.holds.insert(
            self.last_hold_id,
            ActiveHold {
                reason: short(new.reason),
                source: new.source,
                owner,
                expires: new.ttl_secs.map(|ttl| now + Duration::from_secs(ttl)),
            },
        );
        // The final wait follows also when the hold ends before anyone looks.
        self.work = Work::Active;
        Ok(self.last_hold_id)
    }

    fn view(&mut self, locks: Vec<String>) -> KeepAwakeView {
        let decision = self.evaluate(&locks);
        let now = Instant::now();
        KeepAwakeView {
            hostname: sysinfo::System::host_name().unwrap_or_default(),
            rules: self.file.rules.clone(),
            revision: self.file.revision.clone(),
            file_error: self.file.error.clone(),
            state: decision.state,
            reasons: decision.reasons,
            grace_remaining_secs: (decision.state == AwakeState::Grace)
                .then_some(decision.retry_after_secs),
            rule_status: decision.rule_status,
            holds: self
                .holds
                .iter()
                .map(|(id, hold)| Hold {
                    id: *id,
                    reason: hold.reason.clone(),
                    source: hold.source,
                    pid: hold.owner.map(|owner| owner.pid),
                    remaining_secs: hold
                        .expires
                        .map(|end| whole_secs(end.saturating_duration_since(now))),
                })
                .collect(),
            system_locks_supported: locks::supported(),
            system_locks: locks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    fn guard(
        rules: &str,
        read_locks: impl Fn() -> Option<anyhow::Result<Vec<String>>> + Send + Sync + 'static,
    ) -> KeepAwake {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keep-awake.toml");
        std::fs::write(&path, rules).unwrap();
        KeepAwake::with_lock_reader(path, Arc::new(read_locks))
    }

    #[tokio::test]
    async fn system_locks_reach_the_decision() {
        let active = Arc::new(Mutex::new(vec!["dnf (Upgrade)".to_owned()]));
        let reader = || {
            let active = active.clone();
            move || Some(Ok(active.lock().unwrap().clone()))
        };

        let respects = guard("", reader());
        let refusal = respects.request_shutdown(|_| ()).await.unwrap_err();
        assert_eq!(refusal.state, AwakeState::Busy);
        assert_eq!(refusal.reasons, ["system lock: dnf (Upgrade)"]);
        assert_eq!(respects.view().await.system_locks, ["dnf (Upgrade)"]);

        let ignores = guard("respect_system_locks = false", reader());
        assert!(ignores.request_shutdown(|_| ()).await.is_ok());
        assert!(ignores.view().await.system_locks.is_empty());

        active.lock().unwrap().clear();
        let refusal = respects.request_shutdown(|_| ()).await.unwrap_err();
        assert_eq!(refusal.state, AwakeState::Grace);
    }

    #[tokio::test(start_paused = true)]
    async fn force_takes_over_a_countdown_that_respects_locks() {
        let guard = guard("", || None);
        let (calls, called) = mpsc::channel();
        let power = || {
            let calls = calls.clone();
            move |ignore_locks| calls.send(ignore_locks).unwrap()
        };
        let called = || called.try_iter().collect::<Vec<_>>();

        guard.request_shutdown(power()).await.unwrap();
        assert_eq!(called(), [false]);
        tokio::time::advance(Duration::from_secs(3)).await;
        guard.request_shutdown(power()).await.unwrap();
        assert!(called().is_empty());
        guard.force_shutdown(power()).await;
        assert_eq!(called(), [true]);

        // The wait before the suspend began again, so holds stay refused.
        tokio::time::advance(Duration::from_secs(9)).await;
        guard.force_shutdown(power()).await;
        guard.request_shutdown(power()).await.unwrap();
        assert!(called().is_empty());
        let hold = NewHold {
            ttl_secs: Some(60),
            ..Default::default()
        };
        assert!(guard.hold(hold.clone()).await.is_err());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(guard.hold(hold).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_sample_does_not_stop_the_next_ones() {
        let samples = Arc::new(AtomicUsize::new(0));
        let count = samples.clone();
        let _guard = guard("", move || {
            assert_ne!(count.fetch_add(1, Ordering::Relaxed), 0, "first sample");
            None
        });
        tokio::time::sleep(SAMPLE_INTERVAL * 5 / 2).await;
        assert_eq!(samples.load(Ordering::Relaxed), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn holds_that_ended_make_room() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = State::new(RulesFile::load(dir.path().join("keep-awake.toml")));
        let mut hold = |ttl| {
            state.hold(NewHold {
                ttl_secs: Some(ttl),
                ..Default::default()
            })
        };
        hold(5).unwrap();
        for _ in 1..100 {
            hold(60).unwrap();
        }
        assert!(matches!(hold(60), Err(Error::Invalid(_))));
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(hold(60).is_ok());
        assert!(hold(60).is_err());
    }

    #[tokio::test]
    async fn reused_pid_does_not_keep_the_hold() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = State::new(RulesFile::load(dir.path().join("keep-awake.toml")));
        state
            .hold(NewHold {
                reason: "job".into(),
                pid: Some(std::process::id()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(state.evaluate(&[]).state, AwakeState::Busy);

        // The same PID now belongs to a process that started at another time.
        let hold = state.holds.values_mut().next().unwrap();
        hold.owner.as_mut().unwrap().started -= 1;
        assert_eq!(state.evaluate(&[]).state, AwakeState::Grace);
        assert!(state.holds.is_empty());
    }
}
