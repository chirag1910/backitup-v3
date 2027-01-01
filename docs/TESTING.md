# Test plan

Run it in this order. Each layer only checks what the one before cannot, so nothing is tested twice.

## 1. Automated (about a minute)

```powershell
make test
```

Temporary folders and an in-memory password store: your data, Credential Manager, Task Scheduler and Google account are never touched.

| Layer | What it proves |
| --- | --- |
| Engine | `.bku` runs, restores, expiry, interruption, damage and hostile files; ZIP and TAR.ZST round trips, RAM preload, long Unicode paths, `.gitignore`, skip on error, cancel, unsafe archives |
| Service | Backup, auto-upload, history, hooks, encryption, refusing a foreign backup file, interrupted runs, connectors, schedule input |
| Connectors | Local folder, and Google Drive and OneDrive against fake servers |
| Command line | Every command, including errors |
| Window (`ui_tests.rs`) | Drives the real window code with synthetic clicks, listed below |

### Screens covered by the window tests

| Screen | Clicked and checked |
| --- | --- |
| All pages | Layout at three window sizes, sidebar open and narrowed: nothing overlaps or runs off, no internal wording |
| Sidebar | Opens every page; narrows to icons and returns |
| Home | Back up now |
| Files | Included and Excluded tabs, add and remove all, both confirmations. Size tab: totals, looking inside a folder |
| Backup | Choices save on their own, a bad value is refused, changes made elsewhere are kept, password, days |
| Destinations | Folder copy: refuse the backup folder, connect, check, copy, disconnect, reconnect. Google Drive shows no technical fields |
| Restore | Open a plan's backup, check it, restore everything and one file to its original place, open and restore an earlier version, Older and Newer, delete from all dates |
| Tools | Format and level, compress list, extract |
| History | Both tabs, All / Succeeded / Failed, the skipped-file list, what was deleted for room, Clear history |
| Settings | Theme, window style, notifications, reset |
| Progress window | Same size while running and when finished, for backup and extract |

To measure code coverage (Microsoft-compiler setup only): `cargo llvm-cov --workspace`.

## 2. By hand

Only what needs real Windows. Use a small test folder.

### Window and tray
- [ ] App opens with no console window; drag, resize, minimize, maximize and close work.
- [ ] No second set of window buttons shows behind the title bar, also after maximizing.
- [ ] Acrylic, Mica and Glass each look different and stay readable, in Dark and Light.
- [ ] Graphics: pick DirectX, reopen, the window styles still show through and the progress window is solid. Pick OpenGL, reopen.
- [ ] On a fresh data folder the guide opens; Skip closes it for good.
- [ ] With nothing running there is no tray icon, and closing the window ends the app.
- [ ] During a job the icon is there; closing the window keeps the job running, and the app ends when it is done.
- [ ] Minimize, then restore from the taskbar.
- [ ] During a job, the progress window is separate and the main window still works.
- [ ] Starting the app twice brings the first window forward.
- [ ] Backup started, completed and failed notifications appear; turning them off stops them.

### Dialogs and Explorer
- [ ] Every Browse, Add files, Add folder and Open button opens the right dialog or folder.
- [ ] Pause, Resume and Cancel work during a large backup and a large extract.

### Scheduling and updates
- [ ] A scheduled backup two minutes ahead runs; turning it off removes the task.
- [ ] With two times set, Task Scheduler shows two triggers. A second plan gets its own task, and deleting the plan removes it.
- [ ] With two plans due at the same time, one runs after the other.
- [ ] "Check now" shows a result for your release repository.

### Right-click menu
On Windows 11 the entries are under "Show more options".
- [ ] One "BackItUp" entry opens a submenu; "Extract here" shows only for archives.
- [ ] Include, exclude, compress and extract work with several items selected.
- [ ] Uninstalling removes the entries.

### Google Drive
- [ ] Connect, back up, check the `.bku` in Drive, change a file, back up again, check there is still one file, download it and restore from it, disconnect.

### OneDrive (only once it is switched on)
- [ ] Connect, upload a backup over 10 MB, check it in Apps/BackItUp, run again, check only one copy is there, disconnect.

### Backup files
- [ ] Double-clicking a `.bku` opens it on the Restore page, with the app closed and already open.
- [ ] Pull a USB drive in the middle of a backup; the earlier dates still restore.
- [ ] Fill the destination; the old copy stays and the app says how much room is needed.

### Installer
- [ ] Install over the previous version and fresh, start from the Start menu, see a notification, uninstall.

### Damaged data
- [ ] Put junk text in `backitup.db` in an empty folder and run `.\backitup.exe --data-dir <folder>`. It offers a new database and keeps the old file.
