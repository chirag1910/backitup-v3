# BackItUp

A backup app for Windows, written in Rust. It is one program, `backitup.exe`, that works as a desktop app and as a command-line tool.

## What it does

- Backs up files and folders to ZIP or TAR.ZST, with optional encryption.
- Skips what you exclude, and can also skip what `.gitignore` ignores.
- Keeps the last N backups, each with the date and time in its name.
- Has several backup plans, each with its own files, destinations and schedule.
- Reads small files into memory first to run faster (optional).
- Copies backups to a local folder, a network drive or Google Drive.
- Runs every day, at one or more times, through Windows Task Scheduler.
- Compresses and decompresses any files on demand, also from the Explorer right-click menu.
- Shows a tray icon and Windows notifications.

A failed or cancelled backup never damages the previous one.

## Install

Download the installer from the [Releases page](https://github.com/chirag1910/backitup-v3/releases):

- `BackItUp-Setup-x.y.z.exe`: installs for your user only. No administrator rights needed.

You need Windows 10 or 11 (64-bit). Nothing else has to be installed.

The installer is not code-signed, so Windows SmartScreen may warn you the first time.

## Use the app

Open BackItUp from the Start menu. Add files on **Files**, choose where to save on **Backup**, then press **Back up now**. While a backup or another job runs, a tray icon shows it, and closing the window leaves the job running.

For another set of files with its own schedule, add a plan on **Home**. **How to use** in the sidebar walks through the screens.

## Use the command line

```powershell
backitup sources add "D:\Projects" "D:\Photos"
backitup excludes add "node_modules" "**/*.tmp"
backitup settings set --output-dir "D:\Backups" --compression normal
backitup backup
```

`backitup --help` lists every command. `backitup <command> --help` shows its options.

| Task | Command |
| --- | --- |
| See the current setup | `status` |
| Back up now | `backup` |
| Compress selected items | `compress --output D:\out D:\folder file.txt` |
| Decompress or restore | `restore <archive> <folder>` (add `--overwrite` to replace files) |
| Check an archive | `inspect <archive>`, `verify <archive>` |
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
backitup settings set --format tar-zst --compression high
backitup settings set --keep 5 --on-disk-full delete-oldest
backitup settings set --gitignore true
backitup settings set --preload true --preload-gb 2
backitup settings set --archive-password-stdin    # then type the password
backitup settings set --encrypt true
```

If you lose the archive password, encrypted backups cannot be opened.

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

When a drive or destination is full, **Delete oldest** removes old backups to make room. The newest earlier one always stays, and History says what was deleted.

## Destinations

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
