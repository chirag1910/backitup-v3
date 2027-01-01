# BackItUp

A backup app for Windows, written in Rust. It is one program, `backitup.exe`, that works as a desktop app and as a command-line tool.

## What it does

- Keeps each plan's backup in one `.bku` file, with optional encryption. A run adds only what changed.
- Skips what you exclude, and can also skip what `.gitignore` ignores.
- Restores any file or folder as it was on any day you still keep (30 days unless you change it).
- Has several backup plans, each with its own files, destinations and schedule.
- Reads several files at once, within a memory limit you can set.
- Copies backups to a local folder, a network drive or Google Drive.
- Runs every day, at one or more times, through Windows Task Scheduler.
- Compresses and decompresses any files on demand, also from the Explorer right-click menu.
- Shows a tray icon and Windows notifications.

A failed or cancelled backup never damages the earlier dates.

## Install

Download the installer from the [Releases page](https://github.com/chirag1910/backitup-v3/releases):

- `BackItUp-Setup-x.y.z.exe`: installs for your user only. No administrator rights needed.

You need Windows 10 or 11 (64-bit). Nothing else has to be installed.

The installer is not code-signed, so Windows SmartScreen may warn you the first time.

## Use the app

Open BackItUp from the Start menu. Add files on **Files**, choose where to save on **Backup**, then press **Back up now**. To get files back, use **Restore**, or double-click a `.bku` file. While a backup or another job runs, a tray icon shows it, and closing the window leaves the job running.

For another set of files with its own schedule, add a plan on **Home**. **How to use** in the sidebar walks through the screens.

## Use the command line

```powershell
backitup sources add "D:\Projects" "D:\Photos"
backitup excludes add "node_modules" "**/*.tmp"
backitup settings set --output-dir "D:\Backups"
backitup backup
```

`backitup --help` lists every command. `backitup <command> --help` shows its options.

| Task | Command |
| --- | --- |
| See the current setup | `status` |
| Back up now | `backup` |
| Compress selected items | `compress --output D:\out D:\folder file.txt` |
| Dates you can restore | `points` |
| Restore | `restore <file.bku> <folder>` (add `--date 2026-12-31`, `--path Photos/trip`, `--overwrite`) |
| Decompress | `restore <archive> <folder>` |
| Check a backup or archive | `inspect <file>`, `verify <file>` |
| History | `history`, `transfers --filter failed` |
| Errors | `logs` |
| Daily backup | `schedule apply --time 02:30,18:00`, `schedule apply --disable` |
| Another plan | add `--plan <id>` to a command; the app makes plans |
| Right-click menu | `shell install`, `shell uninstall` |
| New version | `check-update` |
| Start over | `settings reset --yes` |

Add `--json` for output that scripts can read.

### Common settings

```powershell
backitup settings set --keep-days 90
backitup settings set --gitignore true
backitup settings set --preload true --preload-gb 2
backitup settings set --archive-password-stdin    # then type the password
backitup settings set --encrypt true
```

If you lose the password, an encrypted backup cannot be opened.

### Exclusions

Patterns work like `.gitignore` lines, ignoring upper and lower case:

| Pattern | Leaves out |
|---|---|
| `temp` | Files and folders named exactly `temp`, at any depth |
| `*.tmp` | Anything ending in `.tmp` |
| `build/` | Folders named `build` |
| `/docs`, `src/gen` | That path, counted from the top of each selected folder |
| `!keep.log` | Nothing: brings it back |
| `D:\work\build` | That item and everything inside it |

Links and junctions are never followed.

### What is kept

Every run from the last 30 days (`--keep-days`, 1 to 365), and the last one before that. The latest is always kept. A file you delete or exclude stays in the older dates until they expire.

Nothing is deleted to make room. When a drive or destination is full, the run or copy stops and says so, and what was there stays.

## Destinations

Each destination holds a whole copy of the `.bku` file. A copy with different or newer history is never replaced without asking (`upload --replace`).

Local or network folder:

```powershell
backitup connectors connect local-folder --dir "\\nas\backups" --verify
backitup settings set --upload-connector local-folder --auto-upload true
```

Google Drive uses your own Google sign-in client:

1. In Google Cloud Console, enable the **Google Drive API**.
2. Create an OAuth client of type **Desktop app** and download the JSON file.
3. Connect:

```powershell
backitup connectors connect google-drive --credentials-file "C:\Keys\client.json"
backitup settings set --upload-connector google-drive --auto-upload true
```

OneDrive and Dropbox are not available yet.

## Where data is kept

Settings and history are in a SQLite file at `%LOCALAPPDATA%\BackItUp-v3\data`. Passwords and tokens are in Windows Credential Manager, not in that file.

To keep the data somewhere else, set `BACKITUP_DATA_DIR`, or put a file named `backitup-data-dir.txt` next to the exe containing the folder path.

Data from the old C# app is not imported.

## More

- [How it is built](docs/ARCHITECTURE.md)
- [Build, release and installer](docs/DEVELOPMENT.md)
- [Testing](docs/TESTING.md)
- [Adding a destination](docs/ADDING_CONNECTORS.md)
- [Rust for beginners](docs/RUST_WINDOWS_GUIDE.md)
- [Changes](CHANGELOG.md)

MIT licence, see [LICENSE](LICENSE). The look follows [RustyFiles](https://github.com/gelenmedya/rustyfiles) but uses none of its code. The Instrument Sans font is under the SIL Open Font License.
