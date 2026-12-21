//! Background service installation (`launchd` on macOS, `systemd --user` on Linux,
//! Task Scheduler `schtasks` on Windows).

use std::path::Path;

use anyhow::{Context, Result};

#[cfg(target_os = "macos")]
const LAUNCHD_LABEL: &str = "app.meridianflow.runner";

#[cfg(target_os = "linux")]
const SYSTEMD_UNIT: &str = "meridian-flow.service";

#[cfg(windows)]
const SCHTASKS_NAME: &str = "MeridianFlowRunner";

pub fn render_launchd_plist(exe: &Path, server_url: &str, home: &Path) -> String {
    let exe = exe.display();
    let home_str = home.display();
    let log_out = home.join("daemon.stdout.log");
    let log_err = home.join("daemon.stderr.log");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>app.meridianflow.runner</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>daemon</string>
    <string>--server</string>
    <string>{server_url}</string>
    <string>--home</string>
    <string>{home_str}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{}</string>
  <key>StandardErrorPath</key>
  <string>{}</string>
</dict>
</plist>
"#,
        log_out.display(),
        log_err.display()
    )
}

pub fn render_systemd_unit(exe: &Path, server_url: &str, home: &Path) -> String {
    format!(
        "[Unit]\nDescription=Meridian Flow Local Runner\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart={} daemon --server {} --home {}\nRestart=always\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
        exe.display(),
        server_url,
        home.display()
    )
}

pub fn install(server_url: &str, home: &Path) -> Result<String> {
    let exe = std::env::current_exe().context("cannot locate current executable")?;
    std::fs::create_dir_all(home)?;

    #[cfg(target_os = "macos")]
    {
        let home_dir = std::env::var_os("HOME").context("HOME is not set")?;
        let agents_dir = std::path::PathBuf::from(home_dir)
            .join("Library")
            .join("LaunchAgents");
        std::fs::create_dir_all(&agents_dir)?;
        let plist_path = agents_dir.join(format!("{LAUNCHD_LABEL}.plist"));
        let plist = render_launchd_plist(&exe, server_url, home);
        crate::workspace::atomic_write(&plist_path, plist.as_bytes())?;
        let _ = std::process::Command::new("launchctl")
            .args(["unload", "-w"])
            .arg(&plist_path)
            .output();
        let status = std::process::Command::new("launchctl")
            .args(["load", "-w"])
            .arg(&plist_path)
            .status()?;
        anyhow::ensure!(status.success(), "launchctl load failed");
        Ok(format!("Installed LaunchAgent at {}", plist_path.display()))
    }

    #[cfg(target_os = "linux")]
    {
        let home_dir = std::env::var_os("HOME").context("HOME is not set")?;
        let unit_dir = std::path::PathBuf::from(home_dir)
            .join(".config")
            .join("systemd")
            .join("user");
        std::fs::create_dir_all(&unit_dir)?;
        let unit_path = unit_dir.join(SYSTEMD_UNIT);
        let unit = render_systemd_unit(&exe, server_url, home);
        crate::workspace::atomic_write(&unit_path, unit.as_bytes())?;
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
        let status = std::process::Command::new("systemctl")
            .args(["--user", "enable", "--now", SYSTEMD_UNIT])
            .status()?;
        anyhow::ensure!(status.success(), "systemctl enable failed");
        Ok(format!(
            "Installed systemd user unit at {}",
            unit_path.display()
        ))
    }

    #[cfg(windows)]
    {
        let cmd = format!(
            "\"{}\" daemon --server \"{}\" --home \"{}\"",
            exe.display(),
            server_url,
            home.display()
        );
        let status = std::process::Command::new("schtasks")
            .args([
                "/Create",
                "/F",
                "/SC",
                "ONLOGON",
                "/TN",
                SCHTASKS_NAME,
                "/TR",
                &cmd,
            ])
            .status()?;
        anyhow::ensure!(status.success(), "schtasks /Create failed");
        Ok(format!("Installed Windows Scheduled Task {SCHTASKS_NAME}"))
    }
}

pub fn uninstall() -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        let home_dir = std::env::var_os("HOME").context("HOME is not set")?;
        let plist_path = std::path::PathBuf::from(home_dir)
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{LAUNCHD_LABEL}.plist"));
        let _ = std::process::Command::new("launchctl")
            .args(["unload", "-w"])
            .arg(&plist_path)
            .output();
        if plist_path.exists() {
            std::fs::remove_file(&plist_path)?;
        }
        Ok(format!("Removed LaunchAgent {}", plist_path.display()))
    }

    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "disable", "--now", SYSTEMD_UNIT])
            .output();
        let home_dir = std::env::var_os("HOME").context("HOME is not set")?;
        let unit_path = std::path::PathBuf::from(home_dir)
            .join(".config")
            .join("systemd")
            .join("user")
            .join(SYSTEMD_UNIT);
        if unit_path.exists() {
            std::fs::remove_file(&unit_path)?;
        }
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
        Ok(format!("Removed systemd unit {}", unit_path.display()))
    }

    #[cfg(windows)]
    {
        let status = std::process::Command::new("schtasks")
            .args(["/Delete", "/F", "/TN", SCHTASKS_NAME])
            .status()?;
        anyhow::ensure!(status.success(), "schtasks /Delete failed");
        Ok(format!("Removed Windows Scheduled Task {SCHTASKS_NAME}"))
    }
}

pub fn status() -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("launchctl")
            .args(["list", LAUNCHD_LABEL])
            .output()?;
        if out.status.success() {
            Ok(format!("launchd service {LAUNCHD_LABEL} is loaded"))
        } else {
            Ok(format!("launchd service {LAUNCHD_LABEL} is not loaded"))
        }
    }

    #[cfg(target_os = "linux")]
    {
        let out = std::process::Command::new("systemctl")
            .args(["--user", "is-active", SYSTEMD_UNIT])
            .output()?;
        Ok(format!(
            "systemd user unit {SYSTEMD_UNIT}: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        ))
    }

    #[cfg(windows)]
    {
        let out = std::process::Command::new("schtasks")
            .args(["/Query", "/TN", SCHTASKS_NAME])
            .output()?;
        if out.status.success() {
            Ok(format!(
                "Windows Scheduled Task {SCHTASKS_NAME} is installed"
            ))
        } else {
            Ok(format!(
                "Windows Scheduled Task {SCHTASKS_NAME} is not installed"
            ))
        }
    }
}
