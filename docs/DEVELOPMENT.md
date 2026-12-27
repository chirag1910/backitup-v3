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

- `.github/workflows/ci.yml` runs on every push to `main` and on pull requests: formatting, tests, release build.
- `.github/workflows/release.yml` builds the installer and portable exe. It runs for `v*` tags, or by hand.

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

## Installer

We use **Inno Setup** (`installer/backitup.iss`). It installs to `%LOCALAPPDATA%\Programs\BackItUp` without administrator rights, adds Start menu and optional desktop shortcuts, can add the right-click menu, and removes the menu and daily task on uninstall. Your settings and backups are left in place.

| Option | For | Against |
| --- | --- | --- |
| **Inno Setup (chosen)** | Free, one small script, per-user install, easy in CI. | Not an MSI, so company deployment tools handle it less well. |
| NSIS | Free and very small. | Harder script language. |
| WiX (MSI) | Standard for companies. | Much more XML and rules. |
| MSIX | Store-style install and updates. | Must be signed; limits what a backup app may do. |
| Portable exe only | Nothing to build. | No shortcuts, uninstall or notification registration. |

## Runtime libraries

Many Windows programs need the "Visual C++ Redistributable". This one does not:

- Builds made with Microsoft's compiler (GitHub, or a normal PC) include the C runtime inside the exe. That is set in `.cargo/config.toml`, and the release workflow checks it.
- Builds made with the GNU toolchain in `.tools` only use DLLs that come with Windows.

SQLite, zstd and the fonts are also built into the exe. The window needs a working graphics driver with OpenGL; the command line does not.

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
