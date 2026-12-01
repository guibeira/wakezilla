use anyhow::{Context, Result};
use jiff::{civil::Date, tz::TimeZone, Timestamp};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::sync::LazyLock;
use wakezilla::service::Mode;

pub const DISPLAY_LIMIT: usize = 500;
static ANSI: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*m").expect("valid ANSI color pattern"));

#[derive(Default)]
pub struct Filter {
    pub text: String,
    pub start: Option<Date>,
    pub end: Option<Date>,
}

pub struct Entry {
    pub date: Option<Date>,
    pub time: String,
    pub level: String,
    pub message: String,
}

#[derive(Default)]
pub struct Matches {
    pub newest: VecDeque<Entry>,
    pub total: usize,
}

impl Filter {
    fn scan(
        &self,
        input: impl BufRead,
        limit: usize,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Matches> {
        let mut result = Matches::default();
        let zone = TimeZone::system();
        let mut date = None;
        let query = self.text.trim().to_lowercase();
        for line in input.lines() {
            if cancelled() {
                break;
            }
            let line = line?;
            let line = ANSI.replace_all(&line, "");
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (stamp, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let (time, rest) = match stamp.parse::<Timestamp>() {
                Ok(stamp) => {
                    let local = stamp.to_zoned_datetime(zone.clone());
                    date = Some(local.date());
                    (local.strftime("%H:%M:%S").to_string(), rest.trim_start())
                }
                Err(_) => (String::new(), line),
            };
            if self
                .start
                .is_some_and(|start| !date.is_some_and(|v| v >= start))
                || self.end.is_some_and(|end| !date.is_some_and(|v| v <= end))
                || (!query.is_empty() && !line.to_lowercase().contains(&query))
            {
                continue;
            }
            let (first, body) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let (level, message) = match first {
                "INFO" | "WARN" | "ERROR" | "DEBUG" | "TRACE" => (first, body.trim_start()),
                _ => ("", rest),
            };
            result.total += 1;
            if result.newest.len() == limit {
                result.newest.pop_back();
            }
            result.newest.push_front(Entry {
                date,
                time,
                level: level.into(),
                message: message.into(),
            });
        }
        Ok(result)
    }
}

pub const RECENT: usize = 5;

pub fn read(filter: Filter, limit: usize, cancelled: impl Fn() -> bool) -> Result<Matches> {
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(target_os = "windows")]
        let path = wakezilla::service::service_log_path(Mode::Client);
        #[cfg(target_os = "macos")]
        let path = std::path::PathBuf::from(wakezilla::service::macos_stderr_log(Mode::Client));
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Matches::default()),
            Err(e) => return Err(e).with_context(|| format!("Could not read {}", path.display())),
        };
        if limit == RECENT {
            let tail = wakezilla::service::read_log_tail(file, RECENT as u32)?;
            // The first chunk may begin in the middle of a UTF-8 character.
            return filter.scan(String::from_utf8_lossy(&tail).as_bytes(), limit, &cancelled);
        }
        filter.scan(BufReader::new(file), limit, &cancelled)
    }
    #[cfg(target_os = "linux")]
    {
        use std::process::{Command, Stdio};
        let mut command = Command::new("journalctl");
        command.args([
            "--quiet",
            "--no-pager",
            "-o",
            "cat",
            "-u",
            Mode::Client.service_name(),
        ]);
        if limit == RECENT {
            command.args(["-n", &RECENT.to_string()]);
        }
        let mut child = command
            .stdout(Stdio::piped())
            .spawn()
            .context("Could not open the system journal")?;
        let output = child
            .stdout
            .take()
            .context("Could not read journal output")?;
        let result = filter.scan(BufReader::new(output), limit, &cancelled);
        if cancelled() || result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        if !status.success() && !cancelled() {
            anyhow::bail!("Could not read the system journal ({status})");
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_combines_local_dates_and_text_before_limiting_the_history() {
        let ts = "2026-12-01T12:00:00Z";
        let day = ts
            .parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(TimeZone::system())
            .date();
        let input = format!("2026-11-25T12:00:00Z INFO restart old\n{ts} \x1b[32mINFO\x1b[0m restart one\n{ts} WARN unrelated\n{ts} INFO RESTART two\n");
        let filter = Filter {
            text: "Restart".into(),
            start: Some(day),
            end: Some(day),
        };
        let result = filter.scan(input.as_bytes(), 1, &|| false).unwrap();
        assert_eq!(result.total, 2);
        assert_eq!(result.newest[0].message, "RESTART two");
        assert_eq!(result.newest[0].level, "INFO");
    }
}
