//! `wakezilla hold`.

use crate::config;
use crate::local_client::LocalClient;
use anyhow::{Context, Result};
use clap::{ArgGroup, Parser};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;
use wakezilla_common::{Hold, NewHold, MAX_HOLD_SECS};

/// Keep this machine on while work runs
#[derive(Parser, Debug)]
#[command(group(ArgGroup::new("form").required(true).args(["command", "pid", "ttl_secs", "list", "release"])))]
pub struct HoldArgs {
    /// Command to run; the hold lasts until it ends
    #[arg(last = true, value_name = "COMMAND")]
    pub command: Vec<OsString>,

    /// Hold until this process ends
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub pid: Option<u32>,

    /// Hold for a fixed time, such as 90m, 2h or 1h30m
    #[arg(long = "for", value_name = "TIME", value_parser = parse_duration)]
    pub ttl_secs: Option<u64>,

    /// Show the active holds
    #[arg(long)]
    pub list: bool,

    /// End one hold
    #[arg(long, value_name = "ID")]
    pub release: Option<u64>,

    /// Text shown on the screens (default: the program name, never its arguments)
    #[arg(long, conflicts_with_all = ["list", "release"])]
    pub reason: Option<String>,

    /// Port of the client service on this machine
    #[arg(long)]
    pub port: Option<u16>,
}

fn parse_duration(text: &str) -> Result<u64, String> {
    let invalid = || "use a time such as 90m, 2h or 1h30m, up to 30 days".to_string();
    let number = |digits: &str| {
        // `parse` alone also accepts a sign.
        digits
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| digits.parse::<u64>().ok())
            .flatten()
            .ok_or_else(invalid)
    };
    let (hours, rest) = match text.split_once('h') {
        Some((hours, rest)) => (number(hours)?, rest),
        None => (0, text),
    };
    let minutes = match rest {
        "" => 0,
        rest => number(rest.strip_suffix('m').ok_or_else(invalid)?)?,
    };
    hours
        .checked_mul(3600)
        .zip(minutes.checked_mul(60))
        .and_then(|(hours, minutes)| hours.checked_add(minutes))
        .filter(|secs| (1..=MAX_HOLD_SECS).contains(secs))
        .ok_or_else(invalid)
}

/// Returns the exit code of the process.
pub async fn run(args: HoldArgs) -> Result<i32> {
    let port = args.port.unwrap_or_else(config::local_client_port);
    let client = LocalClient::new(port);

    if args.list {
        print_holds(&client.view().await?.holds);
    } else if let Some(id) = args.release {
        client.release(id).await?;
        println!("Hold {id} released.");
    } else if let Some((program, arguments)) = args.command.split_first() {
        // The reason is visible on the network, and arguments can hold passwords.
        let reason = args.reason.unwrap_or_else(|| program_name(program));
        client
            .hold(&NewHold {
                reason,
                pid: Some(std::process::id()),
                ..Default::default()
            })
            .await
            .context("The command was not started")?;
        let mut command = Command::new(program);
        command.args(arguments);
        // If it cannot run, this process ends and the hold ends with it.
        return run_command(command)
            .await
            .with_context(|| format!("Could not run {}", program_name(program)));
    } else {
        let reason = args.reason.unwrap_or_else(|| match args.pid {
            Some(pid) => format!("PID {pid}"),
            None => "Timed hold".to_string(),
        });
        let id = client
            .hold(&NewHold {
                reason,
                pid: args.pid,
                ttl_secs: args.ttl_secs,
                ..Default::default()
            })
            .await?;
        println!("Hold {id} added. To end it: wakezilla hold --release {id}");
    }
    Ok(0)
}

/// The program name only. A wrong quote can put arguments or a password in it.
fn program_name(program: &OsStr) -> String {
    let text = program.to_string_lossy();
    if text.contains('=') || (text.contains(char::is_whitespace) && !Path::new(program).is_file()) {
        return "Command".into();
    }
    Path::new(program)
        .file_name()
        .unwrap_or(program)
        .to_string_lossy()
        .into_owned()
}

/// The command takes over this process, so the registered PID stays correct.
#[cfg(unix)]
async fn run_command(mut command: Command) -> std::io::Result<i32> {
    use std::os::unix::process::CommandExt;
    Err(command.exec())
}

#[cfg(windows)]
async fn run_command(mut command: Command) -> std::io::Result<i32> {
    // While these listen, Ctrl+C does not end this process. The child gets the
    // same event and decides what to do.
    let _ctrl_c = tokio::signal::windows::ctrl_c()?;
    let _ctrl_break = tokio::signal::windows::ctrl_break()?;
    let status = tokio::task::spawn_blocking(move || command.status())
        .await
        .map_err(std::io::Error::other)??;
    Ok(status.code().unwrap_or(1))
}

fn print_holds(holds: &[Hold]) {
    if holds.is_empty() {
        println!("No active holds.");
    }
    for hold in holds {
        let until = match (hold.pid, hold.remaining_secs) {
            (_, Some(secs)) => format!("{} min left", secs.div_ceil(60)),
            (Some(pid), None) => format!("until PID {pid} ends"),
            (None, None) => String::new(),
        };
        // Another user can write the reason, so keep it away from terminal codes.
        let reason = hold.reason.replace(char::is_control, " ");
        println!("{}  {until}  {reason}", hold.id);
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_duration, program_name, HoldArgs};
    use clap::Parser;
    use std::ffi::OsStr;

    #[test]
    fn a_wrongly_quoted_command_gives_no_arguments_away() {
        let name = |program: &str| program_name(OsStr::new(program));
        assert_eq!(name("/usr/bin/rsync"), "rsync");
        for quoted in [
            "mysqldump -psecret db",
            "mysqldump -p/var/secret",
            "PGPASSWORD=secret",
            "PGPASSWORD=secret pg_dump",
            "TOKEN=/run/secret",
            "sh\t-csecret",
        ] {
            assert_eq!(name(quoted), "Command", "{quoted:?}");
        }
        // A real file with a space in its path keeps its name.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("My Backup");
        std::fs::write(&file, "").unwrap();
        assert_eq!(program_name(file.as_os_str()), "My Backup");
    }

    #[test]
    fn durations_use_hours_and_minutes() {
        assert_eq!(parse_duration("90m"), Ok(90 * 60));
        assert_eq!(parse_duration("2h"), Ok(2 * 3600));
        assert_eq!(parse_duration("1h30m"), Ok(5400));
        assert_eq!(parse_duration("720h"), Ok(30 * 24 * 3600));
        for bad in [
            "",
            "0m",
            "0h0m",
            "90",
            "h",
            "m",
            "1h30",
            "30m1h",
            "1h1h",
            "+5m",
            "-5m",
            "1.5h",
            "2d",
            "720h1m",
            "43201m",
            "99999999999999999999h",
            "18446744073709551615h",
        ] {
            assert!(parse_duration(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn the_five_forms_are_exclusive() {
        let parse = |args: &[&str]| HoldArgs::try_parse_from([&["hold"], args].concat());
        let forms: [&[&str]; 5] = [
            &["--pid", "12"],
            &["--for", "2h"],
            &["--list"],
            &["--release", "3"],
            &["--", "sleep", "1"],
        ];
        for (index, form) in forms.iter().enumerate() {
            assert!(parse(form).is_ok(), "{form:?}");
            for other in &forms[index + 1..] {
                // The command goes last, because `--` takes everything after it.
                let both = [*form, *other].concat();
                assert!(parse(&both).is_err(), "{both:?}");
            }
        }
        assert!(parse(&[]).is_err());
        assert!(parse(&["sleep", "1"]).is_err());
        assert!(parse(&["--pid", "0"]).is_err());
        assert!(parse(&["--list", "--reason", "x"]).is_err());
        let args = parse(&["--reason", "backup", "--", "rsync", "--list"]).unwrap();
        assert!(!args.list);
        assert_eq!(args.command, ["rsync", "--list"]);
    }
}
