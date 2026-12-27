# Testing

## Automated tests

```powershell
make test
```

The tests cover settings, the database, the archive engine (including unsafe archives), local and Google Drive uploads against a fake local server, the service layer and the command line. They use temporary folders and never touch your real data, Credential Manager or a real Google account.

Not covered by automated tests: the window, tray, notifications, right-click menu, installer and real Task Scheduler changes. Code coverage has not been measured. In a Microsoft-compiler setup, `cargo llvm-cov --workspace` measures it.

## Manual checks

Use a small test folder, not your real files.

### Window and tray
- [ ] App opens with no console window; drag, resize, minimize, maximize and close work.
- [ ] Dark and Light themes are readable on every page.
- [ ] Solid, Mica Alt and Glass each look different and stay readable.
- [ ] Tray icon: left-click hides and shows; right-click > Exit closes.
- [ ] Starting the app twice brings the first window forward.
- [ ] Backup started, completed and failed notifications appear; turning them off stops them.

### Backup
- [ ] The window stays responsive during a backup.
- [ ] Pause, Resume and Cancel work.
- [ ] "Default name", "Open save folder" and "Show backup file" work.
- [ ] A scheduled backup two minutes ahead runs; turning it off removes the task.

### Archive tools
- [ ] Extract: Pause, Resume and Cancel work; "Open folder" is correct.
- [ ] Compress files and folders, then Verify the result.
- [ ] Add two archives to the list and Decompress: each gets its own folder.
- [ ] With encryption on, compress and then decompress the `.age` file.

### Activity and Settings
- [ ] All / Success / Failed filters both tabs.
- [ ] Upload hooks run after an upload.
- [ ] "Close the app after compress or extract" works when on and off.
- [ ] "Check now" shows a result for your release repository.
- [ ] "Open error log" shows the last error.
- [ ] "Reset all settings" asks first and keeps sources and history.

### Right-click menu
Run `.\backitup.exe shell install` from the folder where the exe will stay. On Windows 11 the entries are under "Show more options".
- [ ] Include, exclude, compress and decompress work with several items selected.
- [ ] `.\backitup.exe shell uninstall` removes the entries.

### Google Drive
- [ ] Connect, upload, check the file in Drive, see the account in Activity, disconnect.

### Installer
- [ ] Install, start from the Start menu, see a notification, uninstall.

### Damaged data
- [ ] Put junk text in `backitup.db` in an empty folder and run `.\backitup.exe --data-dir <folder>`. It offers a new database and keeps the old file.
