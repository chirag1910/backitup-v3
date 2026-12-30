# Build and release

## Set up a new PC

1. Install Rust with `rustup` from <https://rustup.rs>.
2. Install **Visual Studio Build Tools** and tick **Desktop development with C++**.
3. Install Make: `winget install ezwinports.make`
4. For building the installer: `winget install JRSoftware.InnoSetup`

If the checkout has a `.tools` folder, the Makefile uses the toolchain inside it and steps 1 and 2 are not needed. `.tools` is not committed to Git.

## Make commands

| Command | What it does |
| --- | --- |
| `make run` | Open the app. |
| `make cli ARGS="status"` | Run a command. |
| `make check` | Fast compile check. |
| `make test` | All tests. |
| `make fmt` | Tidy the code. CI fails if it is not tidy. |
| `make build` | Release build: `target\release\backitup.exe`. |
| `make installer` | Build the setup program into `dist\`. |
| `make clean` | Delete build output. |

## Automation on GitHub

- `.github/workflows/ci.yml` runs on every push to `main` and on pull requests: formatting and tests. Release builds happen only in `release.yml`.
- `.github/workflows/release.yml` builds the installer. It runs for `v*` tags, or by hand.

## Make a release

1. Change `version` in the root `Cargo.toml` and run `make check` so `Cargo.lock` updates.
2. Add the changes to `CHANGELOG.md`, then commit and push.
3. Tag and push:

```powershell
git tag v0.1.0
```

```powershell
git push origin v0.1.0
```

The tag must match the version, or the workflow stops.

## One-click Google Drive

The button needs the app's own Google key, which is added at build time and never committed.

1. In Google Cloud Console, enable the Drive API and create an OAuth client of type "Desktop app".
2. For local builds, save its JSON file as `secrets/google-client.json` (git ignores the folder).
3. For releases, add its ID and secret as the GitHub repository secrets `BACKITUP_GOOGLE_CLIENT_ID` and `BACKITUP_GOOGLE_CLIENT_SECRET`.

Before others use it, set the consent screen to "In production". In "Testing", only listed accounts can sign in and sign-ins expire after 7 days.

Without a key, the Destinations page offers "Add key file" instead.

## OneDrive

OneDrive is switched off (`ONEDRIVE_ENABLED` in `crates/backitup-connectors/src/lib.rs`). To turn it on, register an app with Microsoft, then set that flag to `true`. A desktop app has no secret, only an ID.
1. In the Azure portal, open **App registrations** and add one named `BackItUp` (the name becomes the folder under `Apps`). Allow personal and work accounts.
2. Under **Authentication**, add the "Mobile and desktop applications" platform with the redirect URI `http://localhost`.
3. Under **API permissions**, add the delegated Microsoft Graph permissions `Files.ReadWrite.AppFolder`, `User.Read` and `offline_access`.
4. Put the Application (client) ID in the `BACKITUP_ONEDRIVE_CLIENT_ID` environment variable for local builds, and in a repository secret of that name for releases.

## Working on the UI

```powershell
powershell -ExecutionPolicy Bypass -File scripts\dev-ui.ps1
```

(or `make dev`). It opens the app, and each time you save a file under `crates` it rebuilds and reopens it. It uses `target\devdata`, not your real settings. Errors and `println!` / `dbg!` output appear in the same terminal.

In the app press **F12** (debug builds only):

| Section | Use it to |
| --- | --- |
| Style, spacing and colours | Try values live. Under Debug, tick "Show widget info on hover" to see each widget's size. |
| Inspection | See what is under the mouse and how many widgets are drawn. |
| Memory | Reset window positions and scroll state. |

Live changes are lost on restart: copy the values you like into the code. Red boxes saying "use of widget ID" mean two widgets share an ID and one will not get clicks.

| To change | Edit, in `crates/backitup-app/src` |
| --- | --- |
| Colours, fonts, default spacing | `theme.rs` |
| Buttons, cards, switches | `widgets.rs` |
| Page layout | `app.rs`, functions `page_home`, `page_backup`, and so on |

This is restart-on-save, not hot reload: the app opens on the Home page each time.

## Installer

We use **Inno Setup** (`installer/backitup.iss`). It installs to `%LOCALAPPDATA%\Programs\BackItUp` without administrator rights, adds Start menu and optional desktop shortcuts, can add the right-click menu, and removes the menu and daily task on uninstall. Your settings and backups are left in place.

| Option | For | Against |
| --- | --- | --- |
| **Inno Setup (chosen)** | Free, one small script, per-user install, easy in CI. | Not an MSI, so company deployment tools handle it less well. |
| NSIS | Free and very small. | Harder script language. |
| WiX (MSI) | Standard for companies. | Much more XML and rules. |
| MSIX | Store-style install and updates. | Must be signed; limits what a backup app may do. |

## Runtime libraries

Many Windows programs need the "Visual C++ Redistributable". This one does not:

- Builds made with Microsoft's compiler (GitHub, or a normal PC) include the C runtime inside the exe. That is set in `.cargo/config.toml`, and the release workflow checks it.
- Builds made with the GNU toolchain in `.tools` only use DLLs that come with Windows.

SQLite, zstd and the fonts are also built into the exe. The window draws with OpenGL or DirectX (part of Windows), whichever is picked in Settings, and uses the other when that cannot start.

## Update check

The release repository is built in from `GITHUB_REPOSITORY` (GitHub) or `BACKITUP_UPDATE_REPO` (set by the Makefile). Users can override it in Settings. It only works while the releases are public.

## Icon

`crates/backitup-app/assets/icon.ico` goes into the exe (by `crates/backitup-cli/build.rs`) and the installer. `icon.png` is used for the window and tray. Replace both to change the icon.

## Common problems

| Problem | Fix |
| --- | --- |
| "Access is denied" from programs inside the project folder | The folder is marked "Low" integrity. In an admin terminal: `icacls "<folder>" /setintegritylevel "(OI)(CI)M" /T /C /Q` |
| `link.exe not found` | Install the C++ build tools (step 2). |
| Cannot overwrite `backitup.exe` | Close the app, including the tray icon. |
