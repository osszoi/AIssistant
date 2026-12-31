use anyhow::{anyhow, Context, Result};
use rusqlite::Connection;
use std::io::Write;
use std::process::{Command, Stdio};

use crate::db;

const TAG: &str = "# aissistant (managed)";

pub fn cron_expr(cadence: &str) -> Option<&'static str> {
    match cadence {
        "15m" => Some("*/15 * * * *"),
        "1h" => Some("0 * * * *"),
        "6h" => Some("0 */6 * * *"),
        "1d" => Some("0 9 * * *"),
        _ => None, // "manual" or unknown → no cron
    }
}

pub fn human(cadence: &str) -> &'static str {
    match cadence {
        "15m" => "every 15 minutes",
        "1h" => "hourly",
        "6h" => "every 6 hours",
        "1d" => "daily at 9am",
        _ => "manual",
    }
}

// rewrite the user's crontab to match the configured schedule
pub fn apply(conn: &Connection) -> Result<String> {
    let cadence = db::get_config(conn, "schedule")?.unwrap_or_else(|| "manual".into());
    // inside an AppImage current_exe() is the ephemeral /tmp mount that dies on exit,
    // so use the stable $APPIMAGE path the runtime exports when we have it
    let exe = match std::env::var("APPIMAGE") {
        Ok(p) if !p.is_empty() => p,
        _ => std::env::current_exe()
            .context("finding aiss binary path")?
            .to_string_lossy()
            .to_string(),
    };

    let existing = read_crontab().unwrap_or_default();
    let mut kept: Vec<String> = existing
        .lines()
        .filter(|l| !l.contains(TAG) && !l.trim().is_empty())
        .map(str::to_string)
        .collect();

    let msg = match cron_expr(&cadence) {
        None => format!("Schedule set to manual — removed any cron entry. Run `aiss sync` yourself."),
        Some(expr) => {
            kept.push(format!("{expr} {exe} sync >/dev/null 2>&1 {TAG}"));
            format!("Installed cron: {} ({}).", human(&cadence), expr)
        }
    };

    write_crontab(&kept.join("\n"))?;
    Ok(msg)
}

pub fn status() -> Result<String> {
    let existing = read_crontab().unwrap_or_default();
    let line = existing.lines().find(|l| l.contains(TAG));
    Ok(match line {
        Some(l) => format!("Active cron entry:\n  {}", l.trim()),
        None => "No managed cron entry installed (manual mode).".into(),
    })
}

fn read_crontab() -> Result<String> {
    let out = Command::new("crontab").arg("-l").output()?;
    // crontab -l exits non-zero when there's no crontab yet; treat as empty
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn write_crontab(content: &str) -> Result<()> {
    let mut child = Command::new("crontab")
        .arg("-")
        .stdin(Stdio::piped())
        .spawn()
        .context("spawning crontab (is cron installed?)")?;
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("failed to open crontab stdin"))?;
        let body = if content.is_empty() {
            String::new()
        } else {
            format!("{content}\n")
        };
        stdin.write_all(body.as_bytes())?;
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(anyhow!("crontab write failed"));
    }
    Ok(())
}
