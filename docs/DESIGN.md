# Design

Read this before changing anything on screen.

## Structure

Each thing is set in exactly one place.

| Page | Holds |
| --- | --- |
| Home | Is my data safe, "Back up now", the last few runs |
| Files | Tabs: Included, Excluded, Size |
| Backup | How a backup is made: Save to, Schedule, History, Protection, Advanced |
| Destinations | Where copies go after a backup: Folder and Google Drive, each saying how its copy stands, with "Copy automatically" |
| Restore | "Everything" (date, place, restore it all), then "Some files" (tick, pick a version, open); the ticked ones are restored from a card below |
| Tools | Tabs: Compress (with its format and level), Extract |
| History | Backups and uploads; a run opens to list its skipped files and says what was deleted to make room |
| Settings | The app itself: Appearance, General, Updates, Data |

## Layout

- Spacing uses only 4, 8, 12, 16 and 24.
- Every page is one centred column, at most 780 wide, with 24 around it.
- A page is: title (with at most one primary action on the right), optional tabs, then sections.
- A section is a small heading above a card. 16 between sections, 8 between heading and card.
- A card has 16 padding and rows split by a line. A card never sits inside a card.
- A setting row is: name and one-line hint on the left, control on the right, centred on the row.
- A text field sits under its name and fills the card. Buttons that belong to it sit to its right and end at the card's edge.

## Finding your way

These follow the Windows (Fluent) desktop guidance.

- Sidebar items have an icon and a name. Narrowed, the name shows as a tooltip. Settings sits at the bottom.
- The current page is marked in the sidebar and named in the page title, with the same word.
- One icon means one thing. Never reuse a navigation icon for something else.
- Text has four levels: page title 20, section heading 13 semibold, row name 14, hint 12 and muted.
- One primary button per view, for the thing most people came to do.
- Ask before anything that cannot be undone, and name the action on the button.

## Plans and the guide

- Home lists the plans. Files, Backup and Destinations show one plan, chosen by the row under the title, which appears only with two or more.
- Cloud accounts, the folder destination and Settings are shared by all plans.
- The guide is a card over the real screens. It never blocks them.

## Long jobs and the tray

- Backup, compress, extract, check and copy show progress in their own window of one fixed size. The main window stays usable.
- Closing the progress window while it works puts it away in the tray; clicking the tray icon brings it back.
- The progress window's icon says what it is doing: backing up or compressing, copying, or extracting and restoring.
- The tray icon belongs to the progress window: it is there only while a job runs, has that job's picture, and clicking it brings the window back. Closing the main window ends BackItUp, unless a job is running or its result is on screen. Exit in the tray menu asks first if a job is running.

## Controls

- Height 32. Radius 6. Cards radius 8.
- Button kinds: primary (one per view), secondary, quiet, danger. Icon and text are centred together.
- Switches apply at once. Text fields apply when you leave them or press Enter. No "Save changes" buttons.

## Colour and material

Neutral greys, the Windows accent for the one thing to act on, and green, amber and red only for results. Acrylic, Mica and Glass change only the window and page washes; Solid is opaque. They are greyed out, with the reason, where the window cannot be see-through (older Windows, or graphics that cannot start the see-through mode).

## Motion

120 to 180 ms, ease out: hover, switches, the tab marker, the sidebar width, page changes and messages. Nothing loops.

## Words

- Say what it does for the person, not how it works. No SQLite, command line, OAuth, hashes, credential store or task scheduler.
- Sentence case. No slogans. A hint is one short sentence, or nothing.
- Errors say what happened and what to do next.
