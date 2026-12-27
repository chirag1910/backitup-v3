# Changes

## 0.2.0

- New layout with one design across every page, and animations.
- Backup, compress, extract and copy progress in a window of its own.
- Closing the window keeps BackItUp in the tray. No command window on launch.
- Google Drive connects with one click.
- Settings and history moved to `%LOCALAPPDATA%\BackItUp-v3`, away from the old app's folder, and are copied over on first start.
- The daily task is now called "BackItUp Daily Backup", so the old app's task is left alone.
- Fixed: Open folder, the daily backup switch, hanging file pickers, a crash on minimize, reconnecting a destination.

## 0.1.0

First version of the Rust rewrite of BackItUp.

- One program for both the desktop app and the command line.
- ZIP and TAR.ZST backups, encryption, snapshots, `.gitignore` support, RAM preloading.
- Local, network and Google Drive destinations.
- Daily schedule, hooks, tray icon, notifications.
- Compress and decompress, with an Explorer right-click menu.
- Per-user installer, error log, settings reset and update check.
