//! The Restore page: choose a backup, a date, what to bring back, and where.

use super::*;
use crate::widgets::{
    button, button_width, input_with_button, page_header, section, segmented, text_input,
    toggle_switch, ButtonKind, CONTROL,
};
use backitup_engine::EngineError;
use backitup_service::{CheckReport, ItemInfo, Point, Restore, RestoreOptions, RestoreReport};
use chrono::NaiveDate;
use std::collections::{BTreeMap, BTreeSet};

/// More rows than this are left for searching or opening folders.
const ROWS: usize = 200;

/// A backup that has been opened at one of its dates.
pub(super) struct Loaded {
    pub(super) path: PathBuf,
    pub(super) points: Vec<Point>,
    /// Made by a plan here, so files may go back where they came from.
    own: bool,
    pub(super) point: u64,
    pub(super) items: Vec<ItemInfo>,
    /// The folder or file looked at, and the dates where it changed.
    versions: Option<(String, Vec<u64>)>,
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

#[derive(Default)]
pub(super) struct RestoreState {
    pub(super) file: Option<PathBuf>,
    pub(super) password: String,
    pub(super) needs_password: bool,
    problem: Option<String>,
    loading: Option<mpsc::Receiver<Answer>>,
    pub(super) loaded: Option<Loaded>,
    versions_view: bool,
    open_day: Option<NaiveDate>,
    folder: String,
    search: String,
    pub(super) ticked: BTreeSet<String>,
    pub(super) original: bool,
    pub(super) overwrite: bool,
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

fn day_of(ms: i64) -> NaiveDate {
    local(ms).date_naive()
}

fn local(ms: i64) -> DateTime<Local> {
    DateTime::<Local>::from(std::time::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64))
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
    watched: Option<String>,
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
    let versions = match watched {
        Some(watched) => {
            let changed = archive
                .versions(&watched)
                .map_err(|err| describe(err.into()))?;
            Some((watched, changed))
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
        versions,
    })
}

impl BackitupApp {
    /// Open a backup, or an older ZIP or TAR.ZST, on the Restore page.
    pub(super) fn restore_from(&mut self, path: PathBuf, at: At) {
        self.page = Page::Restore;
        if !is_backup(&path) {
            self.restore = RestoreState::default();
            self.choose_archive(path);
            return;
        }
        if self.restore.file.as_ref() != Some(&path) {
            self.restore = RestoreState {
                file: Some(path),
                ..Default::default()
            };
        }
        self.load_restore(at, None);
    }

    fn load_restore(&mut self, at: At, watched: Option<String>) {
        let Some(path) = self.restore.file.clone() else {
            return;
        };
        let service = self.service.clone();
        let password = (!self.restore.password.is_empty()).then(|| self.restore.password.clone());
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("backitup-open".into())
            .spawn(move || {
                let _ = tx.send(load(&service, &path, password.as_deref(), at, watched));
            });
        match spawned {
            Ok(_) => {
                self.restore.problem = None;
                self.restore.loading = Some(rx);
            }
            Err(err) => self.toast(ToastKind::Error, format!("Couldn't open it: {err}")),
        }
    }

    pub(super) fn poll_restore(&mut self, ctx: &Context) {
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
                }
                self.restore.open_day = loaded
                    .points
                    .iter()
                    .find(|point| point.id == loaded.point)
                    .map(|point| day_of(point.time_ms));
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

    pub(super) fn page_restore(&mut self, ui: &mut Ui, p: &Palette) {
        page_header(ui, p, "Restore", |_| {});
        ui.add_space(8.0);
        self.restore_choose(ui, p);
        let old_format = self.restore.file.is_none();
        if old_format {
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
        if self.restore.loading.is_some() {
            section(ui, p, "", |ui, card| {
                card.row(ui, "Reading the backup...", "", 0.0, |_| {});
            });
        }
        if self.restore.loaded.is_some() {
            self.restore_dates(ui, p);
            self.restore_browse(ui, p);
            self.restore_to(ui, p);
        }
    }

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
        section(ui, p, "Backup", |ui, card| {
            let width = button_width(ui, "Open", None);
            for (name, path) in &plans {
                let shown = current.as_ref() == Some(path);
                let color = if shown { p.accent } else { p.text_muted };
                let full = path.to_string_lossy();
                card.item(
                    ui,
                    (Icon::Shield, color),
                    name,
                    &full,
                    p.text_faint,
                    width,
                    |ui| {
                        let kind = ButtonKind::Secondary;
                        if button(ui, p, "Open", None, kind, true).clicked() {
                            open = Some(path.clone());
                        }
                    },
                );
            }
            let width = button_width(ui, "Open a file", Some(Icon::File));
            let hint = "A backup from elsewhere, or an older ZIP or TAR.ZST.";
            card.row(ui, "Another file", hint, width, |ui| {
                let kind = ButtonKind::Secondary;
                other = button(ui, p, "Open a file", Some(Icon::File), kind, true).clicked();
            });
        });
        if let Some(path) = open {
            self.restore = RestoreState::default();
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
                        app.restore = RestoreState::default();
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
                    let entered = field.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    let ready = !self.restore.password.is_empty();
                    let kind = ButtonKind::Primary;
                    go = button(ui, p, "Open", None, kind, ready).clicked() || entered && ready;
                });
            });
        });
        if go {
            self.load_restore(At::Latest, None);
        }
    }

    fn restore_dates(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(loaded) = &self.restore.loaded else {
            return;
        };
        let watched = loaded
            .versions
            .as_ref()
            .map(|(path, _)| path.clone())
            .unwrap_or_default();
        let shown: Vec<Point> = match (&loaded.versions, self.restore.versions_view) {
            (Some((_, ids)), true) => loaded
                .points
                .iter()
                .filter(|point| ids.contains(&point.id))
                .cloned()
                .collect(),
            _ => loaded.points.clone(),
        };
        let selected = loaded.point;
        let mut days: BTreeMap<NaiveDate, Vec<Point>> = BTreeMap::new();
        for point in &shown {
            days.entry(day_of(point.time_ms))
                .or_default()
                .push(point.clone());
        }
        let mut view = usize::from(self.restore.versions_view);
        let mut choose = None;
        let mut toggle_day = None;
        let versions_view = self.restore.versions_view;
        let open_day = self.restore.open_day;
        section(ui, p, "Date", |ui, card| {
            let hint = if versions_view && !watched.is_empty() {
                format!("Only the dates where {watched} changed.")
            } else {
                "Days lists every date. Versions lists only changes to what you are viewing.".into()
            };
            card.row(ui, "Show", &hint, 200.0, |ui| {
                segmented(ui, p, &["Days", "Versions"], &mut view, true);
            });
            card.block(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("backitup-dates")
                    .max_height(220.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (day, points) in days.iter().rev() {
                            let label = day.format("%a %d %b %Y").to_string();
                            if versions_view {
                                for point in points.iter().rev() {
                                    let label = format!(
                                        "{label}  {}",
                                        local(point.time_ms).format("%H:%M")
                                    );
                                    if point_row(ui, p, &label, point, point.id == selected) {
                                        choose = Some(point.id);
                                    }
                                }
                                continue;
                            }
                            let last = &points[points.len() - 1];
                            let inside = points.iter().any(|point| point.id == selected);
                            if points.len() == 1 {
                                if point_row(ui, p, &label, last, inside) {
                                    choose = Some(last.id);
                                }
                                continue;
                            }
                            let label = format!("{label}  ({} times)", points.len());
                            if point_row(ui, p, &label, last, inside) {
                                toggle_day = Some(*day);
                            }
                            if open_day == Some(*day) {
                                for point in points.iter().rev() {
                                    let label = format!(
                                        "      {}",
                                        local(point.time_ms).format("%H:%M")
                                    );
                                    if point_row(ui, p, &label, point, point.id == selected) {
                                        choose = Some(point.id);
                                    }
                                }
                            }
                        }
                    });
            });
        });
        if let Some(day) = toggle_day {
            self.restore.open_day = (self.restore.open_day != Some(day)).then_some(day);
        }
        if (view == 1) != self.restore.versions_view {
            self.restore.versions_view = view == 1;
            if view == 1 {
                let folder = self.restore.folder.clone();
                self.watch(folder);
            }
        }
        if let Some(id) = choose {
            let watched = self
                .restore
                .loaded
                .as_ref()
                .and_then(|loaded| loaded.versions.as_ref())
                .map(|(path, _)| path.clone());
            self.load_restore(At::Point(id), watched);
        }
    }

    /// List the dates where `path` changed. The whole backup changes at
    /// every date, so the top needs no list.
    fn watch(&mut self, path: String) {
        let Some(point) = self.restore.loaded.as_ref().map(|loaded| loaded.point) else {
            return;
        };
        if path.is_empty() {
            if let Some(loaded) = &mut self.restore.loaded {
                loaded.versions = None;
            }
        } else {
            self.load_restore(At::Point(point), Some(path));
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
        let mut open = None;
        let mut history = None;
        let mut up = false;
        let versions_view = self.restore.versions_view;
        section(ui, p, "Files", |ui, card| {
            card.block(ui, |ui| {
                let width = ui.available_width();
                let hint = "Search by name";
                text_input(ui, p, &mut self.restore.search, hint, width, false);
            });
            if search.is_empty() && !folder.is_empty() {
                let width = button_width(ui, "Up", None);
                card.row(ui, &folder, "", width, |ui| {
                    up = button(ui, p, "Up", None, ButtonKind::Quiet, true).clicked();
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
                    format!("{}  ·  {}", plural(row.files, "file"), format_bytes(row.size))
                } else {
                    format_bytes(row.size)
                };
                if let Some(since) = row.old_since {
                    detail.push_str(&format!(
                        "  ·  kept from {}, it couldn't be read after",
                        local(since).format("%d %b %Y")
                    ));
                }
                let mut labels = Vec::new();
                if row.folder {
                    labels.push("Open");
                }
                if versions_view {
                    labels.push("Changes");
                }
                let mut width = 40.0;
                for label in &labels {
                    width += button_width(ui, label, None) + 8.0;
                }
                let icon = if row.folder {
                    Icon::Folder
                } else {
                    Icon::File
                };
                let color = p.text_muted;
                card.item(
                    ui,
                    (icon, color),
                    &row.name,
                    &detail,
                    p.text_faint,
                    width,
                    |ui| {
                        let mut on = self.restore.ticked.contains(&row.path);
                        if toggle_switch(ui, p, &mut on, true).changed() {
                            if on {
                                self.restore.ticked.insert(row.path.clone());
                            } else {
                                self.restore.ticked.remove(&row.path);
                            }
                        }
                        for label in labels.iter().rev() {
                            let kind = ButtonKind::Quiet;
                            if button(ui, p, label, None, kind, true).clicked() {
                                if *label == "Open" {
                                    open = Some(row.path.clone());
                                } else {
                                    history = Some(row.path.clone());
                                }
                            }
                        }
                    },
                );
            }
            if more {
                let hint = "Search, or open a folder, to see the rest.";
                card.row(ui, "More not shown", hint, 0.0, |_| {});
            }
        });
        if up {
            open = Some(
                folder
                    .rsplit_once('/')
                    .map_or_else(String::new, |(parent, _)| parent.to_string()),
            );
        }
        if let Some(folder) = open {
            self.restore.folder = folder.clone();
            self.restore.search.clear();
            if versions_view {
                self.watch(folder);
            }
        }
        if let Some(path) = history {
            self.watch(path);
        }
    }

    fn restore_to(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(loaded) = &self.restore.loaded else {
            return;
        };
        let own = loaded.own;
        let idle = !self.is_busy() && self.restore.loading.is_none();
        let ticked = self.restore.ticked.len();
        let mut browse = false;
        let mut go = false;
        let mut check = false;
        let mut forget = false;
        let mut place = usize::from(self.restore.original);
        section(ui, p, "Restore to", |ui, card| {
            if own {
                let hint = "Original place puts each file back where it was.";
                card.row(ui, "Place", hint, 264.0, |ui| {
                    segmented(ui, p, &["A folder", "Original place"], &mut place, true);
                });
            }
            if place == 0 {
                card.field(ui, "Folder", "Where the files are put.", |ui| {
                    browse = input_with_button(
                        ui,
                        p,
                        &mut self.restore_dest_draft,
                        "Where the files go",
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
            card.block(ui, |ui| {
                right_panel(ui, CONTROL, Align::Center, |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let label = if ticked == 0 {
                        "Restore everything".to_string()
                    } else {
                        format!("Restore {}", plural(ticked, "item"))
                    };
                    let ready = idle
                        && (place == 1 || !self.restore_dest_draft.trim().is_empty());
                    let kind = ButtonKind::Primary;
                    go = button(ui, p, &label, Some(Icon::Download), kind, ready).clicked();
                    let kind = ButtonKind::Secondary;
                    check = button(ui, p, "Check backup", Some(Icon::Shield), kind, idle).clicked();
                    if own && ticked > 0 {
                        let kind = ButtonKind::Danger;
                        forget =
                            button(ui, p, "Delete from all dates", None, kind, idle).clicked();
                    }
                });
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
            self.spawn_restore();
        }
        if check {
            self.spawn_check();
        }
        if forget {
            let paths = self.ticked_originals();
            if !paths.is_empty() {
                self.confirm = Some(ConfirmAction::DeleteEverywhere { paths });
            }
        }
    }

    /// Where on this PC the ticked rows were.
    pub(super) fn ticked_originals(&self) -> Vec<String> {
        let Some(loaded) = &self.restore.loaded else {
            return Vec::new();
        };
        let mut originals = BTreeSet::new();
        for ticked in &self.restore.ticked {
            let inside = format!("{ticked}/");
            let found = loaded
                .items
                .iter()
                .find(|item| item.path == *ticked || item.path.starts_with(&inside));
            let Some(item) = found else {
                continue;
            };
            // A folder known only by what is in it: cut the rest off.
            let below = item.path[ticked.len()..].matches('/').count();
            let mut original = Path::new(&item.original);
            for _ in 0..below {
                original = original.parent().unwrap_or(original);
            }
            originals.insert(original.to_string_lossy().to_string());
        }
        originals.into_iter().collect()
    }

    /// The plan whose own backup is open.
    pub(super) fn service_for_open_backup(&self) -> Option<AppService> {
        let path = &self.restore.loaded.as_ref()?.path;
        self.snapshot.plans.iter().find_map(|plan| {
            let service = self.service.for_plan(plan.id).ok()?;
            let theirs = service.backup_file().ok()??;
            (theirs == *path).then_some(service)
        })
    }

    pub(super) fn spawn_restore(&mut self) {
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
        let options = RestoreOptions {
            point: loaded.point,
            paths: self.restore.ticked.iter().cloned().collect(),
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
        let Some(path) = self.restore.loaded.as_ref().map(|loaded| loaded.path.clone()) else {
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
                self.service
                    .log_error("restore", &format!("{name}: {why}"));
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

/// A date to pick, with how much it holds.
fn point_row(ui: &mut Ui, p: &Palette, label: &str, point: &Point, selected: bool) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    if selected || response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.surface_hover);
    }
    let color = if selected { p.accent } else { p.text };
    ui.painter().text(
        rect.left_center() + Vec2::new(8.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        theme::medium(12.5),
        color,
    );
    ui.painter().text(
        rect.right_center() - Vec2::new(8.0, 0.0),
        Align2::RIGHT_CENTER,
        format!(
            "{}  ·  {}",
            plural(point.files as usize, "file"),
            format_bytes(point.bytes)
        ),
        theme::regular(12.0),
        p.text_muted,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    response.clicked()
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
            inside.iter().map(|row| row.path.as_str()).collect::<Vec<_>>(),
            ["docs/sub", "docs/b.txt"]
        );
        assert_eq!(matching(&items, "C.TXT")[0].path, "docs/sub/c.txt");
    }
}

#[cfg(test)]
impl RestoreState {
    pub(super) fn opening(&self) -> bool {
        self.loading.is_some()
    }
}
