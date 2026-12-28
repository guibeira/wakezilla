//! Block locks of systemd ("inhibitors").

use std::path::Path;
use std::process::Command;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

pub fn supported() -> bool {
    cfg!(target_os = "linux") && Path::new("/run/systemd/system").is_dir()
}

/// Locks that make systemd refuse a suspend or a power-off. This call blocks.
pub fn active() -> Result<Vec<String>> {
    let output = Command::new("busctl")
        .args([
            "--json=short",
            "--timeout=2",
            "call",
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "ListInhibitors",
        ])
        .output()
        .context("could not run busctl")?;
    ensure!(
        output.status.success(),
        "busctl failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    parse(&output.stdout)
}

fn parse(reply: &[u8]) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Reply {
        data: (Vec<Lock>,),
    }
    /// What, who, why, mode, user and PID.
    type Lock = (String, String, String, String, u32, u32);

    let reply: Reply = serde_json::from_slice(reply).context("unexpected reply from busctl")?;
    Ok(reply
        .data
        .0
        .into_iter()
        .filter(|(what, _, _, mode, ..): &Lock| {
            matches!(mode.as_str(), "block" | "block-weak")
                && what.split(':').any(|w| matches!(w, "sleep" | "shutdown"))
        })
        .map(|(_, who, why, ..)| format!("{who} ({why})"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_block_and_block_weak_count_delay_and_idle_do_not() {
        let reply = br#"{"type":"a(ssssuu)","data":[[
            ["sleep","NetworkManager","turn off networks","delay",0,1741],
            ["idle","Player","Playing","block",1000,20],
            ["handle-lid-switch","gsd-power","External monitor","block",1000,2914],
            ["shutdown:sleep","dnf","Upgrade in progress","block",0,31],
            ["idle:sleep","Backup","Copying","block-weak",1000,32],
            ["shutdown","Updates","Installing","block",0,33]
        ]]}"#;
        assert_eq!(
            parse(reply).unwrap(),
            [
                "dnf (Upgrade in progress)",
                "Backup (Copying)",
                "Updates (Installing)",
            ]
        );
        assert!(parse(br#"{"type":"a(ssssuu)","data":[[]]}"#)
            .unwrap()
            .is_empty());
        assert!(parse(b"").is_err());
    }
}
