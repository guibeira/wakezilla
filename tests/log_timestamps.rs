use std::process::Command;

const TIMESTAMP_FORMAT_ENV: &str = "WAKEZILLA__LOG__TIMESTAMP_FORMAT";

fn wakezilla() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wakezilla"));
    // An invalid MAC produces startup logs without sending a packet.
    command
        .args(["--no-update-check", "send", "invalid"])
        .env("NO_COLOR", "1")
        .env("RUST_LOG", "info")
        .env_remove(TIMESTAMP_FORMAT_ENV);
    command
}

fn startup_log(command: &mut Command) -> String {
    let output = command.output().expect("start wakezilla");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 logs");
    stderr
        .lines()
        .find(|line| line.contains("Processing WOL send command"))
        .unwrap_or_else(|| panic!("missing startup log in:\n{stderr}"))
        .to_owned()
}

#[cfg(unix)]
#[test]
fn default_timestamp_uses_the_configured_timezone() {
    for (zone, expected_offset) in [("Etc/UTC", 0), ("Asia/Kathmandu", 5 * 3600 + 45 * 60)] {
        let log = startup_log(wakezilla().env("TZ", zone));
        let timestamp = log.split_whitespace().next().expect("timestamp prefix");
        let timestamp =
            chrono::DateTime::parse_from_rfc3339(timestamp).expect("RFC 3339 timestamp");
        assert_eq!(
            timestamp.offset().local_minus_utc(),
            expected_offset,
            "{log}"
        );
    }
}

#[test]
fn timestamp_can_use_a_custom_pattern() {
    let pattern = "%d/%m/%Y %H:%M:%S%.3f %:z";
    let log = startup_log(wakezilla().env(TIMESTAMP_FORMAT_ENV, pattern));
    let (timestamp, _) = log.split_once(" INFO ").expect("info log");
    assert!(
        chrono::DateTime::parse_from_str(timestamp.trim_end(), pattern).is_ok(),
        "missing custom timestamp in: {log}"
    );
}

#[test]
fn invalid_timestamp_patterns_are_reported_before_logging() {
    for pattern in ["%Q", "%#z"] {
        let output = wakezilla()
            .env(TIMESTAMP_FORMAT_ENV, pattern)
            .output()
            .expect("start wakezilla");
        let stderr = String::from_utf8(output.stderr).expect("UTF-8 logs");
        assert!(!output.status.success());
        assert!(
            stderr.contains("WAKEZILLA__LOG__TIMESTAMP_FORMAT must be a valid strftime format"),
            "missing configuration error for {pattern}: {stderr}"
        );
    }
}
