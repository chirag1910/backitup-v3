//! The Size tab of the Files page: what the next backup would take in, largest
//! first, so the big things can be left out before running it.

use super::*;
use crate::widgets::{button, icon_button, progress_bar, section, ButtonKind, CONTROL};
use backitup_service::{SizeFolder, SizeItem, SizeReport};
use std::sync::atomic::AtomicU64;

/// What a report was made from. When this changes, it is out of date.
type Basis = (Vec<String>, Vec<String>, bool);

struct Running {
    control: Arc<JobControl>,
    files: Arc<AtomicU64>,
    result: mpsc::Receiver<std::result::Result<SizeReport, String>>,
}

/// Counting that nobody waits for any more is stopped.
impl Drop for Running {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

#[derive(Default)]
pub(super) struct Sizes {
    running: Option<Running>,
    basis: Option<Basis>,
    pub(super) report: Option<std::result::Result<SizeReport, String>>,
    /// The folder now listed; none for the selected items themselves.
    at: Option<PathBuf>,
}

impl Sizes {
    pub(super) fn poll(&mut self) {
        let Some(running) = &self.running else {
            return;
        };
        match running.result.try_recv() {
            Ok(result) => self.report = Some(result),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.report = Some(Err("The files couldn't be counted.".into()));
            }
        }
        self.running = None;
    }

    fn start(&mut self, ctx: &Context, service: AppService, basis: Basis) {
        self.running = None;
        let control = Arc::new(JobControl::new());
        let files = Arc::new(AtomicU64::new(0));
        let (tx, result) = mpsc::channel();
        let (ctx, worker, counted) = (ctx.clone(), Arc::clone(&control), Arc::clone(&files));
        let gitignore = basis.2;
        std::thread::spawn(move || {
            let report = service
                .measure_sources(gitignore, &worker, &mut |files, _| {
                    counted.store(files, Ordering::Relaxed);
                })
                .map_err(|err| err.to_string());
            let _ = tx.send(report);
            ctx.request_repaint();
        });
        self.basis = Some(basis);
        self.running = Some(Running {
            control,
            files,
            result,
        });
    }
}

fn summary(item: &SizeItem, total: u64) -> String {
    let share = if total == 0 {
        0
    } else {
        (item.bytes as f64 / total as f64 * 100.0).round() as u64
    };
    let size = format_bytes(item.bytes);
    if item.folder {
        let files = plural(item.files as usize, "file");
        format!("{size}  ·  {share}%  ·  {files}")
    } else {
        format!("{size}  ·  {share}%")
    }
}

impl BackitupApp {
    pub(super) fn size_section(&mut self, ui: &mut Ui, p: &Palette, idle: bool) {
        let basis = (
            self.snapshot.sources.clone(),
            self.snapshot.exclusions.clone(),
            self.backup_draft.respect_gitignore,
        );
        if self.sizes.basis.as_ref() != Some(&basis) {
            self.sizes
                .start(ui.ctx(), self.service.clone(), basis.clone());
        }
        let counting = self
            .sizes
            .running
            .as_ref()
            .map(|running| running.files.load(Ordering::Relaxed));
        if counting.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        let mut again = false;
        let mut go: Option<Option<PathBuf>> = None;
        let mut leave_out = None;
        let report = self.sizes.report.as_ref();
        let at = self.sizes.at.clone();
        section(ui, p, "", |ui, card| {
            if let Some(files) = counting {
                card.block(ui, |ui| {
                    let text = format!("Counting…  {}", plural(files as usize, "file"));
                    ui.label(
                        egui::RichText::new(text)
                            .font(theme::regular(12.0))
                            .color(p.text_muted),
                    );
                    ui.add_space(8.0);
                    progress_bar(ui, p, None, p.accent);
                });
            }
            let report = match report {
                Some(Ok(report)) => report,
                Some(Err(error)) => {
                    card.item(
                        ui,
                        (Icon::Alert, p.danger),
                        "Couldn't work out the size",
                        &friendly(error),
                        p.danger,
                        96.0,
                        |ui| {
                            let kind = ButtonKind::Secondary;
                            again = button(ui, p, "Try again", None, kind, true).clicked();
                        },
                    );
                    return;
                }
                None => return,
            };

            // A folder that has since been left out is no longer in the report.
            let open: Option<(&PathBuf, &SizeFolder)> = at
                .as_ref()
                .and_then(|path| report.folders.get_key_value(path));
            let (folder, total) = match open {
                Some((path, folder)) => {
                    let bytes =
                        folder.items.iter().map(|item| item.bytes).sum::<u64>() + folder.rest_bytes;
                    let parent = path
                        .parent()
                        .filter(|parent| report.folders.contains_key(*parent))
                        .map(Path::to_path_buf);
                    card.item(
                        ui,
                        (Icon::Folder, p.text_muted),
                        &path.to_string_lossy(),
                        &format_bytes(bytes),
                        p.text_muted,
                        64.0,
                        |ui| {
                            let kind = ButtonKind::Secondary;
                            if button(ui, p, "Back", None, kind, true).clicked() {
                                go = Some(parent);
                            }
                        },
                    );
                    (folder, bytes)
                }
                None => {
                    let unread = match report.unread {
                        0 => String::new(),
                        count => format!("  ·  {} not counted", plural(count as usize, "item")),
                    };
                    card.item(
                        ui,
                        (Icon::Archive, p.text_muted),
                        &format!(
                            "{} in {}",
                            format_bytes(report.bytes),
                            plural(report.files as usize, "file")
                        ),
                        &format!("Before compression{unread}"),
                        p.text_muted,
                        CONTROL,
                        |_| {},
                    );
                    (&report.top, report.bytes)
                }
            };

            for item in &folder.items {
                let name = item
                    .path
                    .file_name()
                    .unwrap_or(item.path.as_os_str())
                    .to_string_lossy();
                let icon = if item.folder {
                    Icon::Folder
                } else {
                    Icon::File
                };
                card.item(
                    ui,
                    (icon, p.text_muted),
                    &name,
                    &summary(item, total),
                    p.text_muted,
                    2.0 * CONTROL + 8.0,
                    |ui| {
                        // Laid out from the right.
                        if report.folders.contains_key(&item.path) {
                            let tip = "Look inside";
                            if icon_button(ui, p, Icon::ChevronRight, tip, true).clicked() {
                                go = Some(Some(item.path.clone()));
                            }
                        } else {
                            ui.add_space(CONTROL + 8.0);
                        }
                        // A selected item is removed from Included instead.
                        if open.is_some()
                            && icon_button(ui, p, Icon::X, "Leave this out", idle).clicked()
                        {
                            leave_out = Some(item.path.clone());
                        }
                    },
                );
            }
            if folder.rest > 0 {
                card.block(ui, |ui| {
                    let text = format!(
                        "and {} smaller, {} in all",
                        folder.rest,
                        format_bytes(folder.rest_bytes)
                    );
                    ui.label(
                        egui::RichText::new(text)
                            .font(theme::regular(12.0))
                            .color(p.text_muted),
                    );
                });
            }
        });

        if let Some(path) = go {
            self.sizes.at = path;
        }
        if again {
            self.sizes.basis = None;
        }
        if let Some(path) = leave_out {
            self.add_excluded_paths(vec![path]);
        }
    }
}
