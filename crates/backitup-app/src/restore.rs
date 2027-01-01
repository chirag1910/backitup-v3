//! The Restore page. The files are what matter; the date is a control above
//! them for looking back in time.

use super::*;
use crate::widgets::{
    button, button_width, check_box, drop_down, footer, input_with_button, page_header, section,
    segmented, text_input, toggle_switch, ButtonKind, CONTROL,
};
use backitup_engine::EngineError;
use backitup_service::{
    CheckReport, ItemInfo, Point, Restore, RestoreOptions, RestoreReport, Version,
};
use std::collections::{BTreeMap, BTreeSet};

/// More rows than this are left for searching or opening folders.
const ROWS: usize = 200;

/// Widths of the lists that pick a backup date and a file's version.
const DATES: f32 = 260.0;
const VERSIONS: f32 = 210.0;

/// A backup that has been opened at one of its dates.
pub(super) struct Loaded {
    pub(super) path: PathBuf,
    pub(super) points: Vec<Point>,
    /// Made by a plan here, so files may go back where they came from.
    own: bool,
    pub(super) point: u64,
    pub(super) items: Vec<ItemInfo>,
    /// The file whose versions are shown, and what they are.
    pub(super) history: Option<(String, Vec<Version>)>,
}

/// Which date to open a backup at.
#[derive(Clone, Copy)]
pub(super) enum At {
    Latest,
    Point(u64),
    /// The last one no later than this.
    Time(i64),
}

enum Failed {
    Password(String),
    Other(String),
}

type Answer = std::result::Result<Loaded, Failed>;

/// A file copied out to be looked at.
type Opened = std::result::Result<PathBuf, String>;

#[derive(Default)]
pub(super) struct RestoreState {
    pub(super) file: Option<PathBuf>,
    pub(super) password: String,
    pub(super) needs_password: bool,
    problem: Option<String>,
    loading: Option<mpsc::Receiver<Answer>>,
    pub(super) loaded: Option<Loaded>,
    /// The list of backups to switch to is showing.
    switching: bool,
    folder: String,
    search: String,
    /// The file whose versions are asked for.
    looking: Option<String>,
    pub(super) ticked: BTreeSet<String>,
    /// Files to restore as they were at another date, by path.
    pub(super) chosen: BTreeMap<String, u64>,
    pub(super) original: bool,
    pub(super) overwrite: bool,
    opening_file: Option<mpsc::Receiver<Opened>>,
    /// Temporary folders of files opened from here, removed on closing.
    pub(super) opened: Vec<PathBuf>,
    #[cfg(test)]
    pub(super) last_opened: Option<PathBuf>,
}

/// What a row in the browser stands for.
struct Row {
    path: String,
    name: String,
    folder: bool,
    size: u64,
    /// Inside a folder, how many files.
    files: usize,
    old_since: Option<i64>,
}

pub(super) fn is_backup(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("bku"))
}

fn local(ms: i64) -> DateTime<Local> {
    DateTime::<Local>::from(std::time::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64))
}

fn when(ms: i64) -> String {
    local(ms).format("%a %d %b %Y, %H:%M").to_string()
}

/// The date of a backup, to the second when another shares its minute.
fn dated(ms: i64, points: &[Point]) -> String {
    let minute = when(ms);
    if points
        .iter()
        .filter(|point| when(point.time_ms) == minute)
        .count()
        > 1
    {
        local(ms).format("%a %d %b %Y, %H:%M:%S").to_string()
    } else {
        minute
    }
}

/// Documents, pictures and the like. Anything else might run when opened, and
/// nothing in a backup is ever run.
fn safe_to_open(path: &Path) -> bool {
    const KINDS: &[&str] = &[
        "txt", "md", "log", "csv", "json", "xml", "yaml", "yml", "toml", "ini", "pdf", "doc",
        "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "png", "jpg", "jpeg",
        "gif", "bmp", "webp", "tif", "tiff", "ico", "mp3", "wav", "flac", "m4a", "mp4", "mkv",
        "mov", "avi", "webm", "c", "h", "cpp", "hpp", "cs", "rs", "go", "java", "kt", "swift",
        "ts", "tsx", "jsx", "css", "scss", "sql",
    ];
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| KINDS.contains(&extension.to_ascii_lowercase().as_str()))
}

fn opened_root() -> PathBuf {
    std::env::temp_dir().join("backitup-open")
}

/// Remove a folder of opened copies. They are read-only, which Windows takes
/// to mean they can't be deleted either.
pub(super) fn remove_opened(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            remove_opened(&path);
            continue;
        }
        if let Ok(meta) = fs::metadata(&path) {
            let mut permissions = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(&path, permissions);
        }
        let _ = fs::remove_file(&path);
    }
    let _ = fs::remove_dir(folder);
}

/// Copies left behind by a run that did not close cleanly.
pub(super) fn sweep_opened() {
    let Ok(entries) = fs::read_dir(opened_root()) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(24 * 60 * 60));
        // Folders are named for the program that made them.
        let orphaned = entry
            .file_name()
            .to_string_lossy()
            .split('-')
            .next()
            .and_then(|id| id.parse().ok())
            .is_some_and(|id| !crate::platform::process_running(id));
        if old || orphaned {
            remove_opened(&entry.path());
        }
    }
}

/// What is directly inside `folder`, folders first.
fn children(items: &[ItemInfo], folder: &str) -> Vec<Row> {
    let mut rows: BTreeMap<(bool, String), Row> = BTreeMap::new();
    for item in items {
        let rest = if folder.is_empty() {
            Some(item.path.as_str())
        } else {
            item.path
                .strip_prefix(folder)
                .and_then(|rest| rest.strip_prefix('/'))
        };
        let Some(rest) = rest.filter(|rest| !rest.is_empty()) else {
            continue;
        };
        let (name, deeper) = match rest.split_once('/') {
            Some((name, _)) => (name, true),
            None => (rest, false),
        };
        let is_folder = deeper || item.folder;
        let row = rows
            .entry((!is_folder, name.to_lowercase()))
            .or_insert_with(|| Row {
                path: if folder.is_empty() {
                    name.to_string()
                } else {
                    format!("{folder}/{name}")
                },
                name: name.to_string(),
                folder: is_folder,
                size: 0,
                files: 0,
                old_since: None,
            });
        if !item.folder {
            row.size += item.size;
            row.files += usize::from(deeper);
        }
        if !deeper {
            row.old_since = item.old_since_ms;
        }
    }
    rows.into_values().collect()
}

/// Files whose name holds `text`, wherever they are.
fn matching(items: &[ItemInfo], text: &str) -> Vec<Row> {
    let text = text.to_lowercase();
    items
        .iter()
        .filter(|item| {
            let name = item.path.rsplit('/').next().unwrap_or_default();
            name.to_lowercase().contains(&text)
        })
        .take(ROWS + 1)
        .map(|item| Row {
            path: item.path.clone(),
            name: item.path.clone(),
            folder: item.folder,
            size: item.size,
            files: 0,
            old_since: item.old_since_ms,
        })
        .collect()
}

fn load(
    service: &AppService,
    path: &Path,
    password: Option<&str>,
    at: At,
    file: Option<String>,
) -> Answer {
    let describe = |err: backitup_service::ServiceError| match err {
        backitup_service::ServiceError::Engine(EngineError::PasswordNeeded) => {
            Failed::Password("This backup is protected. Type its password.".into())
        }
        backitup_service::ServiceError::Engine(EngineError::WrongPassword) => {
            Failed::Password("That password doesn't open this backup.".into())
        }
        other => Failed::Other(friendly(&other.to_string())),
    };
    let mut archive = service.open_backup(path, password).map_err(describe)?;
    let points = archive.points().to_vec();
    let found = match at {
        At::Latest => points.last(),
        At::Point(id) => points.iter().find(|point| point.id == id),
        At::Time(ms) => points.iter().rev().find(|point| point.time_ms <= ms),
    };
    let Some(point) = found.map(|point| point.id) else {
        return Err(Failed::Other("That date is no longer kept.".into()));
    };
    let items = archive.items(point).map_err(|err| describe(err.into()))?;
    let history = match file {
        Some(file) => {
            let versions = archive.history(&file).map_err(|err| describe(err.into()))?;
            Some((file, versions))
        }
        None => None,
    };
    let own = service.is_own_backup(path).map_err(describe)?;
    Ok(Loaded {
        path: path.to_path_buf(),
        points,
        own,
        point,
        items,
        history,
    })
}

/// Copy one file, as it was at `point`, to a folder of its own.
fn copy_out(
    service: &AppService,
    backup: &Path,
    password: Option<&str>,
    point: u64,
    path: &str,
    folder: &Path,
) -> Opened {
    let options = RestoreOptions {
        point,
        paths: vec![path.to_string()],
        versions: Vec::new(),
        to: Restore::Folder(folder.to_path_buf()),
        overwrite: false,
    };
    let report = service
        .open_backup(backup, password)
        .and_then(|mut archive| Ok(archive.restore(&options, &JobControl::new(), &mut |_| {})?))
        .map_err(|err| friendly(&err.to_string()))?;
    if let Some((_, why)) = report.failed.first() {
        return Err(why.clone());
    }
    let copy = path
        .split('/')
        .fold(folder.to_path_buf(), |at, part| at.join(part));
    let meta = fs::metadata(&copy).map_err(|err| err.to_string())?;
    // Changes saved into a temporary copy would be lost without a word.
    let mut permissions = meta.permissions();
    permissions.set_readonly(true);
    let _ = fs::set_permissions(&copy, permissions);
    Ok(copy)
}

impl BackitupApp {
    /// Open a backup, or an older ZIP or TAR.ZST, on the Restore page.
    pub(super) fn restore_from(&mut self, path: PathBuf, at: At) {
        self.page = Page::Restore;
        if !is_backup(&path) {
            self.new_restore(None);
            self.choose_archive(path);
            return;
        }
        if self.restore.file.as_ref() != Some(&path) {
            self.new_restore(Some(path));
        }
        self.restore.switching = false;
        self.load_restore(at);
    }

    /// Start over on another file, keeping what is to be cleaned up.
    fn new_restore(&mut self, file: Option<PathBuf>) {
        let opened = std::mem::take(&mut self.restore.opened);
        self.restore = RestoreState {
            file,
            opened,
            ..Default::default()
        };
    }

    fn load_restore(&mut self, at: At) {
        let Some(path) = self.restore.file.clone() else {
            return;
        };
        let service = self.service.clone();
        let password = (!self.restore.password.is_empty()).then(|| self.restore.password.clone());
        let file = self.restore.looking.clone();
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("backitup-open".into())
            .spawn(move || {
                let password = password.as_deref();
                let _ = tx.send(load(&service, &path, password, at, file));
            });
        match spawned {
            Ok(_) => {
                self.restore.problem = None;
                self.restore.loading = Some(rx);
            }
            Err(err) => self.toast(ToastKind::Error, format!("Couldn't open it: {err}")),
        }
    }

    /// Read the backup again at the date shown.
    fn reread_backup(&mut self) {
        if let Some(point) = self.restore.loaded.as_ref().map(|loaded| loaded.point) {
            self.load_restore(At::Point(point));
        }
    }

    pub(super) fn poll_restore(&mut self, ctx: &Context) {
        self.poll_opened(ctx);
        let Some(loading) = &self.restore.loading else {
            return;
        };
        let answer = match loading.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            Err(TryRecvError::Disconnected) => {
                Err(Failed::Other("The backup couldn't be read.".into()))
            }
        };
        self.restore.loading = None;
        match answer {
            Ok(loaded) => {
                let same = self
                    .restore
                    .loaded
                    .as_ref()
                    .is_some_and(|old| old.path == loaded.path && old.point == loaded.point);
                if !same {
                    self.restore.ticked.clear();
                    self.restore.chosen.clear();
                }
                self.restore.original &= loaded.own;
                self.restore.needs_password = false;
                self.restore.loaded = Some(loaded);
            }
            Err(Failed::Password(message)) => {
                self.restore.needs_password = true;
                self.restore.loaded = None;
                self.restore.problem = Some(message);
            }
            Err(Failed::Other(message)) => {
                self.restore.problem = Some(message);
            }
        }
    }

    /// Show one file as it was at `point`.
    fn open_version(&mut self, point: u64, path: String) {
        let Some(loaded) = &self.restore.loaded else {
            return;
        };
        if self.restore.opening_file.is_some() {
            return;
        }
        let backup = loaded.path.clone();
        let folder = opened_root().join(format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |time| time.as_nanos())
        ));
        self.restore.opened.push(folder.clone());
        let service = self.service.clone();
        let password = (!self.restore.password.is_empty()).then(|| self.restore.password.clone());
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("backitup-copy-out".into())
            .spawn(move || {
                let password = password.as_deref();
                let _ = tx.send(copy_out(&service, &backup, password, point, &path, &folder));
            });
        match spawned {
            Ok(_) => self.restore.opening_file = Some(rx),
            Err(err) => self.toast(ToastKind::Error, format!("Couldn't open it: {err}")),
        }
    }

    fn poll_opened(&mut self, ctx: &Context) {
        let Some(opening) = &self.restore.opening_file else {
            return;
        };
        let answer = match opening.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            Err(TryRecvError::Disconnected) => Err("The file couldn't be read.".into()),
        };
        self.restore.opening_file = None;
        match answer {
            Ok(copy) => self.show_copy(&copy),
            Err(why) => self.toast(ToastKind::Error, format!("Couldn't open it: {why}")),
        }
    }

    fn show_copy(&mut self, copy: &Path) {
        // Tests must not start other programs.
        #[cfg(test)]
        {
            self.restore.last_opened = Some(copy.to_path_buf());
        }
        #[cfg(not(test))]
        if safe_to_open(copy) {
            if let Err(err) = crate::platform::open_path(copy) {
                self.toast(ToastKind::Error, format!("Couldn't open it: {err}"));
            }
        } else {
            self.toast(
                ToastKind::Info,
                "This kind of file can run, so it is shown in its folder instead.",
            );
            self.show_reporting(copy);
        }
    }

    pub(super) fn page_restore(&mut self, ui: &mut Ui, p: &Palette) {
        page_header(ui, p, "Restore", |_| {});
        ui.add_space(8.0);
        self.restore_choose(ui, p);
        if self.restore.file.is_none() {
            if !self.archive_path_draft.trim().is_empty() {
                self.tool_restore(ui, p);
            }
            return;
        }
        if self.restore.needs_password {
            self.restore_password(ui, p);
            return;
        }
        if let Some(problem) = self.restore.problem.clone() {
            section(ui, p, "", |ui, card| {
                card.item(
                    ui,
                    (Icon::Alert, p.danger),
                    "Couldn't open it",
                    &problem,
                    p.danger,
                    0.0,
                    |_| {},
                );
            });
        }
        if self.restore.loaded.is_some() {
            self.restore_everything(ui, p);
            self.restore_browse(ui, p);
        } else if self.restore.loading.is_some() {
            section(ui, p, "", |ui, card| {
                card.row(ui, "Reading the backup...", "", 0.0, |_| {});
            });
        }
    }

    /// Which backup is being looked at.
    fn restore_choose(&mut self, ui: &mut Ui, p: &Palette) {
        let mut plans = Vec::new();
        for plan in &self.snapshot.plans {
            let found = self
                .service
                .for_plan(plan.id)
                .and_then(|service| service.backup_file());
            if let Ok(Some(path)) = found {
                plans.push((plan.name.clone(), path));
            }
        }
        let current = match &self.restore.file {
            Some(path) => Some(path.clone()),
            None => (!self.archive_path_draft.is_empty())
                .then(|| PathBuf::from(&self.archive_path_draft)),
        };
        let mut open = None;
        let mut other = false;
        let mut switch = false;
        let mut check = false;
        let idle = !self.is_busy() && self.restore.loading.is_none();
        match (&self.restore.loaded, self.restore.switching) {
            // One line once a backup is open, so the files come up top.
            (Some(loaded), false) => {
                let full = loaded.path.to_string_lossy().to_string();
                let name = plans
                    .iter()
                    .find(|(_, path)| *path == loaded.path)
                    .map_or_else(|| file_stem(&loaded.path), |(name, _)| name.clone());
                section(ui, p, "", |ui, card| {
                    let width = button_width(ui, "Check backup", None)
                        + button_width(ui, "Change", None)
                        + 8.0;
                    let icon = (Icon::Shield, p.accent);
                    card.item(ui, icon, &name, &full, p.text_faint, width, |ui| {
                        let kind = ButtonKind::Quiet;
                        switch = button(ui, p, "Change", None, kind, true).clicked();
                        check = button(ui, p, "Check backup", None, kind, idle).clicked();
                    });
                });
            }
            _ => section(ui, p, "Backup", |ui, card| {
                let width = button_width(ui, "Open", None);
                for (name, path) in &plans {
                    let shown = current.as_ref() == Some(path);
                    let color = if shown { p.accent } else { p.text_muted };
                    let full = path.to_string_lossy();
                    let icon = (Icon::Shield, color);
                    card.item(ui, icon, name, &full, p.text_faint, width, |ui| {
                        let kind = ButtonKind::Secondary;
                        if button(ui, p, "Open", None, kind, true).clicked() {
                            open = Some(path.clone());
                        }
                    });
                }
                let width = button_width(ui, "Open a file", Some(Icon::File));
                let hint = "A backup from elsewhere, or an older ZIP or TAR.ZST.";
                card.row(ui, "Another file", hint, width, |ui| {
                    let kind = ButtonKind::Secondary;
                    other = button(ui, p, "Open a file", Some(Icon::File), kind, true).clicked();
                });
            }),
        }
        if switch {
            self.restore.switching = true;
        }
        if check {
            self.spawn_check();
        }
        if let Some(path) = open {
            self.new_restore(None);
            self.restore_from(path, At::Latest);
        }
        if other {
            self.pick(
                ui.ctx(),
                |dialog| {
                    let dialog = dialog
                        .set_title("Choose a backup")
                        .add_filter("Backups", &["bku", "zip", "zst", "zstd", "age"]);
                    dialog.pick_file().into_iter().collect()
                },
                |app, _, picked| {
                    if let Some(file) = picked.into_iter().next() {
                        app.new_restore(None);
                        app.restore_from(file, At::Latest);
                    }
                },
            );
        }
    }

    fn restore_password(&mut self, ui: &mut Ui, p: &Palette) {
        let problem = self.restore.problem.clone().unwrap_or_default();
        let mut go = false;
        section(ui, p, "", |ui, card| {
            card.field(ui, "Password", &problem, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let width = ui.available_width() - button_width(ui, "Open", None) - 8.0;
                    let field = text_input(
                        ui,
                        p,
                        &mut self.restore.password,
                        "The backup's password",
                        width,
                        true,
                    );
                    let entered =
                        field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    let ready = !self.restore.password.is_empty();
                    let kind = ButtonKind::Primary;
                    go = button(ui, p, "Open", None, kind, ready).clicked() || entered && ready;
                });
            });
        });
        if go {
            self.load_restore(At::Latest);
        }
    }

    /// Everything at one date, and where restored files go.
    fn restore_everything(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(loaded) = &self.restore.loaded else {
            return;
        };
        let own = loaded.own;
        let selected = loaded.point;
        let all = loaded.points.clone();
        let Some(now) = all.iter().find(|point| point.id == selected) else {
            return;
        };
        let latest = all.last().map(|point| point.id) == Some(selected);
        let label = |point: &Point| {
            let newest = all.last().map(|last| last.id) == Some(point.id);
            let date = dated(point.time_ms, &all);
            if newest {
                format!("Latest, {date}")
            } else {
                date
            }
        };
        let total = format!(
            "{}  ·  {}",
            plural(now.files as usize, "file"),
            format_bytes(now.bytes)
        );
        let shown = label(now);
        let idle = !self.is_busy() && self.restore.loading.is_none();
        let placed = self.restore_placed();
        let mut place = usize::from(self.restore.original);
        let mut choose = None;
        let mut browse = false;
        let mut go = false;
        section(ui, p, "Everything", |ui, card| {
            let title = if latest {
                "Backup from"
            } else {
                "Earlier backup from"
            };
            card.row(ui, title, &total, DATES, |ui| {
                drop_down(ui, "backitup-date", DATES, &shown, |ui| {
                    for point in all.iter().rev() {
                        let on = point.id == selected;
                        if ui.selectable_label(on, label(point)).clicked() && !on {
                            choose = Some(point.id);
                        }
                    }
                });
            });
            if own {
                let hint = "Original place puts each file back where it was.";
                card.row(ui, "Restore to", hint, 264.0, |ui| {
                    segmented(ui, p, &["A folder", "Original place"], &mut place, true);
                });
            }
            if place == 0 {
                card.block(ui, |ui| {
                    browse = input_with_button(
                        ui,
                        p,
                        &mut self.restore_dest_draft,
                        "Folder the files go to",
                        "Choose",
                        Icon::Folder,
                        idle,
                    )
                    .1;
                });
            }
            let hint = "Off keeps files that are already there.";
            card.row(ui, "Replace existing files", hint, 40.0, |ui| {
                toggle_switch(ui, p, &mut self.restore.overwrite, idle);
            });
            let icon = Some(Icon::Download);
            let width = button_width(ui, "Restore everything", icon);
            let hint = if placed {
                "Every file and folder from this backup."
            } else {
                "Choose a folder first."
            };
            card.row(ui, "Restore it all", hint, width, |ui| {
                let kind = ButtonKind::Primary;
                let ready = idle && placed;
                go = button(ui, p, "Restore everything", icon, kind, ready).clicked();
            });
        });
        self.restore.original = place == 1;
        if browse {
            self.pick(
                ui.ctx(),
                |dialog| {
                    let dialog = dialog.set_title("Choose where restored files go");
                    dialog.pick_folder().into_iter().collect()
                },
                |app, _, picked| {
                    if let Some(folder) = picked.first() {
                        app.restore_dest_draft = folder.to_string_lossy().to_string();
                    }
                },
            );
        }
        if go {
            self.start_restore(false);
        }
        if let Some(id) = choose {
            self.load_restore(At::Point(id));
        }
    }

    fn restore_placed(&self) -> bool {
        self.restore.original || !self.restore_dest_draft.trim().is_empty()
    }

    /// Restore, asking first when files could be overwritten.
    fn start_restore(&mut self, selected: bool) {
        if self.restore.overwrite {
            self.confirm = Some(ConfirmAction::ReplaceFiles { selected });
        } else {
            self.spawn_restore(selected);
        }
    }

    fn restore_browse(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(loaded) = &self.restore.loaded else {
            return;
        };
        let search = self.restore.search.trim().to_string();
        let folder = self.restore.folder.clone();
        let mut rows = if search.is_empty() {
            children(&loaded.items, &folder)
        } else {
            matching(&loaded.items, &search)
        };
        let more = rows.len() > ROWS;
        rows.truncate(ROWS);
        let history = loaded.history.clone();
        let point = loaded.point;
        let all = loaded.points.clone();
        let latest = all.last().map(|last| last.id) == Some(point);
        let time = all
            .iter()
            .find(|found| found.id == point)
            .map_or(0, |found| found.time_ms);
        let busy = self.restore.opening_file.is_some();
        let unchosen = if latest {
            "Latest version"
        } else {
            "Version on that date"
        };
        let mut enter = None;
        let mut open = None;
        let mut wanted = None;
        let mut choose = None;
        section(ui, p, "Some files", |ui, card| {
            card.block(ui, |ui| {
                let hint = "Tick what to restore. Pick an earlier version beside a file.";
                ui.label(
                    RichText::new(hint)
                        .font(theme::regular(12.0))
                        .color(p.text_muted),
                );
                ui.add_space(8.0);
                let width = ui.available_width();
                let hint = "Search by name";
                text_input(ui, p, &mut self.restore.search, hint, width, false);
            });
            if search.is_empty() && !folder.is_empty() {
                let width = button_width(ui, "Up", None);
                card.row(ui, &folder, "", width, |ui| {
                    if button(ui, p, "Up", None, ButtonKind::Secondary, true).clicked() {
                        enter = Some(
                            folder
                                .rsplit_once('/')
                                .map_or_else(String::new, |(parent, _)| parent.to_string()),
                        );
                    }
                });
            }
            if rows.is_empty() {
                let text = if search.is_empty() {
                    "Nothing here at this date."
                } else {
                    "No names match."
                };
                card.row(ui, text, "", 0.0, |_| {});
            }
            for row in &rows {
                let mut detail = if row.folder {
                    format!(
                        "{}  ·  {}",
                        plural(row.files, "file"),
                        format_bytes(row.size)
                    )
                } else {
                    format_bytes(row.size)
                };
                if let Some(since) = row.old_since {
                    detail.push_str(&format!(
                        "  ·  kept from {}, it couldn't be read after",
                        local(since).format("%d %b %Y")
                    ));
                }
                let open_label = if row.folder { "Open folder" } else { "Open" };
                // The tick box sits with the buttons' space taken from the text.
                let mut width = button_width(ui, open_label, None) + 8.0;
                if !row.folder {
                    width += VERSIONS + 8.0;
                }
                let chosen = self.restore.chosen.get(&row.path).copied();
                let shown = chosen
                    .and_then(|id| all.iter().find(|found| found.id == id))
                    .map_or_else(|| unchosen.to_string(), |found| dated(found.time_ms, &all));
                let mut ticked = self.restore.ticked.contains(&row.path);
                card.block(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        if check_box(ui, p, &mut ticked, &format!("Select {}", row.name)).changed()
                        {
                            if ticked {
                                self.restore.ticked.insert(row.path.clone());
                            } else {
                                self.restore.ticked.remove(&row.path);
                            }
                        }
                        let icon = if row.folder { Icon::Folder } else { Icon::File };
                        let size = Vec2::splat(16.0);
                        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                        crate::icons::paint_icon(ui.painter(), icon, rect, p.text_muted);
                        ui.vertical(|ui| {
                            ui.set_width((ui.available_width() - width - 8.0).max(80.0));
                            let name = egui::Label::new(
                                RichText::new(&row.name)
                                    .font(theme::medium(13.0))
                                    .color(p.text),
                            );
                            ui.add(name.truncate());
                            let hint = egui::Label::new(
                                RichText::new(&detail)
                                    .font(theme::regular(12.0))
                                    .color(p.text_faint),
                            );
                            ui.add(hint.truncate());
                        });
                        right_panel(ui, CONTROL, Align::Center, |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let kind = ButtonKind::Quiet;
                            let ready = row.folder || !busy;
                            if button(ui, p, open_label, None, kind, ready).clicked() {
                                if row.folder {
                                    enter = Some(row.path.clone());
                                } else {
                                    open = Some((chosen.unwrap_or(point), row.path.clone()));
                                }
                            }
                            if row.folder {
                                return;
                            }
                            let id = ("backitup-version", &row.path);
                            drop_down(ui, id, VERSIONS, &shown, |ui| {
                                let Some((_, versions)) =
                                    history.as_ref().filter(|(path, _)| *path == row.path)
                                else {
                                    // Read only for the file being asked about.
                                    wanted = Some(row.path.clone());
                                    ui.label("Looking through the dates...");
                                    return;
                                };
                                let here = versions
                                    .iter()
                                    .rev()
                                    .find(|version| version.point.time_ms <= time)
                                    .map(|version| version.point.id);
                                for version in versions.iter().rev() {
                                    let id = version.point.id;
                                    let usual = Some(id) == here;
                                    let on = chosen.map_or(usual, |chosen| chosen == id);
                                    let line = format!(
                                        "{}  ·  {}",
                                        dated(version.point.time_ms, &all),
                                        format_bytes(version.size)
                                    );
                                    if ui.selectable_label(on, line).clicked() {
                                        choose = Some((row.path.clone(), (!usual).then_some(id)));
                                    }
                                }
                            });
                        });
                    });
                });
            }
            if more {
                let hint = "Search, or open a folder, to see the rest.";
                card.row(ui, "More not shown", hint, 0.0, |_| {});
            }
        });
        if let Some((path, point)) = choose {
            match point {
                Some(point) => self.restore.chosen.insert(path, point),
                None => self.restore.chosen.remove(&path),
            };
        }
        if let Some(folder) = enter {
            self.restore.folder = folder;
            self.restore.search.clear();
        }
        if let Some((point, path)) = open {
            self.open_version(point, path);
        }
        if let Some(path) = wanted {
            if self.restore.looking.as_ref() != Some(&path) && self.restore.loading.is_none() {
                self.restore.looking = Some(path);
                self.reread_backup();
            }
        }
    }

    /// Whether the bar for the ticked files belongs under the page.
    pub(super) fn has_restore_bar(&self) -> bool {
        self.page == Page::Restore && self.restore.loaded.is_some() && !self.restore.needs_password
    }

    pub(super) fn restore_bar_height(&self) -> f32 {
        64.0
    }

    /// Kept in view under the files: restoring what is ticked.
    pub(super) fn restore_bar(&mut self, ui: &mut Ui, p: &Palette) {
        let idle = !self.is_busy() && self.restore.loading.is_none();
        let ticked = self.restore.ticked.len();
        let placed = self.restore_placed();
        let what = if ticked == 0 {
            "Nothing ticked".to_string()
        } else if !placed {
            "Choose a folder at the top first".to_string()
        } else {
            let place = if self.restore.original {
                "their original places".to_string()
            } else {
                self.restore_dest_draft.trim().to_string()
            };
            format!("{} ticked, to {place}", plural(ticked, "item"))
        };
        let label = if ticked == 0 {
            "Restore selected".to_string()
        } else {
            format!("Restore {}", plural(ticked, "item"))
        };
        let mut go = false;
        let mut clear = false;
        footer(ui, p, |ui, card| {
            card.block(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    right_panel(ui, CONTROL, Align::Center, |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let icon = Some(Icon::Download);
                        let ready = idle && placed && ticked > 0;
                        go = button(ui, p, &label, icon, ButtonKind::Primary, ready).clicked();
                        if ticked > 0 {
                            let kind = ButtonKind::Quiet;
                            clear = button(ui, p, "Clear", None, kind, true).clicked();
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let text = RichText::new(&what)
                                .font(theme::regular(12.5))
                                .color(p.text_muted);
                            ui.add(egui::Label::new(text).truncate());
                        });
                    });
                });
            });
        });
        if clear {
            self.restore.ticked.clear();
        }
        if go {
            self.start_restore(true);
        }
    }

    pub(super) fn spawn_restore(&mut self, selected: bool) {
        let Some(loaded) = &self.restore.loaded else {
            return;
        };
        let to = if self.restore.original {
            Restore::Original
        } else {
            let folder = self.restore_dest_draft.trim();
            if folder.is_empty() {
                return self.toast(ToastKind::Error, "Choose where the files should go.");
            }
            Restore::Folder(PathBuf::from(folder))
        };
        let folder = match &to {
            Restore::Folder(folder) => Some(folder.clone()),
            Restore::Original => None,
        };
        let path = loaded.path.clone();
        let mut paths = Vec::new();
        let mut versions = Vec::new();
        if selected {
            let ticked = &self.restore.ticked;
            // A version picked for a file inside a ticked folder counts too.
            for (file, point) in &self.restore.chosen {
                let wanted = ticked
                    .iter()
                    .any(|ticked| file == ticked || file.starts_with(&format!("{ticked}/")));
                if wanted {
                    versions.push((*point, file.clone()));
                }
            }
            paths = ticked
                .iter()
                .filter(|ticked| !self.restore.chosen.contains_key(*ticked))
                .cloned()
                .collect();
        }
        let options = RestoreOptions {
            point: loaded.point,
            paths,
            versions,
            to,
            overwrite: self.restore.overwrite,
        };
        let service = self.service.clone();
        let password = (!self.restore.password.is_empty()).then(|| self.restore.password.clone());
        self.spawn_task(ActiveJobKind::Extract, move |events, control| {
            let result = service
                .open_backup(&path, password.as_deref())
                .and_then(|mut archive| {
                    let report = archive.restore(&options, &control, &mut |progress| {
                        let _ = events.send(JobEvent::Extract(progress));
                    })?;
                    Ok(report)
                })
                .map_err(|err| err.to_string());
            WorkerDone::Restored { result, folder }
        });
    }

    fn spawn_check(&mut self) {
        let Some(path) = self
            .restore
            .loaded
            .as_ref()
            .map(|loaded| loaded.path.clone())
        else {
            return;
        };
        let service = self.service.clone();
        let password = (!self.restore.password.is_empty()).then(|| self.restore.password.clone());
        self.spawn_task(ActiveJobKind::Verify, move |events, control| {
            let result = service
                .open_backup(&path, password.as_deref())
                .and_then(|mut archive| {
                    let report = archive.check(&control, &mut |done, total| {
                        let _ = events.send(JobEvent::Extract(ExtractProgress {
                            bytes_done: done,
                            bytes_total: total,
                            ..Default::default()
                        }));
                    })?;
                    Ok(report)
                })
                .map_err(|err| err.to_string());
            WorkerDone::Checked(result)
        });
    }

    /// What to say when a restore ends.
    pub(super) fn restored(
        &mut self,
        result: std::result::Result<RestoreReport, String>,
        folder: Option<PathBuf>,
    ) {
        let report = match result {
            Ok(report) => report,
            Err(err) => {
                self.finished = Some(if err.contains("cancel") {
                    let kept = "Files already restored were kept.";
                    ended(RunStatus::Cancelled, "Cancelled", kept)
                } else {
                    ended(RunStatus::Failed, "Restore stopped", &friendly(&err))
                });
                return;
            }
        };
        let mut detail = format!("{} restored.", plural(report.restored as usize, "file"));
        if report.kept_existing > 0 {
            detail.push_str(&format!(" {} kept as they were.", report.kept_existing));
        }
        if !report.renamed.is_empty() {
            detail.push_str(&format!(" {} renamed.", report.renamed.len()));
        }
        let state = if let Some((name, why)) = report.failed.first() {
            detail.push_str(&format!(
                " {} not restored, such as {name}: {why}",
                report.failed.len()
            ));
            for (name, why) in &report.failed {
                self.service.log_error("restore", &format!("{name}: {why}"));
            }
            RunStatus::Interrupted
        } else {
            RunStatus::Success
        };
        self.finished = Some(Finished {
            folder,
            ..ended(state, "Restore finished", &detail)
        });
    }

    pub(super) fn checked(&mut self, result: std::result::Result<CheckReport, String>) {
        self.finished = Some(match result {
            Ok(report) => match report.damaged.first() {
                None => ended(
                    RunStatus::Success,
                    "No damage found",
                    &format!("{} checked.", format_bytes(report.bytes_checked)),
                ),
                Some((point, files)) => ended(
                    RunStatus::Interrupted,
                    "The backup is damaged",
                    &format!(
                        "{} affected, first seen at {}.",
                        plural(*files as usize, "file"),
                        time_short(point.time_ms)
                    ),
                ),
            },
            Err(err) if err.contains("cancel") => {
                ended(RunStatus::Cancelled, "Cancelled", "Nothing was changed.")
            }
            Err(err) => ended(RunStatus::Failed, "Check failed", &friendly(&err)),
        });
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod browsing {
    use super::*;

    fn item(path: &str, folder: bool, size: u64) -> ItemInfo {
        ItemInfo {
            path: path.into(),
            original: String::new(),
            folder,
            size,
            modified_ms: 0,
            old_since_ms: None,
        }
    }

    #[test]
    fn a_folder_shows_only_what_is_directly_in_it() {
        let items = [
            item("docs", true, 0),
            item("docs/b.txt", false, 2),
            item("docs/sub/c.txt", false, 3),
            item("docs2/d.txt", false, 5),
        ];
        let top = children(&items, "");
        assert_eq!(
            top.iter().map(|row| row.path.as_str()).collect::<Vec<_>>(),
            ["docs", "docs2"]
        );
        assert_eq!((top[0].files, top[0].size), (2, 5));
        let inside = children(&items, "docs");
        assert_eq!(
            inside
                .iter()
                .map(|row| row.path.as_str())
                .collect::<Vec<_>>(),
            ["docs/sub", "docs/b.txt"]
        );
        assert_eq!(matching(&items, "C.TXT")[0].path, "docs/sub/c.txt");
    }

    #[test]
    fn nothing_that_could_run_is_opened() {
        for name in ["a.TXT", "photo.jpg", "main.rs"] {
            assert!(safe_to_open(Path::new(name)), "{name}");
        }
        for name in [
            "a.exe",
            "a.bat",
            "a.ps1",
            "a.lnk",
            "a.js",
            "a.py",
            "a.docm",
            "a",
            "a.txt.scr",
        ] {
            assert!(!safe_to_open(Path::new(name)), "{name}");
        }
    }
}

#[cfg(test)]
impl RestoreState {
    pub(super) fn opening(&self) -> bool {
        self.loading.is_some()
    }
}
