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

#[derive(Debug)]
pub enum Error {
    Invalid(String),
    NotFound(&'static str),
    Conflict(KeepAwakeErrorCode, &'static str),
    Write(std::io::Error),
}

#[derive(Clone)]
pub struct KeepAwake {
    state: Arc<Mutex<State>>,
}

struct State {
    file: RulesFile,
    holds: BTreeMap<u64, ActiveHold>,
    last_hold_id: u64,
    sample: Option<Sample>,
    work: Work,
    countdown_until: Option<Instant>,
    locks_failed: bool,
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
        let state = Arc::new(Mutex::new(State::new(RulesFile::load(rules_path))));
        let weak = Arc::downgrade(&state);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(SAMPLE_INTERVAL);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                let Some(state) = weak.upgrade() else { return };
                KeepAwake { state }.with_locks(State::sample).await;
            }
        });
        Self { state }
    }

    pub async fn view(&self) -> KeepAwakeView {
        self.with_locks(State::view).await
    }

    pub async fn update(&self, update: UpdateKeepAwake) -> Result<KeepAwakeView, Error> {
        self.with_state(|state| state.file.save(update)).await?;
        Ok(self.view().await)
    }

    /// Accepts an automatic shutdown or says why it must wait. The result tells
    /// whether the suspend must ignore system locks.
    pub async fn request_shutdown(&self) -> Result<bool, TurnOffRefusal> {
        self.with_locks(|state, locks| {
            let decision = state.evaluate(&locks);
            if decision.state != AwakeState::Idle {
                return Err(TurnOffRefusal {
                    state: decision.state,
                    reasons: decision.reasons,
                    retry_after_secs: decision.retry_after_secs,
                });
            }
            state.start_countdown();
            Ok(!state.file.rules.respect_system_locks)
        })
        .await
    }

    /// Ends timed holds too. The machine would wake up tomorrow still held by them.
    pub async fn force_shutdown(&self) {
        self.with_state(|state| {
            state.holds.retain(|_, hold| hold.owner.is_some());
            state.start_countdown();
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
        let state = self.state.clone();
        blocking(move || {
            // Asked while the state is free, because systemd can be slow to answer.
            let wanted = lock(&state).file.rules.respect_system_locks && locks::supported();
            let locks = wanted.then(locks::active);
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
            countdown_until: None,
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

    fn start_countdown(&mut self) {
        self.countdown_until = Some(Instant::now() + SHUTDOWN_COUNTDOWN);
    }

    fn hold(&mut self, new: NewHold) -> Result<u64, Error> {
        let now = Instant::now();
        if self.countdown_until.is_some_and(|end| now < end) {
            return Err(Error::Conflict(
                KeepAwakeErrorCode::ShuttingDown,
                "This computer is shutting down",
            ));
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
                reason: new.reason,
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
