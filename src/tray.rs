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
