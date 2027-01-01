# Changes

## 3.6.3

- The Restore page is laid out in two parts: restore everything (date, place, and whether to replace files), then pick some files below.
- Each file has a list of its versions. **Open** and **Restore selected** use the one picked, and one restore can mix versions from different dates.
- Restoring asks first only when it could replace existing files.
- Removed **Delete from all dates**.
- Removed the preloading memory setting and `--preload-gb`. The amount is chosen automatically.

## 3.6.2

- Fixed: **Add folder** and **Add files** on the Size tab added to Excluded instead of the backup.
- Fixed: **Reset settings** moved backup files to Downloads and dropped their password protection.
- Fixed: Google Drive uploads longer than 15 minutes failed. They now go in pieces and carry on after a dropped connection.
- Fixed: removing one of two folders with the same name swapped their names and mixed their versions.
- Fixed: renaming a backup to another plan's name could move the file and then refuse the name.
- Fixed: one online-only cloud file could fail the whole backup.
- Fixed: disconnecting a destination left other plans trying to copy to it.
- A new password is typed twice, and removing it asks first.
- Compress shows whether the archive will be protected with your password.
- A backup that cannot start is recorded in History. Every skipped file is listed.
- Unprotected temporary files left by a closed program are removed at the next start.
- A copy deleted from Google Drive is sent again.

## 3.6.1

- Restore page: files come first, with the date as one control above them.
- Open or restore any earlier version of a file.
- Tick boxes replace the switches, and the Restore button stays in view.

## 3.6.0

- Each plan now keeps one `.bku` file holding every date. A run adds only what changed, and does nothing when nothing changed.
- History is kept by days (30 unless you change it). "Versions to keep", "When it's full" and the format and compression settings for backups are gone.
- New **Restore** page: pick a backup and a date, browse or search, and restore to a folder or the original place. Double-clicking a `.bku` opens it.
- Remove something from every date, for a file that should never have been kept.
- Passwords can be changed without rewriting the backup, and the whole backup can be re-encrypted.
- Destinations hold a copy of the same file, say whether they are up to date, and never replace different history without asking.
- Nothing is deleted to make room any more.
- Your old ZIP and TAR.ZST backups are not touched and can still be restored. The first run makes a full `.bku`, so it needs room for one.
- Older versions of BackItUp cannot read `.bku` files.
- One password is shared by all plans; changing it changes every plan's backup.
- Fixed: a copy cut off by closing the app stayed "running" in History.

## 3.5.2

- Fixed: making room on Google Drive could delete far more copies than needed. It now deletes only what is missing, once, and waits for the space to show.

## 3.5.1

- Fixed: with "Delete oldest", a drive filled by other files could cost you every earlier backup. The newest one now stays.
- History says which old backups or copies were deleted to make room.
- A full Google Drive or folder can now delete its oldest copy to make room, chosen for each destination.
- Destinations have the same options, and "Copy every backup here" is now "Copy automatically".

## 3.5.0

- Several backup plans, each with its own files, options, destinations and history. Your current setup becomes the first one.
- A plan can run at several times a day, up to 48.
- A short guide on first run, replayed from "How to use" in the sidebar.
- Once this version has run, older versions can't open the same settings.
- History shows which files a backup skipped and why.
- The Files page has a Size tab: what the next backup would take in, largest first, with a button to leave things out.
- Each destination can keep its own number of versions. By default it follows the backup.
- A failed copy now says so in its notification, instead of "Backup finished".
- Every option has a short description.
- Lowering the number of versions to one now clears the older copies at destinations.
- Every backup and copy now has the date and time in its name.
- Clearing History no longer stops old backups from being removed.
- Choose OpenGL or DirectX to draw the window.
- New "Solid" window style.
- The window now opens on PCs where OpenGL does not work.
- Window styles your PC cannot show are greyed out, with the reason.

## 3.4.5

- Only one backup runs at a time; another one started meanwhile waits for it.
- The tray icon shows only while something is running, with that job's picture; closing the main window otherwise ends the app.
- Fixed: a daily backup missed while the computer was off or asleep now runs when it is back.
- Fixed: the daily backup no longer skips or stops when on battery.
- Fixed: the daily backup was refused (error 0x800710E0) while the app from an earlier scheduled run was still open.

## 3.4.4

- Fixed: a scheduled backup left an empty window on the taskbar.

## 3.4.3

Version numbers now start with 3, for BackItUp v3; 3.4.3 follows 0.4.2.

- A scheduled backup runs in the tray, where it can be opened to see its progress.
- Fixed: opening the app during a scheduled backup marked that backup as cut off.
- Fixed: History was empty until you switched between its tabs.

## 0.4.2

- Fixed: copying to Google Drive failed with error 404 once a backup was already there.
- Google Drive errors are shown in a sentence instead of a web page.
- With more than one version to keep, copies no longer overwrite each other: each destination keeps the same number.
- "Faster small files" is now called "Preloading".

## 0.4.1

- Exclusions can be edited.
- Fixed: the app could fail to open web pages or other programs, including the update.
- Fixed: an unrelated error suggested skipping unreadable files.

## 0.4.0

- Exclusions read like `.gitignore` lines and match whole names; full paths cover only that item. Check old patterns that relied on matching part of a name.
- Excluded files and folders can be picked from disk, and the app says what a pattern leaves out.
- History is shown a page at a time.
- "Update now" installs a new version from the app.
- Closing the progress window sends it to the tray; each kind of job has its own icon.
- Right-click requests that arrive one item at a time are handled together.
- Fixed: Exit in the tray menu could leave the app running.

## 0.3.0

- Several destinations can be on at once, each with its own switch.
- "Follow .gitignore" moved to Files, on the Excluded tab.
- The progress window has the app's own title bar, and quitting during a job asks in its own window.
- History, logs and leftover partial files no longer grow without limit.
- Fixed: a damaged archive showed internal error text.
- Fixed: the backup percentage ran far ahead when a few files were very large.
- Fixed: a disconnected network folder could freeze the window.
- Fixed: Cancel hung a TAR.ZST backup, and did nothing while copies were being made.
- Fixed: buttons side by side on a page had no gap.
- Fixed: the app froze while reading a large backup on the Restore tab.
- One "BackItUp" submenu in the right-click menu; "Extract here" shows only for archives.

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
