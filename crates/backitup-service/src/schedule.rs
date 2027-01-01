//! Windows Task Scheduler integration for a daily unattended backup.

use crate::error::{Result, ServiceError};
use std::path::Path;
use std::process::Command;

pub const TASK_NAME: &str = "BackItUp Daily Backup";
/// Version 0.1.0 used this name, which the old BackItUp app also uses.
#[cfg(windows)]
const EARLIER_TASK_NAME: &str = "BackItUp";

/// The first plan keeps the name the only task always had.
pub fn task_name(plan: i64) -> String {
    if plan == crate::FIRST_PLAN {
        TASK_NAME.to_string()
    } else {
        format!("{TASK_NAME} {plan}")
    }
}

fn format_time(minutes: u16) -> Result<String> {
    if minutes >= 24 * 60 {
        return Err(ServiceError::InvalidInput(
            "time must be between 00:00 and 23:59".into(),
        ));
    }
    Ok(format!("{:02}:{:02}", minutes / 60, minutes % 60))
}

/// Build the argument vector for `schtasks.exe`. Kept pure so it can be unit
/// tested without touching the real Task Scheduler.
fn create_args(executable: &Path, time_minutes: u16, plan: i64) -> Result<Vec<String>> {
    let time = format_time(time_minutes)?;
    let exe = executable.to_string_lossy();
    if exe.trim().is_empty() {
        return Err(ServiceError::InvalidInput(
            "executable path for the scheduled task is empty".into(),
        ));
    }
    let mut command = format!("\"{exe}\" --auto-backup");
    if plan != crate::FIRST_PLAN {
        command.push_str(&format!(" --plan {plan}"));
    }
    Ok(vec![
        "/Create".into(),
        "/TN".into(),
        task_name(plan),
        "/TR".into(),
        command,
        "/SC".into(),
        "DAILY".into(),
        "/ST".into(),
        time,
        "/F".into(),
    ])
}

/// `schtasks` without a console window of its own.
#[cfg(windows)]
fn schtasks() -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new("schtasks.exe");
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// Remove the task version 0.1.0 made. The old app's task has the same name
/// but runs different arguments, and is left alone.
#[cfg(windows)]
fn remove_earlier_task() {
    let ours = schtasks()
        .args(["/Query", "/TN", EARLIER_TASK_NAME, "/XML"])
        .output()
        .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("--auto-backup"));
    if ours {
        let _ = schtasks()
            .args(["/Delete", "/TN", EARLIER_TASK_NAME, "/F"])
            .output();
    }
}

/// `schtasks` cannot ask for these: run a missed backup once the computer is
/// back, and don't skip or stop one because it is on battery. A run the user
/// opened stays in the tray, so the next one must be allowed to start beside it
/// (it hands over and leaves), and Windows must not end it after three days.
fn settings_script(task: &str, times: &[u16]) -> Result<String> {
    // With no times given, the task keeps the ones it has.
    let mut triggers = Vec::new();
    for time in times {
        let time = format_time(*time)?;
        triggers.push(format!("(New-ScheduledTaskTrigger -Daily -At '{time}')"));
    }
    let triggers = if triggers.is_empty() {
        String::new()
    } else {
        format!(" -Trigger @({})", triggers.join(", "))
    };
    Ok(format!(
        "$ErrorActionPreference = 'Stop'; \
         $s = New-ScheduledTaskSettingsSet -StartWhenAvailable \
         -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries \
         -MultipleInstances Parallel -ExecutionTimeLimit ([TimeSpan]::Zero); \
         Set-ScheduledTask -TaskName '{task}' -Settings $s{triggers} | Out-Null"
    ))
}

#[cfg(windows)]
fn set_task_settings(task: &str, times: &[u16]) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(settings_script(task, times)?)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| ServiceError::Scheduler(format!("could not run PowerShell: {err}")))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(ServiceError::Scheduler(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ))
    }
}

/// Whether a task's definition is one of ours that still has the old settings.
fn needs_settings(xml: &str) -> bool {
    xml.contains("--auto-backup") && !xml.contains("<StartWhenAvailable>true<")
}

/// Bring a task made by an earlier version up to date, keeping its time and
/// program. Does nothing when there is no task.
#[cfg(windows)]
pub fn repair_schedule(plan: i64) -> Result<()> {
    let task = task_name(plan);
    let found = schtasks()
        .args(["/Query", "/TN", &task, "/XML"])
        .output()
        .map_err(|err| ServiceError::Scheduler(format!("could not run schtasks: {err}")))?;
    if found.status.success() && needs_settings(&String::from_utf8_lossy(&found.stdout)) {
        set_task_settings(&task, &[])?;
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn repair_schedule(_plan: i64) -> Result<()> {
    Ok(())
}

/// Create, update or remove the Windows task that runs a plan each day.
#[cfg(windows)]
pub fn apply_schedule(
    enabled: bool,
    times: &[u16],
    executable: &Path,
    plan: i64,
) -> Result<String> {
    let task = task_name(plan);
    let Some(first) = times.first().copied() else {
        return Err(ServiceError::InvalidInput("choose a time".into()));
    };
    // Asked by exit code first: what schtasks says about a missing task
    // depends on the language of Windows.
    if !enabled {
        let query = schtasks().args(["/Query", "/TN", &task]).output();
        if query.is_ok_and(|output| !output.status.success()) {
            remove_earlier_task();
            return Ok("Daily backup schedule was already disabled.".into());
        }
    }
    let existed = schtasks()
        .args(["/Query", "/TN", &task])
        .output()
        .is_ok_and(|output| output.status.success());
    let mut command = schtasks();
    if enabled {
        command.args(create_args(executable, first, plan)?);
    } else {
        command.args(["/Delete", "/TN", &task, "/F"]);
    }
    let output = command
        .output()
        .map_err(|err| ServiceError::Scheduler(format!("could not run schtasks: {err}")))?;
    if output.status.success() {
        if enabled {
            if let Err(err) = set_task_settings(&task, times) {
                // A half-made task would run once a day and miss the rest.
                if !existed {
                    let _ = schtasks().args(["/Delete", "/TN", &task, "/F"]).output();
                }
                return Err(err);
            }
        }
        remove_earlier_task();
        return Ok(if enabled {
            let mut shown = Vec::new();
            for time in times {
                shown.push(format_time(*time)?);
            }
            format!(
                "Daily backup scheduled for {} (Windows task \"{task}\").",
                shown.join(", ")
            )
        } else {
            "Daily backup schedule removed.".into()
        });
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Err(ServiceError::Scheduler(if stderr.is_empty() {
        stdout
    } else {
        stderr
    }))
}

#[cfg(not(windows))]
pub fn apply_schedule(
    _enabled: bool,
    _times: &[u16],
    _executable: &Path,
    _plan: i64,
) -> Result<String> {
    Err(ServiceError::Scheduler(
        "automatic scheduling is currently implemented with Windows Task Scheduler only".into(),
    ))
}

#[cfg(windows)]
pub fn schedule_query(plan: i64) -> Result<String> {
    let output = schtasks()
        .args(["/Query", "/TN", &task_name(plan), "/FO", "LIST", "/V"])
        .output()
        .map_err(|err| ServiceError::Scheduler(format!("could not run schtasks: {err}")))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        Ok("No BackItUp scheduled task is registered.".into())
    }
}

#[cfg(not(windows))]
pub fn schedule_query(_plan: i64) -> Result<String> {
    Ok("Scheduling is only available on Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_outdated_tasks_need_new_settings() {
        let ours = "<Arguments>--auto-backup</Arguments>";
        assert!(needs_settings(ours));
        assert!(!needs_settings(&format!(
            "<StartWhenAvailable>true</StartWhenAvailable>{ours}"
        )));
        assert!(!needs_settings("<Arguments>--startzip 1</Arguments>"));
        let script = settings_script("A b", &[]).unwrap();
        assert!(script.contains("-TaskName 'A b'"));
        assert!(!script.contains("-Trigger"), "a repair keeps the times");
        let script = settings_script("A b", &[60, 1230]).unwrap();
        assert!(script.contains("-At '01:00'") && script.contains("-At '20:30'"));
    }

    #[test]
    fn create_args_quote_the_executable_and_format_time() {
        let args = create_args(
            Path::new("C:\\Program Files\\BackItUp\\backitup.exe"),
            23 * 60 + 59,
            crate::FIRST_PLAN,
        )
        .unwrap();
        assert_eq!(args[0], "/Create");
        assert_eq!(args[2], TASK_NAME);
        assert_eq!(
            args[4],
            "\"C:\\Program Files\\BackItUp\\backitup.exe\" --auto-backup"
        );
        assert_eq!(args[6], "DAILY");
        assert_eq!(args[8], "23:59");
        assert_eq!(args.last().map(String::as_str), Some("/F"));
        assert_eq!(create_args(Path::new("x.exe"), 0, 1).unwrap()[8], "00:00");
        let other = create_args(Path::new("x.exe"), 0, 3).unwrap();
        assert_eq!(other[2], "BackItUp Daily Backup 3");
        assert_eq!(other[4], "\"x.exe\" --auto-backup --plan 3");
    }

    #[test]
    fn invalid_schedule_inputs_are_rejected() {
        assert!(matches!(
            create_args(Path::new("x.exe"), 24 * 60, 1),
            Err(ServiceError::InvalidInput(_))
        ));
        assert!(matches!(
            create_args(Path::new(""), 60, 1),
            Err(ServiceError::InvalidInput(_))
        ));
    }
}
