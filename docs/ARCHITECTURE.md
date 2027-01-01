# How BackItUp is built

## Parts

Each folder in `crates/` is a Rust package. They only depend downwards.

| Crate | Job |
| --- | --- |
| `backitup-core` | Settings types and naming rules. |
| `backitup-store` | SQLite database. |
| `backitup-engine` | Finding files, the `.bku` backup format, and ZIP and TAR.ZST archives. No UI, no database. |
| `backitup-connectors` | Upload destinations and secret storage. |
| `backitup-service` | Ties the above together: jobs, history, hooks, schedule, updates. |
| `backitup-shell` | Explorer right-click menu. |
| `backitup-app` | Desktop window, tray and notifications. |
| `backitup-cli` | Builds `backitup.exe` and reads the command line. |

The window and the command line both call `backitup-service`, so they follow the same rules. Put new logic there, not in the UI.

## One program

`backitup.exe` with no command, or `ui`, opens the window. With a command it runs in the terminal. Only one window can run per data folder; starting it again brings the first one forward.

## A backup, step by step

1. Load the plan's settings and sources; record a "running" row in history.
2. Walk the folders, applying exclusions and, if enabled, `.gitignore`.
3. Check that the `.bku` in place is this plan's own and not older than the last one written.
4. Read only files whose size or time changed, several at once, and add only content not already stored.
5. Add the new file list, contents page and footer to the end. A first run writes a temporary file and swaps it in.
6. Drop expired dates, and rewrite the file when more than a quarter of it is unused.
7. Run hooks and copy to the destinations.

If anything fails, the earlier dates stay. A failed copy does not fail the backup. The format is described in `crates/backitup-engine/src/bku/format.rs`.

## Threads

- The window thread only draws and reads messages.
- Each long job (backup, upload, extract, compress, update check) runs on its own thread and sends progress back through a channel.
- Pause and cancel go through `JobControl`, which the engine checks between chunks.
- Short database reads and file pickers run on the window thread.

## Right-click menu

The menu entries are registered for the current user. When chosen, Windows starts `backitup.exe -Embedding`, which collects the selected items, writes them to a small request file in the data folder and opens the app. The app reads that file and does the work.

## Security

- Tokens, client secrets and the archive password live in Windows Credential Manager.
- Google sign-in uses PKCE and a local callback. No client secret ships with the app.
- Extraction rejects paths that would leave the target folder, links and reserved Windows names. Existing files are kept unless you ask to overwrite.
- Hooks run programs you configure, with your own user rights.
- The update check only reads the latest GitHub release. "Update now" downloads that release's setup program, checks it against the release's `SHA256SUMS.txt` and runs it. The checksum catches a broken download; it is not a signature.
