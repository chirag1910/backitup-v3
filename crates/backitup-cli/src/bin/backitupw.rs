//! Windowless launcher for shortcuts, the context menu and the daily task.
//! `backitup.exe` is a console program so the command line works; starting it
//! from here gives it a hidden console instead of a terminal window.
#![windows_subsystem = "windows"]

use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let Ok(exe) = std::env::current_exe() else {
        return ExitCode::from(1);
    };
    let mut command = Command::new(exe.with_file_name("backitup.exe"));
    command.args(std::env::args_os().skip(1));
    if std::env::args_os().any(|arg| arg == "--auto-backup") {
        command.env("BACKITUP_BACKGROUND", "1");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    // Waiting passes the result of a scheduled backup on to Task Scheduler.
    match command.status() {
        Ok(status) => ExitCode::from(status.code().map_or(1, |code| code as u8)),
        Err(_) => ExitCode::from(1),
    }
}
