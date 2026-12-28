#[cfg(all(
    feature = "desktop-tray",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
mod desktop;

#[cfg(all(
    feature = "desktop-tray",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
pub use desktop::run;

#[cfg(feature = "client-window")]
pub use desktop::{control_client, ServiceControl};

/// Keep-awake state and actions for the tray and the client window.
#[cfg(any(test, feature = "desktop-tray"))]
pub mod keep_awake {
    use crate::config;
    use crate::local_client::{LocalClient, NotFound};
    use anyhow::Result;
    use wakezilla_common::{AwakeState, HoldSource, KeepAwakeView, NewHold};

    #[derive(Debug, PartialEq, Eq)]
    pub struct KeepAwakeMenu {
        pub state: String,
        /// The client service answers: "Keep on for" and the settings page work.
        pub available: bool,
        pub can_stop: bool,
    }

    pub fn menu(view: Option<&KeepAwakeView>) -> KeepAwakeMenu {
        let Some(view) = view else {
            return KeepAwakeMenu {
                state: "Keep awake: not available".into(),
                available: false,
                can_stop: false,
            };
        };
        let state = match view.state {
            AwakeState::Idle => "Nothing keeps this PC on".into(),
            AwakeState::Grace => match view.grace_remaining_secs {
                Some(secs) => format!("Work ended, on for {} more min", secs.div_ceil(60)),
                None => "Work ended, still on".into(),
            },
            AwakeState::Busy => busy_text(view),
        };
        KeepAwakeMenu {
            state,
            available: true,
            can_stop: view.holds.iter().any(|h| h.source == HoldSource::KeepOn),
        }
    }

    fn busy_text(view: &KeepAwakeView) -> String {
        let rules = view.rules.process.iter().zip(&view.rule_status);
        let locks = view
            .rules
            .respect_system_locks
            .then_some(&view.system_locks);
        let mut names: Vec<&str> = rules
            .filter(|(_, status)| status.active)
            .map(|(rule, _)| rule.name.as_str())
            .chain(view.holds.iter().map(|hold| hold.reason.as_str()))
            .chain(locks.into_iter().flatten().map(String::as_str))
            .collect();
        if names.is_empty() {
            names = view.reasons.iter().map(String::as_str).collect();
        }
        let Some((first, rest)) = names.split_first() else {
            return "Awake".into();
        };
        // A menu line grows with its text, and a reason can be long.
        let mut first: String = first.chars().filter(|c| !c.is_control()).collect();
        if let Some((end, _)) = first.char_indices().nth(40) {
            first.truncate(end);
            first.push('…');
        }
        match rest.len() {
            0 => format!("Awake: {first}"),
            more => format!("Awake: {first} and {more} more"),
        }
    }

    /// Runs one call to the client service. It blocks, so never use it on a UI thread.
    pub fn call<T, F>(action: impl FnOnce(LocalClient) -> F) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>>,
    {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(action(LocalClient::new(config::local_client_port())))
    }

    pub async fn keep_on(client: &LocalClient, hours: u64) -> Result<()> {
        client
            .hold(&NewHold {
                reason: format!("Keep on for {hours} h"),
                source: HoldSource::KeepOn,
                ttl_secs: Some(hours * 3600),
                ..Default::default()
            })
            .await?;
        Ok(())
    }

    /// Ends the "Keep on for" holds only, never a `wakezilla hold`.
    pub async fn stop_keep_on(client: &LocalClient) -> Result<()> {
        let holds = client.view().await?.holds;
        let mut failure = Ok(());
        for hold in holds.iter().filter(|h| h.source == HoldSource::KeepOn) {
            match client.release(hold.id).await {
                // It ended or was removed after the list was read.
                Err(error) if !error.is::<NotFound>() => failure = failure.and(Err(error)),
                _ => {}
            }
        }
        failure
    }

    #[cfg(test)]
    mod tests {
        use super::{keep_on, menu, stop_keep_on, KeepAwakeMenu};
        use crate::local_client::{fake, LocalClient};
        use axum::http::StatusCode;
        use wakezilla_common::{
            AwakeState, Hold, HoldSource, KeepAwakeRules, KeepAwakeView, ProcessRule, RuleStatus,
        };

        fn hold(id: u64, source: HoldSource, reason: &str) -> Hold {
            Hold {
                id,
                reason: reason.into(),
                source,
                pid: None,
                remaining_secs: Some(60),
            }
        }

        fn busy() -> KeepAwakeView {
            let rule = |name: &str| ProcessRule {
                name: name.into(),
                ..Default::default()
            };
            let status = |active| RuleStatus {
                running: true,
                active,
                io_kbps: None,
            };
            KeepAwakeView {
                state: AwakeState::Busy,
                rules: KeepAwakeRules {
                    process: vec![rule("idle-one"), rule("qbittorrent")],
                    ..Default::default()
                },
                rule_status: vec![status(false), status(true)],
                holds: vec![hold(1, HoldSource::Cli, "rsync")],
                system_locks: vec!["GNOME: copying files".into()],
                reasons: vec!["process qbittorrent I/O 504 KB/s".into()],
                ..Default::default()
            }
        }

        #[test]
        fn everything_is_disabled_while_the_service_does_not_answer() {
            assert_eq!(
                menu(None),
                KeepAwakeMenu {
                    state: "Keep awake: not available".into(),
                    available: false,
                    can_stop: false,
                }
            );
        }

        #[test]
        fn names_what_keeps_the_machine_on() {
            let shown = menu(Some(&busy()));
            assert_eq!(shown.state, "Awake: qbittorrent and 2 more");
            assert!(shown.available);
            assert!(!shown.can_stop, "a `wakezilla hold` cannot be stopped");

            let mut view = busy();
            view.holds.push(hold(2, HoldSource::KeepOn, "Keep on"));
            assert!(menu(Some(&view)).can_stop);

            view.rules.respect_system_locks = false;
            view.rule_status.clear();
            view.holds.truncate(1);
            assert_eq!(menu(Some(&view)).state, "Awake: rsync");
        }

        #[test]
        fn states_without_names_still_say_something() {
            let view = |state, grace_remaining_secs, reasons: &[&str]| KeepAwakeView {
                state,
                grace_remaining_secs,
                reasons: reasons.iter().map(|reason| reason.to_string()).collect(),
                ..Default::default()
            };
            let text = |view| menu(Some(&view)).state;

            assert_eq!(
                text(view(AwakeState::Idle, None, &[])),
                "Nothing keeps this PC on"
            );
            assert_eq!(
                text(view(AwakeState::Grace, Some(181), &[])),
                "Work ended, on for 4 more min"
            );
            assert_eq!(
                text(view(
                    AwakeState::Busy,
                    None,
                    &["keep-awake.toml has an error"]
                )),
                "Awake: keep-awake.toml has an error"
            );
            assert_eq!(text(view(AwakeState::Busy, None, &[])), "Awake");
            let long = "x".repeat(200);
            let shown = text(view(AwakeState::Busy, None, &[&long]));
            assert!(shown.chars().count() < 60, "{shown}");
        }

        #[tokio::test]
        async fn keep_on_adds_a_timed_hold() {
            let fake = fake::Fake::default();
            let client = LocalClient::new(fake::start(fake.clone()).await);

            keep_on(&client, 2).await.unwrap();

            let added = fake.added.lock().unwrap();
            assert_eq!(added[0].source, HoldSource::KeepOn);
            assert_eq!((added[0].ttl_secs, added[0].pid), (Some(7200), None));
        }

        #[tokio::test]
        async fn stop_tries_every_hold_and_accepts_those_already_gone() {
            let fake = fake::Fake::default();
            fake.holds
                .lock()
                .unwrap()
                .extend([1, 2, 3].map(|id| hold(id, HoldSource::KeepOn, "Keep on")));
            let client = LocalClient::new(fake::start(fake.clone()).await);
            let left = || -> Vec<u64> { fake.holds.lock().unwrap().iter().map(|h| h.id).collect() };

            fake.refused
                .lock()
                .unwrap()
                .insert(1, StatusCode::NOT_FOUND);
            stop_keep_on(&client).await.unwrap();
            assert_eq!(left(), [1]);

            fake.holds
                .lock()
                .unwrap()
                .push(hold(4, HoldSource::KeepOn, "Keep on"));
            fake.refused
                .lock()
                .unwrap()
                .insert(1, StatusCode::INTERNAL_SERVER_ERROR);
            assert!(stop_keep_on(&client).await.is_err());
            assert_eq!(left(), [1]);
        }

        #[tokio::test]
        async fn stop_ends_only_keep_on_holds() {
            let fake = fake::Fake::default();
            fake.holds.lock().unwrap().extend([
                hold(1, HoldSource::KeepOn, "Keep on"),
                hold(2, HoldSource::Cli, "rsync"),
                hold(3, HoldSource::KeepOn, "Keep on"),
            ]);
            let client = LocalClient::new(fake::start(fake.clone()).await);

            stop_keep_on(&client).await.unwrap();

            let left: Vec<u64> = fake.holds.lock().unwrap().iter().map(|h| h.id).collect();
            assert_eq!(left, [2]);
        }
    }
}

#[cfg(feature = "client-window")]
pub enum ClientSettings {
    Current(crate::config::ClientDetails),
    LastKnown(crate::config::ClientDetails),
}

#[cfg(feature = "client-window")]
impl ClientSettings {
    pub fn details(&self) -> &crate::config::ClientDetails {
        match self {
            Self::Current(details) | Self::LastKnown(details) => details,
        }
    }
}

#[cfg(feature = "client-window")]
fn read_published_settings(
    file: std::fs::File,
    config_modified: std::io::Result<std::time::SystemTime>,
) -> Option<ClientSettings> {
    match config_modified {
        Ok(time) if file.metadata().ok()?.modified().ok()? >= time => serde_json::from_reader(file)
            .ok()
            .map(ClientSettings::Current),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => serde_json::from_reader(file)
            .ok()
            .map(ClientSettings::LastKnown),
        _ => None,
    }
}

#[cfg(feature = "client-window")]
pub fn client_settings() -> Option<ClientSettings> {
    use crate::config::{self, ClientDetails, Config};
    let path = config::config_path();
    if let Ok(file) = std::fs::File::open(config::data_path(config::CLIENT_DETAILS_FILE)) {
        let config_modified = std::fs::metadata(&path).and_then(|m| m.modified());
        if let Some(settings) = read_published_settings(file, config_modified) {
            return Some(settings);
        }
    }
    // For older installs use a readable config, or let the user request elevation.
    // The optional config loader alone would return defaults for a missing file.
    std::fs::File::open(&path).ok()?;
    Config::load_from(&path)
        .ok()
        .map(|cfg| ClientDetails::from_config(&cfg))
        .map(ClientSettings::Current)
}

#[cfg(all(test, feature = "client-window"))]
mod settings_tests {
    use super::{read_published_settings, ClientSettings};
    use std::{fs::File, io::ErrorKind, time::Duration};

    #[test]
    fn published_settings_distinguish_unverified_from_current_and_stale() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client-details.json");
        std::fs::write(&path, r#"{"port":3001,"key_configured":true}"#).unwrap();
        let read = |mtime| read_published_settings(File::open(&path).unwrap(), mtime);
        let published = std::fs::metadata(&path).unwrap().modified().unwrap();

        let Some(ClientSettings::LastKnown(details)) =
            read(Err(ErrorKind::PermissionDenied.into()))
        else {
            panic!("protected metadata should leave published settings available as last known");
        };
        assert_eq!(details.port, 3001);
        assert!(matches!(
            read(Ok(published)),
            Some(ClientSettings::Current(_))
        ));
        assert!(read(Ok(published + Duration::from_secs(1))).is_none());
        assert!(read(Err(ErrorKind::NotFound.into())).is_none());
    }
}

#[cfg(not(all(
    feature = "desktop-tray",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
)))]
pub fn run() -> anyhow::Result<()> {
    use anyhow::{bail, Context};
    use std::process::Command;

    let exe = std::env::current_exe().context("failed to resolve wakezilla executable")?;
    if let Some(tray_exe) = sibling_exe(&exe, "wakezilla-tray") {
        let status = Command::new(&tray_exe)
            .status()
            .with_context(|| format!("failed to start {}", tray_exe.display()))?;

        if status.success() {
            return Ok(());
        }

        bail!("{} exited with {status}", tray_exe.display());
    }

    anyhow::bail!(
        "desktop tray support is not enabled in this build, and no `wakezilla-tray` helper was found next to {}. Rebuild Wakezilla with `--features desktop-tray` on Linux, macOS, or Windows, or install the matching `wakezilla-tray` binary.",
        exe.display()
    )
}

#[cfg(not(all(
    feature = "desktop-tray",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
)))]
fn sibling_exe(exe: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    #[cfg(target_os = "windows")]
    let file_name = format!("{name}.exe");
    #[cfg(not(target_os = "windows"))]
    let file_name = name;

    let candidate = exe.parent()?.join(file_name);
    candidate.is_file().then_some(candidate)
}

#[cfg(all(
    test,
    not(all(
        feature = "desktop-tray",
        any(target_os = "macos", target_os = "windows", target_os = "linux")
    ))
))]
mod tests {
    use super::sibling_exe;

    #[test]
    fn fallback_finds_sibling_tray_helper() {
        let temp = tempfile::tempdir().expect("tempdir");
        let exe = temp.path().join("wakezilla");
        let tray_name = if cfg!(target_os = "windows") {
            "wakezilla-tray.exe"
        } else {
            "wakezilla-tray"
        };
        let tray = temp.path().join(tray_name);
        std::fs::write(&tray, b"").expect("write tray helper");

        assert_eq!(sibling_exe(&exe, "wakezilla-tray"), Some(tray));
    }

    #[test]
    fn fallback_ignores_missing_sibling_tray_helper() {
        let temp = tempfile::tempdir().expect("tempdir");
        let exe = temp.path().join("wakezilla");

        assert_eq!(sibling_exe(&exe, "wakezilla-tray"), None);
    }
}
