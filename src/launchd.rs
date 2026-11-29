use std::{path::PathBuf, process::Command};

use anyhow::{Context, Result, anyhow};

const LABEL: &str = "com.local.logictl";

pub fn plist_path() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow!("Could not determine home directory"))?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LABEL}.plist")))
}

fn current_uid() -> Result<String> {
    let out = Command::new("id")
        .arg("-u")
        .output()
        .context("failed to query current uid")?;
    if !out.status.success() {
        return Err(anyhow!("`id -u` exited with status {}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Installs a macOS LaunchAgent into the user's `gui/<uid>` domain.
///
/// - When `watch` is `true` (default): runs `logictl watch` as a tiny background
///   IOKit USB hotplug listener (0% CPU idle) that automatically re-applies your
///   config at login and whenever a KVM / USB switch reconnects Logitech gear.
/// - When `watch` is `false`: runs `logictl apply` once at login and exits.
pub fn install_agent(
    binary_path: Option<PathBuf>,
    watch: bool,
    debounce_ms: u64,
) -> Result<(PathBuf, PathBuf)> {
    let bin = match binary_path {
        Some(p) => p,
        None => std::env::current_exe().context("could not resolve current logictl path")?,
    };
    let bin_str = bin
        .to_str()
        .ok_or_else(|| anyhow!("binary path is not valid UTF-8"))?;

    let plist = plist_path()?;
    if let Some(parent) = plist.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let log_dir = dirs::home_dir()
        .ok_or_else(|| anyhow!("Could not determine home directory"))?
        .join("Library")
        .join("Logs");
    std::fs::create_dir_all(&log_dir)?;
    let log_file = log_dir.join("logictl.log");

    let (args_xml, extra_xml) = if watch {
        (
            format!(
                "        <string>{bin_str}</string>\n        <string>watch</string>\n        <string>--debounce-ms</string>\n        <string>{debounce_ms}</string>"
            ),
            "    <key>KeepAlive</key>\n    <true/>\n    <key>ProcessType</key>\n    <string>Background</string>\n",
        )
    } else {
        (
            format!("        <string>{bin_str}</string>\n        <string>apply</string>"),
            "",
        )
    };

    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
{args_xml}
    </array>
    <key>RunAtLoad</key>
    <true/>
{extra_xml}    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#,
        log = log_file.display()
    );

    std::fs::write(&plist, content)
        .with_context(|| format!("failed to write LaunchAgent plist to {}", plist.display()))?;

    let domain = format!("gui/{}", current_uid()?);
    let service = format!("{domain}/{LABEL}");

    // Bootout any previous instance and wait briefly for launchd teardown before bootstrapping.
    let booted_out = Command::new("launchctl")
        .args(["bootout", &service])
        .status()
        .is_ok_and(|s| s.success());
    if booted_out {
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    let _ = Command::new("launchctl")
        .args(["enable", &service])
        .status();
    let status = Command::new("launchctl")
        .args(["bootstrap", &domain])
        .arg(&plist)
        .status()
        .context("failed to run launchctl bootstrap")?;
    if !status.success() {
        return Err(anyhow!(
            "launchctl bootstrap exited with status {} (plist written at {})",
            status,
            plist.display()
        ));
    }

    Ok((plist, log_file))
}

pub fn uninstall_agent() -> Result<PathBuf> {
    let plist = plist_path()?;
    if let Ok(uid) = current_uid() {
        let service = format!("gui/{uid}/{LABEL}");
        let _ = Command::new("launchctl")
            .args(["bootout", &service])
            .status();
    }
    if plist.exists() {
        std::fs::remove_file(&plist)
            .with_context(|| format!("failed to remove {}", plist.display()))?;
    }
    Ok(plist)
}
