//! What runs on this computer and how much it uses the disk.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use sysinfo::{
    Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, ThreadKind, UpdateKind,
};
use tokio::time::Instant;
use wakezilla_common::{ProcessRule, RunningProgram};

/// Linux cuts process names at this length.
const CUT_NAME_LEN: usize = 15;
/// An older measurement says nothing about now.
const MAX_SAMPLE_AGE: Duration = Duration::from_secs(60);

/// The start time tells a process from a later one with the same PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcessId {
    pub pid: u32,
    pub started: u64,
}

#[derive(Debug, Clone)]
pub struct Process {
    pub id: ProcessId,
    pub name: String,
    /// File name of the executable.
    pub exe: Option<String>,
    pub args: String,
    pub kernel_thread: bool,
    /// Bytes read and written on disk since the process started.
    pub io_total: u64,
    pub age: Duration,
}

impl Process {
    pub fn matches(&self, rule: &ProcessRule) -> bool {
        let named = |actual: &str| same_name(actual, rule.name.trim(), cfg!(windows));
        (named(&self.name) || self.exe.as_deref().is_some_and(named))
            && rule
                .args_contains
                .as_deref()
                .is_none_or(|text| self.args.contains(text))
    }

    fn display_name(&self) -> &str {
        match self.exe.as_deref() {
            Some(exe) if self.name.len() >= CUT_NAME_LEN && exe.starts_with(&self.name) => exe,
            _ => &self.name,
        }
    }
}

/// Windows ignores case, and people leave out `.exe`.
fn same_name(actual: &str, wanted: &str, windows: bool) -> bool {
    if !windows {
        return actual == wanted;
    }
    let bare = |name: &str| name.to_lowercase().trim_end_matches(".exe").to_owned();
    bare(actual) == bare(wanted)
}

/// Every live process.
pub fn running() -> Vec<Process> {
    read(ProcessesToUpdate::All)
}

pub fn find(pid: u32) -> Option<ProcessId> {
    let pids = [Pid::from_u32(pid)];
    read(ProcessesToUpdate::Some(&pids)).first().map(|p| p.id)
}

fn read(which: ProcessesToUpdate<'_>) -> Vec<Process> {
    // A `System` that is used again keeps the name a process had before `exec`.
    let mut system = System::new();
    system.refresh_processes_specifics(
        which,
        true,
        ProcessRefreshKind::nothing()
            .with_disk_usage()
            .with_exe(UpdateKind::Always)
            .with_cmd(UpdateKind::Always)
            .without_tasks(),
    );
    // Linux derives the start time from the boot time, which moves when the clock is set.
    let boot_time = if cfg!(target_os = "linux") {
        System::boot_time()
    } else {
        0
    };
    system
        .processes()
        .values()
        .filter(|p| !has_ended(p))
        .map(|p| {
            let disk = p.disk_usage();
            Process {
                id: ProcessId {
                    pid: p.pid().as_u32(),
                    started: p.start_time().saturating_sub(boot_time),
                },
                name: p.name().to_string_lossy().into_owned(),
                exe: p
                    .exe()
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned()),
                args: p.cmd().join(" ".as_ref()).to_string_lossy().into_owned(),
                kernel_thread: p.thread_kind() == Some(ThreadKind::Kernel),
                io_total: disk
                    .total_read_bytes
                    .saturating_add(disk.total_written_bytes),
                age: Duration::from_secs(p.run_time()),
            }
        })
        .collect()
}

fn has_ended(process: &sysinfo::Process) -> bool {
    match process.status() {
        ProcessStatus::Dead => true,
        // Linux also shows this state when only the main thread ended.
        ProcessStatus::Zombie if cfg!(target_os = "linux") => {
            std::fs::read_dir(format!("/proc/{}/task", process.pid()))
                .map_or(true, |threads| threads.count() <= 1)
        }
        ProcessStatus::Zombie => true,
        _ => false,
    }
}

/// Disk use between two readings.
#[derive(Debug)]
pub struct Sample {
    at: Instant,
    totals: HashMap<ProcessId, u64>,
    /// Bytes per second. Absent when there was no recent reading to compare with.
    rates: Option<HashMap<ProcessId, u64>>,
}

impl Sample {
    pub fn take(previous: Option<&Sample>, processes: &[Process], now: Instant) -> Self {
        let rates = previous
            .filter(|previous| now - previous.at <= MAX_SAMPLE_AGE)
            .map(|previous| {
                let time = now - previous.at;
                let rate = |p: &Process| match previous.totals.get(&p.id) {
                    Some(before) => per_second(p.io_total.saturating_sub(*before), time),
                    None => rate_since_start(p, time),
                };
                processes.iter().map(|p| (p.id, rate(p))).collect()
            });
        Self {
            at: now,
            totals: processes.iter().map(|p| (p.id, p.io_total)).collect(),
            rates,
        }
    }

    pub fn has_rates(&self, now: Instant) -> bool {
        self.rates.is_some() && now - self.at <= MAX_SAMPLE_AGE
    }

    /// Bytes per second.
    pub fn rate(&self, process: &Process, now: Instant) -> Option<u64> {
        let rates = self.rates.as_ref().filter(|_| self.has_rates(now))?;
        Some(
            rates
                .get(&process.id)
                .copied()
                .unwrap_or_else(|| rate_since_start(process, now - self.at)),
        )
    }
}

/// For a process that is not in the reading from `time` ago.
fn rate_since_start(process: &Process, time: Duration) -> u64 {
    per_second(process.io_total, time.min(process.age))
}

fn per_second(bytes: u64, time: Duration) -> u64 {
    (bytes as f64 / time.as_secs_f64().max(1.0)) as u64
}

/// One line per program, the busiest first.
pub fn programs(processes: &[Process], sample: &Sample, now: Instant) -> Vec<RunningProgram> {
    let mut by_name = BTreeMap::<&str, u64>::new();
    for process in processes.iter().filter(|p| !p.kernel_thread) {
        *by_name.entry(process.display_name()).or_default() +=
            sample.rate(process, now).unwrap_or(0);
    }
    let mut programs: Vec<_> = by_name
        .into_iter()
        .map(|(name, bytes)| RunningProgram {
            name: name.to_owned(),
            io_kbps: bytes / 1000,
        })
        .collect();
    programs.sort_by_key(|program| std::cmp::Reverse(program.io_kbps));
    programs
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn process(pid: u32, name: &str) -> Process {
        Process {
            id: ProcessId { pid, started: 100 },
            name: name.into(),
            exe: Some(name.into()),
            args: name.into(),
            kernel_thread: false,
            io_total: 0,
            age: Duration::from_secs(3600),
        }
    }

    pub fn rule(name: &str) -> ProcessRule {
        ProcessRule {
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn name_matches_process_or_executable() {
        let cut = Process {
            name: "a-very-long-pro".into(),
            exe: Some("a-very-long-program".into()),
            ..process(1, "")
        };
        assert!(cut.matches(&rule("a-very-long-pro")));
        assert!(cut.matches(&rule("a-very-long-program")));
        assert!(!cut.matches(&rule("a-very-long")));

        let script = Process {
            exe: Some("bash".into()),
            ..process(1, "backup.sh")
        };
        assert!(script.matches(&rule("backup.sh")));
        assert!(script.matches(&rule("bash")));
    }

    #[test]
    fn only_windows_ignores_case_and_the_exe_suffix() {
        assert!(same_name("qBittorrent.exe", "qbittorrent", true));
        assert!(same_name("qbittorrent", "QBITTORRENT.EXE", true));
        assert!(!same_name("qbittorrent.exe", "bittorrent", true));
        assert!(!same_name("qBittorrent", "qbittorrent", false));
        assert!(!same_name("wine.exe", "wine", false));
    }

    #[test]
    fn args_contains_separates_same_name() {
        let with_args = |args: &str| Process {
            args: args.into(),
            ..process(1, "python3")
        };
        let backup = ProcessRule {
            args_contains: Some("backup.py --all".into()),
            ..rule("python3")
        };
        assert!(with_args("python3 /srv/backup.py --all").matches(&backup));
        assert!(!with_args("python3 /srv/web.py").matches(&backup));
        assert!(!with_args("python3 /srv/BACKUP.PY --ALL").matches(&backup));
    }

    #[cfg(unix)]
    #[test]
    fn zombie_does_not_count() {
        let mut child = std::process::Command::new("sleep")
            .arg("300")
            .spawn()
            .unwrap();
        let pid = child.id();
        assert!(find(pid).is_some());
        assert!(running().iter().any(|p| p.id.pid == pid));

        // Nobody collects the exit status yet, so the PID stays in the process table.
        child.kill().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while find(pid).is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(find(pid), None);
        assert!(!running().iter().any(|p| p.id.pid == pid));
        child.wait().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_without_its_main_thread_still_counts() {
        extern "C" fn work(_: *mut libc::c_void) -> *mut libc::c_void {
            unsafe { libc::pause() };
            std::ptr::null_mut()
        }
        // SAFETY: the child calls only C functions that work after a fork. The
        // system call ends its main thread, and the alarm ends a forgotten child.
        let pid = unsafe {
            let pid = libc::fork();
            if pid == 0 {
                libc::alarm(60);
                let mut thread = 0;
                libc::pthread_create(&mut thread, std::ptr::null(), work, std::ptr::null_mut());
                libc::syscall(libc::SYS_exit, 0);
            }
            pid
        };
        assert!(pid > 0);
        let pid = pid as u32;
        let is_zombie = || {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            stat.rsplit_once(") ").unwrap().1.starts_with('Z')
        };
        let wait_for = |done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !done() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for(&is_zombie);
        let (zombie, alive) = (is_zombie(), find(pid).is_some());
        // SAFETY: this is the child from above, and nobody collected it yet.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        wait_for(&|| find(pid).is_none());
        let ended = find(pid).is_none();
        unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), 0) };
        assert!(zombie);
        assert!(alive);
        assert!(ended);
    }

    #[cfg(unix)]
    #[test]
    fn exec_changes_the_name() {
        use std::io::{Read, Write};
        let mut child = std::process::Command::new("sh")
            .args(["-c", "echo ready; read _; exec sleep 300"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut [0; 6])
            .unwrap();
        let named = |name: &str| {
            running()
                .iter()
                .any(|p| p.id.pid == child.id() && p.matches(&rule(name)))
        };
        let (before, id) = (named("sleep"), find(child.id()));

        child.stdin.as_ref().unwrap().write_all(b"\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !named("sleep") && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let (after, same) = (named("sleep"), find(child.id()) == id);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!before);
        assert!(after);
        assert!(same, "exec keeps the process");
    }

    #[tokio::test]
    async fn a_rate_needs_two_recent_readings() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let app = |io_total| Process {
            io_total,
            ..process(1, "app")
        };

        let first = Sample::take(None, &[app(5_000_000)], start);
        assert_eq!(first.rate(&app(5_000_000), start), None);

        let second = Sample::take(Some(&first), &[app(5_150_000)], at(15));
        assert_eq!(second.rate(&app(9_000_000), at(20)), Some(10_000));
        assert_eq!(second.rate(&app(9_000_000), at(15 + 61)), None);

        let late = Sample::take(Some(&first), &[app(5_150_000)], at(61));
        assert_eq!(late.rate(&app(5_150_000), at(61)), None);
    }

    #[tokio::test]
    async fn a_process_that_started_after_the_sample_has_a_rate() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let first = Sample::take(None, &[], start);
        let second = Sample::take(Some(&first), &[], at(15));
        let new = Process {
            io_total: 1_000_000,
            ..process(7, "app")
        };
        assert_eq!(second.rate(&new, at(25)), Some(100_000));
    }

    #[tokio::test]
    async fn a_new_process_is_measured_over_its_own_age() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let backup = |age, io_total| Process {
            io_total,
            age: Duration::from_secs(age),
            ..process(7, "backup")
        };
        let first = Sample::take(None, &[], start);
        let second = Sample::take(Some(&first), &[backup(5, 4_000_000)], at(15));
        assert_eq!(second.rate(&backup(5, 4_000_000), at(15)), Some(800_000));

        // From now on the time between the samples counts.
        let third = Sample::take(Some(&second), &[backup(6, 5_500_000)], at(30));
        assert_eq!(third.rate(&backup(6, 5_500_000), at(30)), Some(100_000));

        // It started after the last sample.
        let empty = Sample::take(Some(&first), &[], at(15));
        assert_eq!(empty.rate(&backup(4, 4_000_000), at(25)), Some(1_000_000));
    }

    #[tokio::test]
    async fn programs_are_grouped_and_the_busiest_comes_first() {
        let start = Instant::now();
        let end = start + Duration::from_secs(10);
        let with_io = |pid, name: &str, io_total| Process {
            io_total,
            ..process(pid, name)
        };
        let before = [with_io(1, "web", 0), with_io(2, "web", 0)];
        let after = [
            with_io(1, "web", 100_000),
            with_io(2, "web", 200_000),
            with_io(3, "idle-b", 0),
            with_io(4, "idle-a", 0),
            Process {
                kernel_thread: true,
                ..process(5, "kworker")
            },
            Process {
                exe: Some("a-very-long-program".into()),
                ..with_io(6, "a-very-long-pro", 5_000_000)
            },
        ];
        let first = Sample::take(None, &before, start);
        let second = Sample::take(Some(&first), &after, end);
        let listed: Vec<_> = programs(&after, &second, end)
            .into_iter()
            .map(|p| (p.name, p.io_kbps))
            .collect();
        assert_eq!(
            listed,
            [
                ("a-very-long-program".to_owned(), 500),
                ("web".to_owned(), 30),
                ("idle-a".to_owned(), 0),
                ("idle-b".to_owned(), 0),
            ]
        );
    }
}
