# The `.bku` backup format

Status: **built on the `incremental` branch, not released.** Section 16 lists what differs from the plan below.

Decided: one file per plan, keep history by days, zstd compression, unchanged files judged by size and modified time.

## 1. Words

| Word | Meaning |
|---|---|
| Backup file | Our own file type, `.bku`. Only BackItUp opens it. |
| Restore point | A picture of every chosen file at one moment. |
| Chunk | A file's content, or a 4 MB piece of a large file. Known by its SHA-256. |
| Block | About 4 MB of chunks, compressed (and encrypted) together. |
| List | For one restore point: every file's path, size, time and chunks. |
| Catalog | The contents page: which restore points exist and where every chunk is. |
| Footer | A small fixed record that says where the catalog is. |

## 2. Structure of the file

```
My backup.bku
  header   format version, file ID, encrypted or not, key slot 1, key slot 2
  run 1    blocks | list 1 | catalog | footer
  run 2    new blocks | list 2 | catalog | footer
  run 3    new blocks | list 3 | catalog | footer   <- the app starts reading here
```

- Each run **adds to the end**. Only the two key slots in the header are ever changed in place.
- Only the newest catalog is used. It names every restore point still kept. Older catalogs are dead space, but serve as a fallback until the file is tidied.
- Every list is complete. No restore point is a set of changes to replay.
- Chunks are what get reused: unchanged, moved, renamed and duplicate files are stored once.
- Small files share a block, so reading one file means unpacking at most one block per chunk.

## 3. A backup run

1. Open the file from its newest good footer. Anything after it (left by an interrupted run, or a damaged newer part) is kept; new data goes after it and tidying drops it.
2. Check the catalog and that every block it names is inside the file.
3. Scan the chosen files. A file with the same path, size and modified time as last time is not read; its stored SHA-256 is reused. Others are read and hashed, several at once. Once a month every file is read again, to catch an edit that kept size and time.
4. Add only chunks the catalog does not already have. Data that does not shrink is stored as it is.
5. If nothing changed, write nothing. History shows "No changes".
6. Write the new blocks and list, then a catalog without the expired restore points, then the footer. Flush to disk.
7. Read the new part back and check it.
8. Tidy if needed (section 5), then copy to destinations (section 7).

A file that cannot be read is skipped and listed. The new restore point carries its last stored version, **marked with that version's date**, so a file that stays locked does not age out of the history. The same applies to a source that is not available, such as an unplugged drive.

## 4. Worked example, keeping 30 days

| Date | Change | Added | Restore points kept afterwards | No longer used |
|---|---|---|---|---|
| 1 Jan | first run: a, b, c | a, b, c | 1 Jan | |
| 10 Jan | b changed | b2 | 1 Jan, 10 Jan | |
| 25 Jan | c deleted, d added | d | 1, 10, 25 Jan | |
| 5 Feb | a changed | a2 | 1, 10, 25 Jan, 5 Feb | |
| 12 Feb | e added | e | 10, 25 Jan, 5, 12 Feb | b |
| 26 Feb | f added | f | 25 Jan, 5, 12, 26 Feb | c |

On 5 February, 30 days ago is 6 January. The 1 January point stays because it is what your files looked like on 6 January.

## 5. Keeping and tidying

- **Rule:** keep every restore point from the last N days, plus the newest one older than that. The latest is always kept.
- Points expire when a new one is written. A long break therefore does not empty the history.
- Removing a point only drops it from the new catalog. Nothing is merged.
- **Tidy:** when more than a quarter of the file is unused, write a new file with only what is used, check it, then swap it in. Fully used blocks are copied as they are; partly used ones are packed again.
- Tidying needs free space about the size of the file. Without it, it waits, and the app says so.

## 6. Passwords and encryption

Optional, off by default. The password is **never stored in the file**.

| Part | What it is |
|---|---|
| Data key | Random. Encrypts every block, list and catalog (XChaCha20-Poly1305). |
| Key slot | The data key, locked with your password (scrypt). Two copies in the header. |
| On this PC | The password is kept in Windows' protected storage so automatic backups can run. |

- **Restore:** the app asks for the password.
- **Forgotten:** the backup cannot be opened.
- **Change:** asks for the current one, then rewrites key slot 2, checks it, then slot 1. No data is re-encrypted.
- The UI says: "The new password applies on this PC now. Other copies get it at their next backup and open with the old one until then." With a "Copy now" button.
- **If the old password was leaked:** "Re-encrypt everything" makes a new data key and rewrites the file.
- **Turning encryption on or off** rewrites the file once.
- **Hidden:** file data, names and folders. **Visible:** sizes and the number of runs.

## 7. Destinations

Every destination holds one `.bku` file with the same history as the PC. One keep rule for everything. Removed: versions per destination, "When it's full", dated copy names.

**Decided: every copy is a whole file**, to a folder or to Google Drive. Upload beside the old one, check it, then delete the old one. No appending to copies and no parts.

- Not enough room for both: stop, warn, keep the old one, and say how much is needed. Nothing is deleted to make room.
- A folder on a FAT32 drive cannot hold a file over 4 GB: warn when it is chosen and before copying.
- **Never replace a copy with different or newer history without asking.** Offer "Get the history back" or "Replace it".
- Two plans cannot use the same backup name in one destination.

## 8. When something goes wrong

| Problem | Behaviour |
|---|---|
| Run cancelled | The unfinished part is removed at once. Earlier points are intact. |
| Crash, power cut | Earlier points are intact. The unfinished part stays until the next tidy. |
| A damaged block | Name the affected restore points. Repair from a destination copy, or store it again if the file still exists. |
| Backup file missing | Still back up, to a new file, and warn. See section 7. |
| Backup file open in another run | Wait for it, as today. |

## 9. Compression

**Decided.** zstd level 7, the same level as today's "Normal", with blocks compressed on several threads (see section 12). Separate blocks compress slightly worse than one long stream; how much is not yet measured. No format or level setting for backups. The separate Compress and Extract tools keep ZIP and TAR.ZST.

## 10. Restore and history

- Pick a restore point by date, browse folders, restore everything or a selection.
- Restore to a chosen folder or the original place. Ask before replacing files.
- Double-clicking a `.bku` opens it in BackItUp.
- From a destination: download the file, then the same screens.
- "Check backup" reads every block and verifies it.
- History: date, size of your data, status. Space used by the backup is shown once.
- Old `.tar.zst` backups can still be restored.

## 11. Everything that changes

"Same" means no change in behaviour. Items marked **?** need your decision.

### 11.1 Backup settings

| Setting | New behaviour |
|---|---|
| Folder | Holds `<name>.bku`. Changing it asks to move the file. If the drive is absent, the run fails; no new file is started elsewhere |
| Name | Renaming renames the file and keeps history. The hint about date and time goes |
| Back up every day | Same |
| Times | Same. A time with no changes adds no restore point |
| Format | Removed |
| Compression | Removed |
| Versions to keep | "Keep history for N days", default 30, 1 to 365. Lowering it shows how many dates will go and asks first |
| When the drive is full | Removed |
| Protect with a password, save, remove | As section 6. Removing it rewrites the file unencrypted, after asking |
| Skip files that can't be read | Same |
| Preloading | Kept, on by default. Off reads one file at a time |
| Memory to use | Default a quarter of installed memory, adjustable up to three quarters. A run never takes more than half of what is free. A value you saved earlier is kept |
| Run after success or failure | Same. "No changes" counts as success |

### 11.2 Files

| Item | New behaviour |
|---|---|
| Add folder, Add files, Remove, Remove all | Same. Removed items stay in older dates until those expire |
| Exclusions: add, edit, delete, pattern check | Same, with the same expiry |
| Follow .gitignore | Same |
| Delete from all dates | New, on a removed or excluded item: rewrite the file without it, for something that should never have been kept, such as a password file |
| Size tab | Same figures. Adds: "The first backup is about this size. Later ones add only what changed." |

**Expiry:** a file removed or excluded on 10 March is still in the restore points made before then. They leave as they pass 30 days, so it is gone about a month later.

### 11.3 Destinations screen

| Item | New behaviour |
|---|---|
| Folder field, Choose, not-connected warning | Same, plus the FAT32 and same-name checks |
| Connect Google account, Add key file, Disconnect | Same. Disconnecting leaves the files there |
| Copy latest now | "Copy now": copies the backup file there |
| Copy automatically | Same |
| Versions to keep here, Number to keep | Removed |
| When it's full | Removed |
| Check each copy | Same: reads the copy back |
| Name of the copy | Removed; the copy has the backup's name |
| Run after a successful or failed copy | Same |
| New: status line per destination | "Up to date" or "2 backups behind", last copy time, space used |
| New: full or different history | Warning card with the actions of section 7 |
| OneDrive | Stays hidden. Needs the same design before it is turned on |

### 11.4 Home, plans, History

| Item | New behaviour |
|---|---|
| Status card | Last check and backup file size. "No changes" still shows green |
| Warnings on Home | New: damage, destination behind, no room, different history, tidy waiting |
| Overview and Recent | Same layout. "Daily backup" and "Extra copy" unchanged |
| Add, rename plan | Same. Names of backup files must differ |
| Duplicate plan | Copies settings, not the backup file; gets a new name |
| Delete plan | Asks whether to keep the `.bku` (default) or delete it |
| History, Backups tab | Date, result ("No changes" added), files, duration, skipped list. "Show" becomes "Restore", opening that date. Expired dates say "No longer kept" |
| History, Copies tab | Same. Size shows what was sent |
| Filters, paging | Same |
| Clear history | Removes the list only. Restore points stay, as they live in the file |
| "Deleted to make room" note | Kept for old entries only |

### 11.5 Restore (new screens)

Restore moves from Tools to its own page in the sidebar.

| Screen | Contents |
|---|---|
| Choose backup | Plans' backup files, "Open another file", "From Google Drive", old `.tar.zst` and ZIP |
| Choose date | Restore points by day, with file count and size |
| Browse | Folder tree, search by name, tick items. A switch between **Days** and **Versions** (below) |
| Destination | Original place or another folder; replace, skip or keep both |
| Progress and result | Count restored, count not restored and why, Open folder |
| Extras | Check backup |

**Days and Versions:** *Days* lists one row per day; open a day to pick a time. *Versions* lists only the restore points where the folder or file you are looking at changed.

### 11.6 Tools

Restore moves out. "Use latest backup" goes. Compress and Extract are unchanged.

### 11.7 Settings screen

| Item | New behaviour |
|---|---|
| Theme, window style, graphics | Same |
| Notifications | Same switch, more events (11.8) |
| Close after compressing or extracting, guide button, updates | Same |
| Settings and history folder, problem log | Same |
| Reset settings | Keeps each plan's number of days, so a reset cannot drop history |

### 11.8 Progress window, tray, notifications, schedule

- Stages: Checking the backup, Looking through your files, Backing up, Tidying, Copying. Time left counts only what has to be read.
- Pause and cancel work in every stage and leave the file usable.
- Tray and close-to-tray: same.
- Notifications: "No changes" is quiet by default. New ones for damage, no room and different history.
- Scheduled runs cannot ask anything. They do the safe thing and put a warning on Home.
- Wrong system clock: if the date jumps far ahead, expiry waits and the app says so.
- Restore during a backup is allowed; a tidy waits for it.
- Two PCs writing one `.bku` is not supported; the second waits or fails.

### 11.9 Explorer and installer

- Add to backup, Add to exclusions, Compress: same. Extract here: same, not for `.bku`.
- New: the installer links `.bku` to BackItUp, so double-click opens Restore.
- Uninstalling leaves backup files.

### 11.10 Command line

| Command | New behaviour |
|---|---|
| `backup` | Writes to the `.bku`. `--format`, `--compression` removed. `--output-dir` or `--name` write a separate file. Preload and skip options stay |
| `upload` | Copies the backup file to a destination |
| `restore` | Adds `--date` and `--path`; still opens ZIP and TAR.ZST |
| `verify`, `inspect` | Also accept `.bku` |
| New `points` | Lists restore points |
| `settings set` | `--keep` becomes `--keep-days`; `--format`, `--compression`, `--on-disk-full` removed |
| `status`, `history`, `transfers` | New fields; `--json` output changes |
| `compress`, `sources`, `excludes`, `connectors`, `schedule`, `shell`, `logs`, `check-update` | Same |

### 11.11 Inside the code

| Part | Change |
|---|---|
| Engine | New: read and write `.bku`, chunk index, tidy, check, restore. ZIP and TAR.ZST stay for the tools and old backups |
| Service | Backup run of section 3; snapshot retention and disk-full deletion replaced |
| Connectors | `upload` sends the whole file; new download; `prune` and `make_room` removed |
| Store | Backup runs record the restore point and "No changes"; old columns kept for old entries |
| Config | Old settings read and ignored; new `keep_days` |
| Tutorial, README, design and testing docs | Rewritten for the new behaviour |

### 11.12 Upgrading

- The first run after the update makes a full `.bku`. It needs room for it.
- Old `.tar.zst` backups and Drive copies are not deleted. The app says they are there and can be removed by hand.
- Days start at 30 whatever "Versions to keep" was.
- An older version of the app cannot read `.bku`.

## 12. Compression measurements

Measured on this PC (20 threads) on 31 December 2026, one run each, using Windows' `tar` (libarchive 3.8.9) and `brotli`. Data came from the backup of 30 December, 20:35. Size in MB; time in seconds to compress / decompress.

### Spread across the whole backup (411 MB)

| Method | Size | Compress | Decompress |
|---|---|---|---|
| zstd -7 (fast mode) | 307 | 0.5 | 0.2 |
| zstd 1 | 278 | 0.7 | 0.3 |
| brotli 1 | 280 | 0.9 | 0.7 |
| Deflate (ZIP, gzip) 6 | 281 | 7.0 | 0.6 |
| BZip2 | 271 | 24 | 12 |
| PPMd (7-Zip) | 265 | 55 | not measured |
| zstd 3 | 261 | 0.9 | 0.2 |
| **zstd 7 (current)** | **256** | **1.9** | **0.2** |
| **zstd 7, 8 threads** | **256** | **0.6** | **0.2** |
| brotli 5 | 256 | 2.6 | 0.7 |
| zstd 12 | 251 | 4.9 | 0.2 |
| brotli 9 | 245 | 55 | 0.7 |
| zstd 19 | 244 | 106 | 0.3 |
| LZMA (7-Zip) | 243 | 95 | 9.4 |
| LZMA2 / xz 6 | 242 | 97 | 4.2 |
| LZMA2 / xz 6, 8 threads | 243 | 17 | 4.2 |
| LZMA2 level 9 | 241 | 120 | 4.2 |

### By kind of file (first 160 MB of each kind): size, compress time

| Method | Media and documents | Programs and libraries | Code and text |
|---|---|---|---|
| Deflate 6 | 159 / 3.0 | 45 / 3.5 | 48 / 2.6 |
| BZip2 | 157 / 11 | 39 / 7.5 | 41 / 7.7 |
| PPMd | 152 / 32 | 37 / 9.2 | 39 / 8.3 |
| brotli 5 | 140 / 1.1 | 36 / 2.1 | 35 / 1.1 |
| zstd 1 | 157 / 0.3 | 45 / 0.4 | 47 / 0.3 |
| zstd 7 | 138 / 0.9 | 38 / 1.5 | 36 / 0.9 |
| zstd 19 | 123 / 28 | 31 / 57 | 33 / 45 |
| LZMA2 / xz 6 | 122 / 40 | 28 / 41 | 33 / 30 |

Video only (first 160 MB of 366 MB): zstd 1 160, zstd 7 130, zstd 19 113, xz 6 112.

### Not available here: published figures

From the [lzbench](https://github.com/inikep/lzbench) table (a standard test set, not this data; one thread; a different PC). Size as a share of the original.

| Method | Size | Compress MB/s | Decompress MB/s |
|---|---|---|---|
| LZ4 | 48% | 550 | 3832 |
| Snappy | 48% | 457 | 976 |
| LZO 1x-1 | 47% | 500 | 561 |
| zstd 8 | 28% | 62 | 1301 |
| LZMA2 / xz 9 | 23% | 2.8 | 122 |
| bzip3 | 22% | 12 | 12 |
| BSC | 23% | 27 | 15 |
| ZPAQ 5 | 19% | 0.5 | 0.5 |

### Conclusion

**zstd 7, using several threads.** The best size found is only 6% smaller and takes about 60 times longer on one thread. LZMA2 is worth up to 25% on programs alone, but is far slower both ways.

## 13. Speed of checking every file

Timed on this PC (NVMe SSD) on 31 December 2026 with a throwaway tool: 10,557 files, 2,637 MB.

| Step | Time |
|---|---|
| List sizes and times | 0.3 s |
| Read and SHA-256, 8 threads, from Windows' memory cache | 0.8 to 1.9 s |
| Read and SHA-256, 8 threads, from disk | 9 s |
| Read and SHA-256, 1 thread, from disk | 158 s |

The 8-thread disk run followed the 1-thread run, so it may have benefited. On 9,545 other files split in two, 1 thread took 37 s for one half and 8 threads 4 s for the other.

Past full backups took 13 to 16 s at best, and 36 to 286 s at other times. The cause of the slow runs is not known.

## 14. Edge cases

Rule for anything not listed: **never delete or replace history when unsure. Stop, say so, and ask.**

### 14.1 A damaged or hostile backup file

| Case | Behaviour |
|---|---|
| Cut short, random bytes, flipped bits, not a `.bku` | Open what is intact, name what is lost, never crash |
| Made by a newer version | Refuse to write; say to update |
| Forged sizes or offsets | Every number is checked against the file's length before memory is allocated |
| Block that unpacks to a huge size | Unpacking stops at the block size limit |
| Paths with `..`, drive letters, streams, reserved names | Refused on restore, as ZIP and TAR.ZST are today |
| Two names differing only by case | Both restored, one renamed, and reported |
| Fake footer inside backed-up data | A footer must carry this file's ID and its own position |
| Password settings forged to need huge memory | Capped |
| Someone swaps in an older valid copy | Its sequence number is lower than last seen: ask |
| Encryption differs from the plan's setting | Stop and ask; never silently write unencrypted |
| Edited on purpose, unencrypted | **Cannot be detected** if the check values are recalculated. Encryption detects it |
| A `.bku` from someone else | "Original place" is not offered; a folder must be chosen. Nothing in the file is ever run |

### 14.2 The files being backed up

| Case | Behaviour |
|---|---|
| Changes while being read | Store what was read, mark it, read it again next run |
| Deleted between scan and read | Listed as skipped |
| Locked or access denied | Previous version carried, marked (section 3) |
| Source drive unplugged or folder missing | Carried and warned, never treated as deleted |
| Edited twice within the clock's resolution (FAT: 2 s) | A file modified around the last run is read again |
| Time set backwards, daylight saving, time zone | Times stored in UTC; any difference counts as a change |
| Links and junctions, including loops | Not followed |
| Cloud-only files (OneDrive placeholders) | Do not download them; list as skipped |
| Very long paths, unusual characters, empty files and folders | Supported |
| Millions of files, a 100 GB file | Memory stays within the limit; tested for it |
| Save folder or a destination inside a source | The plan's own backup files are excluded |
| Two sources overlapping | Each file stored once |

### 14.3 Interruption

| When | Behaviour |
|---|---|
| While adding blocks, list or catalog | The last good footer is used; nothing before it was touched |
| While writing the footer | Same |
| While changing the password | One key slot is always valid; either old or new password opens it |
| While tidying | The original stays until the new file is checked |
| While copying to a destination | The old copy stays |
| Disk fills up | Cut back, warn |
| Sleep, hibernate, USB pulled, network lost | Fail cleanly, run again later |
| Antivirus or a sync tool holds the file at swap time | Retry, then postpone the tidy |

### 14.4 What a user might do

| Action | Behaviour |
|---|---|
| Runs the app, the command line and the schedule at once | One writes; others wait |
| Restores while a backup runs | Allowed; a tidy waits |
| Renames, moves or deletes the file outside the app | Ask where it is, or start new without touching destinations |
| Copies it and lets both be written | They no longer match: ask before replacing either |
| Points save folder and destination at one place by another route (mapped drive, junction) | Compare the folders themselves, not the text, and refuse |
| Two PCs write one file on a share | Refused while the other holds it |
| Lowers days to 1, or resets settings | Asks first; reset keeps days |
| Moves the clock far ahead | Expiry waits and says so |
| Turns encryption on while a destination is unreachable | Warns that the copy there is still unprotected |
| Changes password during a run | Applies after the run |
| Restores into a source folder, over the backup file, or with no room | Warn; refuse to overwrite the backup file; check space first |
| Restores a file over 4 GB to FAT32 | Say which files cannot be written |
| Deletes, renames or duplicates the file on Drive | Found by the app's own ID, not the name; if gone, upload again |

### 14.5 Accounts, upgrades and lost data

| Case | Behaviour |
|---|---|
| Google sign-in expired, quota, rate limit | Say which; keep the old copy |
| App database lost or PC replaced | The `.bku` is enough; history is rebuilt from it |
| Reinstall finds an existing `.bku` with the plan's name | Ask to continue it or start another; never overwrite |
| Old app version runs after the update | It cannot read or change `.bku` |

Not protected: someone who can delete files on this PC and in every destination.

## 15. How it will be tested

- **Kill at every write:** stop the run at each step, then check that all earlier restore points restore exactly.
- **Damaged input:** thousands of randomly altered files must never crash, write outside the chosen folder, or report success for wrong data.
- **Random histories:** add, change, move and delete files for hundreds of runs, and compare each restore with a saved copy.
- **Real world:** your own data, a real Google Drive, a USB drive pulled mid-run, a full disk.

## 16. Not built, or built differently

- Getting a copy back from Google Drive inside the app is not planned. Download the `.bku` in the browser and open it. The "different history" warning therefore offers only "Replace it".
- A folder on a FAT32 drive is not warned about in advance; the copy fails if the file passes 4 GB.
- Restore offers "keep" or "replace" for existing files, not "keep both".
- A destination says up to date or behind, without the last copy time or space used.
- Home shows no separate warning cards for damage, no room or different history; they appear on the run, the Backup page and the destination.
- Changing the password does not ask for the current one, which this PC already stores.
- "Delete from all dates" is on the Restore page, for any ticked item.
