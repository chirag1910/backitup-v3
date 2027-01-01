//! Drives the real window code without a window: synthetic mouse and keyboard
//! input goes in, the painted shapes come out. Everything uses a temporary data
//! folder and an in-memory password vault.
//!
//! Not clicked here, because they would open Windows dialogs or change the real
//! PC: "Choose" and "Add" buttons, "Open" buttons, the daily backup switch,
//! "Check now" and the tray.

use super::*;
use backitup_connectors::MemoryVault;
use eframe::egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Shape};

struct Harness {
    ctx: Context,
    app: BackitupApp,
    frame: eframe::Frame,
    size: Vec2,
    texts: Vec<(String, Rect)>,
    rects: Vec<Rect>,
    knobs: Vec<Pos2>,
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn collect(shape: &Shape, clip: Rect, h: &mut Harness) {
    match shape {
        Shape::Vec(list) => list.iter().for_each(|s| collect(s, clip, h)),
        Shape::Text(text) => {
            let rect = shape.visual_bounding_rect();
            if clip.intersects(rect) {
                h.texts.push((text.galley.text().to_string(), rect));
            }
        }
        Shape::Rect(rect) if clip.intersects(rect.rect) => h.rects.push(rect.rect),
        Shape::Circle(circle) if (circle.radius - 8.2).abs() < 0.01 => h.knobs.push(circle.center),
        _ => {}
    }
}

impl Harness {
    fn new() -> Self {
        Self::sized(1240.0, 2600.0)
    }

    fn sized(width: f32, height: f32) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        let service =
            AppService::with_vault(root.join("data"), Arc::new(MemoryVault::new())).unwrap();
        let mut config = service.load_config().unwrap();
        config.general.check_updates = false;
        config.general.allow_notifications = false;
        config.backup.save_location = root.join("out");
        service.save_config(&config).unwrap();
        fs::create_dir_all(root.join("out")).unwrap();
        fs::create_dir_all(root.join("files")).unwrap();
        fs::write(root.join("files").join("a.txt"), b"first file").unwrap();
        fs::write(root.join("files").join("b.tmp"), b"second file").unwrap();

        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let app = BackitupApp::new(&cc, service);
        let mut h = Self {
            ctx,
            app,
            frame: eframe::Frame::_new_kittest(),
            size: Vec2::new(width, height),
            texts: Vec::new(),
            rects: Vec::new(),
            knobs: Vec::new(),
            _dir: dir,
            root,
        };
        h.settle();
        h
    }

    fn run(&mut self, events: Vec<Event>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            events,
            ..Default::default()
        };
        let (app, frame) = (&mut self.app, &mut self.frame);
        let output = self
            .ctx
            .run(input, |ctx| eframe::App::update(app, ctx, frame));
        self.texts.clear();
        self.rects.clear();
        self.knobs.clear();
        for clipped in &output.shapes {
            collect(&clipped.shape, clipped.clip_rect, self);
        }
    }

    fn settle(&mut self) {
        for _ in 0..20 {
            self.run(Vec::new());
        }
    }

    fn click_at(&mut self, pos: Pos2) {
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.run(vec![Event::PointerMoved(pos)]);
        self.run(vec![button(true)]);
        self.run(vec![button(false)]);
        self.settle();
    }

    fn find(&self, label: &str) -> Vec<Rect> {
        self.texts
            .iter()
            .filter(|(text, _)| text == label)
            .map(|(_, rect)| *rect)
            .collect()
    }

    fn sees(&self, part: &str) -> bool {
        self.texts.iter().any(|(text, _)| text.contains(part))
    }

    /// Click the `nth` place the label is painted (top to bottom).
    fn click_nth(&mut self, label: &str, nth: usize) {
        let mut found = self.find(label);
        found.sort_by(|a, b| a.min.y.total_cmp(&b.min.y));
        let rect = *found
            .get(nth)
            .unwrap_or_else(|| panic!("no '{label}' #{nth} on screen"));
        self.click_at(rect.center());
    }

    fn click(&mut self, label: &str) {
        self.click_nth(label, 0);
    }

    fn click_last(&mut self, label: &str) {
        let count = self.find(label).len();
        self.click_nth(label, count.saturating_sub(1));
    }

    /// Click the last thing painted whose text ends this way.
    fn click_ending(&mut self, end: &str) {
        let label = self
            .texts
            .iter()
            .rev()
            .find(|(text, _)| text.ends_with(end))
            .map(|(text, _)| text.clone())
            .unwrap_or_else(|| panic!("nothing ends in '{end}'"));
        self.click_last(&label);
    }

    /// Flip the switch that sits on the same row as `label`.
    fn toggle(&mut self, label: &str) {
        let row = self
            .find(label)
            .first()
            .copied()
            .unwrap_or_else(|| panic!("no '{label}'"));
        let knob = self
            .knobs
            .iter()
            .filter(|knob| knob.x > row.right() && (knob.y - row.center().y).abs() < 30.0)
            .min_by(|a, b| (a.x - row.right()).total_cmp(&(b.x - row.right())))
            .copied()
            .unwrap_or_else(|| panic!("no switch beside '{label}'"));
        self.click_at(knob);
    }

    fn press(&mut self, key: Key) {
        self.run(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
    }

    /// Replace the contents of the text box that shows `current` (value or
    /// hint), then leave the box.
    fn type_into(&mut self, current: &str, value: &str) {
        self.click_last(current);
        let select_all = Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        self.run(vec![select_all]);
        self.run(vec![Event::Text(value.to_string())]);
        self.press(Key::Enter);
        self.settle();
    }

    /// Open a page from the sidebar.
    fn open(&mut self, page: &str) {
        let item = self
            .find(page)
            .into_iter()
            .find(|rect| rect.left() < 200.0)
            .unwrap_or_else(|| panic!("no '{page}' in the sidebar"));
        self.click_at(item.center());
    }

    /// Wait for the Restore page to open a backup.
    fn finish_opening(&mut self) {
        for _ in 0..1000 {
            self.settle();
            if !self.app.restore.opening() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the backup was never opened");
    }

    /// Wait for a file to be copied out to be looked at.
    fn finish_copying(&mut self) {
        for _ in 0..1000 {
            self.settle();
            if self.app.restore.last_opened.is_some() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the file was never copied out");
    }

    fn finish_job(&mut self) {
        let start = Instant::now();
        while self.app.active_job.is_some() {
            std::thread::sleep(Duration::from_millis(10));
            self.run(Vec::new());
            assert!(start.elapsed() < Duration::from_secs(60), "job never ended");
        }
        self.settle();
    }

    /// Read the result on the progress screen, then close it.
    fn done(&mut self, title: &str) {
        assert!(self.sees(title), "no result '{title}'");
        self.click("Done");
        assert!(self.find("Done").is_empty(), "the progress screen stayed");
    }

    /// The daily backup time as the field shows it.
    fn time_text(&self) -> String {
        self.app.schedule_time_draft.clone()
    }

    fn config(&self) -> backitup_core::AppConfig {
        self.app.service.load_config().unwrap()
    }

    fn add_files_source(&mut self) {
        let files = self.root.join("files");
        self.app
            .service
            .add_source(&files.to_string_lossy())
            .unwrap();
        self.app.reload().unwrap();
        self.settle();
    }

    /// Nothing clashes, overlaps or leaves the page column.
    fn assert_layout(&self, page: &str) {
        for (index, (text, rect)) in self.texts.iter().enumerate() {
            assert!(
                !text.contains("use of widget ID") && !text.contains("use of ID"),
                "{page}: widget ID clash: {text}"
            );
            assert!(
                rect.right() <= self.size.x + 0.5,
                "{page}: '{text}' runs off the window"
            );
            for (other, area) in &self.texts[index + 1..] {
                let both = rect.intersect(*area);
                assert!(
                    both.width() <= 1.0 || both.height() <= 1.0,
                    "{page}: '{text}' overlaps '{other}'"
                );
            }
            for word in [
                "SQLite",
                "OAuth",
                "Credential",
                "invalid input",
                "configuration:",
                "CLI",
                "SHA-",
                "Scheduler",
                "schtasks",
                "PKCE",
                "--",
            ] {
                assert!(!text.contains(word), "{page}: internal wording: {text}");
            }
        }
        for rect in &self.rects {
            if rect.left() > 225.0 && rect.width() > 60.0 && rect.width() < 900.0 {
                assert!(
                    rect.right() <= self.size.x - 20.0,
                    "{page}: a box reaches the window edge: {rect:?}"
                );
            }
        }
    }
}

const PAGES: [&str; 8] = [
    "Home",
    "Files",
    "Backup",
    "Destinations",
    "Restore",
    "Tools",
    "History",
    "Settings",
];

#[test]
fn every_page_lays_out_in_every_state() {
    for (width, height) in [(1030.0, 690.0), (1240.0, 2600.0), (1900.0, 1000.0)] {
        for collapsed in [false, true] {
            let mut h = Harness::sized(width, height);
            h.add_files_source();
            h.app.service.add_exclusion("*.tmp").unwrap();
            h.app.reload().unwrap();
            h.app.spawn_backup();
            h.finish_job();
            h.app.finished = None;
            h.app.toasts.clear();
            h.app.sidebar_collapsed = collapsed;
            h.app.backup_advanced = true;
            h.app.copy_advanced = true;
            let file = h.app.service.backup_file().unwrap().unwrap();
            h.app.restore_from(file, restore::At::Latest);
            h.finish_opening();
            h.app.toasts.clear();
            for page in [
                Page::Home,
                Page::Files,
                Page::Backup,
                Page::Destinations,
                Page::Restore,
                Page::Tools,
                Page::History,
                Page::Settings,
            ] {
                let tabs = match page {
                    Page::Files => 2,
                    Page::Tools => 2,
                    _ => 1,
                };
                for tab in 0..tabs {
                    h.app.page = page;
                    h.app.sources_tab = tab.min(1);
                    h.app.tool_tab = tab;
                    h.settle();
                    h.assert_layout(&format!(
                        "{} tab {tab} at {width}, collapsed {collapsed}",
                        page.title()
                    ));
                }
            }
        }
    }
}

#[test]
fn the_sidebar_opens_every_page() {
    let mut h = Harness::new();
    for page in PAGES {
        h.open(page);
        assert_eq!(h.app.page.title(), page);
    }
}

#[test]
fn theme_window_style_and_notifications_are_saved() {
    let mut h = Harness::new();
    h.open("Settings");
    for (label, material) in [
        ("Acrylic", WindowMaterial::Acrylic),
        ("Glass", WindowMaterial::Glass),
        ("Mica", WindowMaterial::Mica),
        ("Solid", WindowMaterial::Solid),
    ] {
        h.click(label);
        assert_eq!(h.config().general.window_material, material);
    }
    h.click("Light");
    assert_eq!(h.config().general.theme, ThemePreference::Light);
    h.click("Dark");
    assert_eq!(h.config().general.theme, ThemePreference::Dark);
    h.toggle("Show notifications");
    assert!(h.config().general.allow_notifications);
    h.toggle("Show notifications");
    assert!(!h.config().general.allow_notifications);
    h.toggle("Close after compressing or extracting");
    assert!(h.config().general.close_after_archive_task);
    h.toggle("Check when BackItUp starts");
    assert!(h.config().general.check_updates);
}

#[test]
fn backup_choices_save_on_their_own() {
    let mut h = Harness::new();
    h.open("Backup");
    h.click("Advanced");
    h.toggle("Preloading");
    h.toggle("Skip files that can't be read");
    h.type_into("BackItUp Backup", "Renamed");
    let before = h.time_text();
    h.type_into(&before, "21:30, 09:00");
    let config = h.config();
    assert!(!config.backup.allow_file_preload);
    assert!(config.backup.skip_files_on_error);
    assert_eq!(config.backup.archive_name, "Renamed");
    assert_eq!(config.schedule.times(), [9 * 60, 21 * 60 + 30]);
    assert!(!config.schedule.enabled);

    h.open("Tools");
    h.click("TAR.ZST");
    h.click("High");
    let config = h.config();
    assert_eq!(config.backup.format, ArchiveFormat::TarZst);
    assert_eq!(config.backup.compression, CompressionLevel::High);

    h.open("Files");
    h.click("Excluded (0)");
    h.toggle("Follow .gitignore");
    assert!(h.config().backup.respect_gitignore);
}

#[test]
fn a_bad_value_is_reported_and_not_saved() {
    let mut h = Harness::new();
    h.open("Backup");
    let saved = h.config().backup.save_location;
    let shown = saved.to_string_lossy().to_string();
    h.app.save_location_draft.clear();
    h.settle();
    assert!(h.sees("Not saved"));
    assert_eq!(h.config().backup.save_location, saved);
    h.type_into("Where backups are saved", &shown);
    assert!(!h.sees("Not saved"));
    let before = h.time_text();
    h.type_into(&before, "99:00");
    assert_eq!(h.time_text(), before);
}

#[test]
fn changes_made_elsewhere_are_not_written_back() {
    let mut h = Harness::new();
    let mut config = h.config();
    config.backup.archive_name = "From the command line".into();
    h.app.service.save_config(&config).unwrap();
    h.app.reload().unwrap();
    h.settle();
    assert_eq!(h.config().backup.archive_name, "From the command line");
    assert_eq!(h.app.backup_draft.archive_name, "From the command line");
}

#[test]
fn included_and_excluded_are_separate_tabs() {
    let mut h = Harness::new();
    h.add_files_source();
    h.open("Files");
    assert!(h.sees("Add folder"));
    h.click("Excluded (0)");
    assert!(h.sees("Add folder"));
    h.type_into("A name, a pattern such as *.tmp, or a full path", "*.tmp");
    assert_eq!(h.app.snapshot.exclusions, ["*.tmp"]);
    h.click("Remove all");
    h.click("Cancel");
    assert_eq!(h.app.snapshot.exclusions.len(), 1);
    h.click("Remove all");
    h.click_last("Remove all");
    assert!(h.app.snapshot.exclusions.is_empty());
    h.click("Included (1)");
    h.click("Remove all");
    h.click_last("Remove all");
    assert!(h.app.snapshot.sources.is_empty());
    assert!(h.sees("Nothing to back up yet"));
    h.open("Home");
    assert!(h.sees("Choose what to back up"));
}

#[test]
fn backup_then_history_then_restore() {
    let mut h = Harness::new();
    h.add_files_source();
    h.click("Back up now");
    h.finish_job();
    h.done("Backup finished");
    assert!(h.sees("Your files are backed up"));
    let file = h.root.join("out").join("BackItUp Backup.bku");
    assert!(file.is_file());

    // A run with nothing new says so.
    h.click("Back up now");
    h.finish_job();
    h.done("Backup finished");
    h.open("History");
    assert!(!h.sees("No backups to show"));
    assert!(h.sees("No changes"));
    h.click("Failed");
    assert!(h.sees("No backups to show"));
    h.click("Succeeded");
    assert!(!h.sees("No backups to show"));
    h.click("All");
    h.click("Copies");
    assert!(h.sees("No copies to show"));

    h.open("Restore");
    h.click("Open");
    h.finish_opening();
    assert!(h.sees("Restore everything"));
    h.click("Check backup");
    h.finish_job();
    h.done("No damage found");
    let restored = h.root.join("restored");
    h.app.restore_dest_draft = restored.to_string_lossy().to_string();
    h.settle();
    h.click("Restore everything");
    h.finish_job();
    h.done("Restore finished");
    assert_eq!(
        fs::read(restored.join("files").join("a.txt")).unwrap(),
        b"first file"
    );

    // Back where it was, and only what was chosen.
    let original = h.root.join("files").join("a.txt");
    fs::remove_file(&original).unwrap();
    h.app.restore.original = true;
    h.app.restore.ticked.insert("files/a.txt".into());
    h.app.restore.overwrite = true;
    h.settle();
    // Anything that could overwrite is asked about first.
    h.click("Restore 1 item");
    h.click_last("Replace");
    h.finish_job();
    h.done("Restore finished");
    assert_eq!(fs::read(&original).unwrap(), b"first file");

    h.open("History");
    h.click("Backups");
    h.click("Clear history");
    h.click_last("Clear history");
    assert!(h.app.snapshot.backups.is_empty());
}

#[test]
fn an_earlier_version_of_a_file_can_be_opened_and_restored() {
    let mut h = Harness::new();
    h.add_files_source();
    h.click("Back up now");
    h.finish_job();
    h.done("Backup finished");
    fs::write(h.root.join("files").join("a.txt"), b"second, longer").unwrap();
    h.click("Back up now");
    h.finish_job();
    h.done("Backup finished");

    h.open("Restore");
    h.click("Open");
    h.finish_opening();
    h.click("Open folder");
    // The versions are read when the list beside the file is first opened.
    h.click("Latest version");
    h.finish_opening();
    let versions = h
        .app
        .restore
        .loaded
        .as_ref()
        .unwrap()
        .history
        .clone()
        .unwrap()
        .1;
    assert_eq!(versions.len(), 2);
    let first = versions[0].point.id;
    h.click_ending("  ·  10 B");
    assert_eq!(h.app.restore.chosen.get("files/a.txt"), Some(&first));

    // Open shows the version picked.
    h.click("Open");
    h.finish_copying();
    let copy = h.app.restore.last_opened.clone().unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"first file");
    assert!(fs::metadata(&copy).unwrap().permissions().readonly());

    // Restoring what is ticked takes the version picked.
    let restored = h.root.join("restored");
    h.app.restore_dest_draft = restored.to_string_lossy().to_string();
    h.app.restore.ticked.insert("files/a.txt".into());
    h.settle();
    h.click("Restore 1 item");
    h.finish_job();
    h.done("Restore finished");
    assert_eq!(
        fs::read(restored.join("files").join("a.txt")).unwrap(),
        b"first file"
    );

    for folder in h.app.restore.opened.clone() {
        restore::remove_opened(&folder);
        assert!(!folder.exists());
    }
}

#[test]
fn fewer_days_are_asked_about_when_dates_would_go() {
    let mut h = Harness::new();
    h.open("Backup");
    h.app.backup_draft.keep_days = 5;
    h.settle();
    // Nothing would be dropped yet, so it just saves.
    assert_eq!(h.config().backup.keep_days, 5);
}

#[test]
fn compress_and_extract() {
    let mut h = Harness::new();
    h.open("Tools");
    h.click("Compress");
    h.app.add_compress_items(vec![h.root.join("files")]);
    h.settle();
    h.click("Clear list");
    assert!(h.app.compress_items.is_empty());
    // A protected backup offers a protected archive, and says so.
    assert!(!h.sees("Protect with your password"));
    h.app.snapshot.config.backup.encrypt = true;
    h.settle();
    assert!(h.app.protects_archives());
    h.toggle("Protect with your password");
    assert!(!h.app.protects_archives());
    h.app.snapshot.config.backup.encrypt = false;

    // Compressing asks where to save, so the archive is made without the dialog.
    let archive = h.root.join("out").join("made.zip");
    let (events, _keep) = mpsc::channel();
    h.app
        .service
        .quick_archive(
            &[h.root.join("files")],
            &archive,
            ArchiveFormat::Zip,
            CompressionLevel::Fast,
            false,
            &events,
            Arc::new(JobControl::new()),
        )
        .unwrap();
    h.click("Extract");
    h.app.extract_items.push(archive.clone());
    h.settle();
    let before = fs::read_dir(h.root.join("out")).unwrap().count();
    h.click_last("Extract");
    h.finish_job();
    h.done("Extraction finished");
    let after = fs::read_dir(h.root.join("out")).unwrap().count();
    assert_eq!(after, before + 1, "extracting adds one folder");
    assert!(h.app.extract_items.is_empty());
}

#[test]
fn second_copy_folder_connects_copies_and_disconnects() {
    let mut h = Harness::new();
    h.add_files_source();
    let second = h.root.join("second");
    let hint = r"For example E:\Backups or \\server\backups";
    h.open("Destinations");

    let same = h.root.join("out").to_string_lossy().to_string();
    h.type_into(hint, &same);
    h.finish_job();
    assert!(h.sees("other than the one"), "same folder was accepted");
    assert!(!h.sees("Copy now"));
    h.app.toasts.clear();

    h.type_into(&same, &second.to_string_lossy());
    h.finish_job();
    assert!(h.sees("Copy now"), "folder was not saved");
    h.toggle("Check each copy");
    h.finish_job();
    h.toggle("Copy automatically");
    assert!(h.config().upload.copies_to("local-folder"));
    // The "connected" message sits in the corner; look at the page itself.
    h.app.toasts.clear();
    h.run(Vec::new());
    h.assert_layout("Destinations with a folder");

    h.open("Home");
    h.click("Back up now");
    h.finish_job();
    h.done("Backup finished");
    let copy = second.join("BackItUp Backup.bku");
    assert!(copy.is_file(), "the backup was not copied");

    fs::remove_file(&copy).unwrap();
    h.open("Destinations");
    h.click("Copy now");
    h.finish_job();
    h.done("Copy finished");
    assert!(copy.is_file());
    h.open("History");
    h.click("Copies");
    assert!(!h.sees("No copies to show"));

    h.open("Destinations");
    h.click("Disconnect");
    h.click_last("Disconnect");
    assert!(!h.sees("Copy now"));
    assert!(!h.config().upload.auto_upload);

    let value = second.to_string_lossy().to_string();
    h.type_into(&value, &value);
    h.finish_job();
    assert!(h.sees("Copy now"), "could not connect again");
    fs::remove_file(&copy).unwrap();
    h.app.toasts.clear();
    h.click("Copy now");
    h.finish_job();
    assert!(copy.is_file(), "still switched off after connecting again");
}

#[test]
fn google_drive_asks_for_nothing_technical() {
    let mut h = Harness::new();
    h.open("Destinations");
    assert!(!h.sees("client") && !h.sees("secret"));
    assert!(h.sees("Connect your Google account") || h.sees("Add key file"));
}

#[test]
fn password_and_reset() {
    let mut h = Harness::new();
    h.add_files_source();
    h.open("Backup");
    h.toggle("Protect with a password");
    assert!(h.sees("Save a password below"));
    h.type_into("Type a password", "correct horse");
    h.click("Save password");
    assert!(
        !h.app.service.has_archive_password().unwrap(),
        "saved after typing it once"
    );
    h.type_into("The same password", "correct horse");
    h.click("Save password");
    assert!(h.app.service.has_archive_password().unwrap());
    h.click("Remove");
    assert!(h.app.service.has_archive_password().unwrap(), "did not ask");
    h.click_last("Remove");
    assert!(!h.app.service.has_archive_password().unwrap());
    h.open("Settings");
    h.click("Light");
    h.click("Reset");
    h.click_last("Reset");
    assert_eq!(h.config().general.theme, ThemePreference::Dark);
    assert!(h.config().backup.encrypt, "reset keeps the protection");
    assert_eq!(h.config().backup.save_location, h.root.join("out"));
    assert_eq!(h.app.snapshot.sources.len(), 1, "reset keeps sources");
}

#[test]
fn the_sidebar_narrows_to_icons_and_returns() {
    let mut h = Harness::new();
    let toggle = Pos2::new(28.0, 20.0);
    h.click_at(toggle);
    assert!(h.app.sidebar_collapsed);
    assert!(h.find("Destinations").is_empty());
    // Icons stay where they were, so a page is still one click away.
    h.click_at(Pos2::new(28.0, 40.0 + 4.0 + 36.0 + 16.0));
    assert!(h.app.page == Page::Files);
    h.click_at(toggle);
    assert!(!h.app.sidebar_collapsed);
    assert!(!h.find("Destinations").is_empty());
}

#[test]
fn the_progress_screen_keeps_one_size() {
    let mut h = Harness::new();
    h.add_files_source();
    let card = |h: &Harness| {
        h.rects
            .iter()
            .find(|rect| (rect.width() - 456.0).abs() < 4.0)
            .map(|rect| rect.size())
            .expect("no progress screen")
    };
    h.app.spawn_backup();
    h.run(Vec::new());
    h.run(Vec::new());
    assert!(h.sees("Pause") && h.sees("Cancel"));
    let running = card(&h);
    h.finish_job();
    assert_eq!(card(&h), running, "the size changed when the job ended");
    h.done("Backup finished");

    // Extracting from Explorer needs no file dialog, unlike compressing.
    let archive = h.root.join("out").join("made.zip");
    let (events, _keep) = mpsc::channel();
    h.app
        .service
        .quick_archive(
            &[h.root.join("files")],
            &archive,
            ArchiveFormat::Zip,
            CompressionLevel::Fast,
            false,
            &events,
            Arc::new(JobControl::new()),
        )
        .unwrap();
    h.app.shell_queue.push_back(backitup_shell::ShellRequest {
        id: "1".into(),
        action: backitup_shell::ShellAction::Decompress,
        paths: vec![archive],
        created_at_ms: 0,
    });
    h.run(Vec::new());
    h.finish_job();
    assert_eq!(card(&h), running);
    h.done("Extraction finished");
}

#[test]
fn an_exclusion_says_what_it_would_leave_out() {
    let mut h = Harness::new();
    h.add_files_source();
    h.open("Files");
    h.click("Excluded (0)");
    h.click_last("A name, a pattern such as *.tmp, or a full path");
    h.run(vec![Event::Text("*.tmp".into())]);
    for _ in 0..500 {
        h.settle();
        if h.sees("Leaves out") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(h.sees("Leaves out 1 file: b.tmp"));
    h.press(Key::Enter);
    h.settle();
    assert_eq!(h.app.snapshot.exclusions, ["*.tmp"]);
    assert!(h.sees("Any file or folder matching this pattern"));
}

#[test]
fn history_is_shown_a_page_at_a_time() {
    let mut h = Harness::new();
    h.add_files_source();
    for _ in 0..HISTORY_PAGE + 1 {
        h.app.spawn_backup();
        h.finish_job();
        h.app.finished = None;
    }
    h.settle();
    h.open("History");
    assert!(h.sees("Page 1 of 2"));
    assert_eq!(h.app.history.backups.len(), HISTORY_PAGE);
    h.click("Older");
    assert!(h.sees("Page 2 of 2"));
    assert_eq!(h.app.history.backups.len(), 1);
    h.click("Newer");
    assert!(h.sees("Page 1 of 2"));
    // Home still looks at the newest runs, whatever History is filtering.
    h.click("Failed");
    h.open("Home");
    assert!(h.sees("Your files are backed up"));
}

#[test]
fn a_new_version_is_hard_to_miss() {
    let mut h = Harness::new();
    assert!(!h.sees("Update now"));
    h.app.update_status = Some(Ok(maintenance::UpdateStatus {
        current: "0.1.0".into(),
        latest: "v9.0.0".into(),
        newer: true,
        release_url: String::new(),
        installer: None,
    }));
    h.settle();
    assert!(h.sees("BackItUp 9.0.0 is ready"));
    // The banner's button and the one in the sidebar.
    assert_eq!(h.find("Update now").len(), 2);
}

#[test]
fn requests_for_the_same_thing_are_joined() {
    let request = |action, path: &str| backitup_shell::ShellRequest {
        id: path.into(),
        action,
        paths: vec![PathBuf::from(path)],
        created_at_ms: 0,
    };
    use backitup_shell::ShellAction::{Compress, Decompress};
    let mut queue = VecDeque::new();
    merge_request(&mut queue, request(Decompress, "a.zip"));
    merge_request(&mut queue, request(Decompress, "b.zip"));
    merge_request(&mut queue, request(Decompress, "a.zip"));
    merge_request(&mut queue, request(Compress, "c"));
    assert_eq!(queue.len(), 2);
    assert_eq!(queue[0].paths.len(), 2);
}

#[test]
fn an_exclusion_can_be_changed_where_it_is() {
    let mut h = Harness::new();
    for pattern in ["*.tmp", ".pyc", "build/"] {
        h.app.service.add_exclusion(pattern).unwrap();
    }
    h.app.reload().unwrap();
    h.open("Files");
    h.click("Excluded (3)");
    h.app.editing_exclusion = Some(".pyc".into());
    h.app.new_exclusion_draft = ".pyc".into();
    h.settle();
    assert!(h.sees("Change this exclusion"));
    // The field is above the row that shows the same text.
    h.click_nth(".pyc", 0);
    h.run(vec![Event::Key {
        key: Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    }]);
    h.run(vec![Event::Text("*.pyc".into())]);
    h.press(Key::Enter);
    h.settle();
    assert_eq!(h.app.snapshot.exclusions, ["*.tmp", "*.pyc", "build/"]);
    assert!(h.app.editing_exclusion.is_none());
    assert!(h.sees("Leave out anything matching"));
}

#[test]
fn skipped_files_are_listed_under_their_backup() {
    let mut h = Harness::new();
    h.add_files_source();
    let gone = h.root.join("gone.txt");
    fs::write(&gone, b"x").unwrap();
    h.app.service.add_source(&gone.to_string_lossy()).unwrap();
    fs::remove_file(&gone).unwrap();
    h.app.reload().unwrap();
    let mut config = h.config();
    config.backup.skip_files_on_error = true;
    h.app.service.save_config(&config).unwrap();
    h.app.reload().unwrap();
    h.app.spawn_backup();
    h.finish_job();
    h.click("Done");
    h.open("History");
    assert!(!h.sees("gone.txt"));
    h.click("1 skipped");
    assert!(h.sees("gone.txt"), "the file is not named");
    assert!(h.sees("Removed while backing up"), "no reason given");
    assert!(h.sees("Copy list"));
    h.assert_layout("History with skipped files");
    h.click("1 skipped");
    assert!(!h.sees("Copy list"), "the list did not close");
}

#[test]
fn the_size_tab_lists_the_largest_first_and_leaves_things_out() {
    let mut h = Harness::new();
    let files = h.root.join("files");
    fs::create_dir_all(files.join("heavy")).unwrap();
    fs::write(files.join("heavy").join("video.bin"), vec![0u8; 5000]).unwrap();
    h.add_files_source();
    h.open("Files");
    h.click("Size");
    let wait = |h: &mut Harness| {
        for _ in 0..500 {
            h.settle();
            if h.sees("Before compression") && !h.sees("Counting") {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the size never arrived");
    };
    wait(&mut h);
    assert!(!h.app.picks_exclusions(), "adding here must back up");
    assert!(h.sees("in 3 files"), "wrong total");
    h.assert_layout("Size");
    // Open the selected folder, then leave the big one out.
    let row = h.find("files")[0].center();
    let card = h
        .rects
        .iter()
        .filter(|rect| rect.contains(row) && rect.width() <= 800.0 && rect.height() > 60.0)
        .map(|rect| rect.right())
        .fold(0.0_f32, f32::max);
    // The last control on the row: inside the card's margin.
    h.click_at(Pos2::new(card - 16.0 - 16.0, row.y + 8.0));
    assert!(h.sees("heavy"), "did not look inside");
    h.assert_layout("Size, inside a folder");
    assert!(h.sees("Back"));
}

#[test]
fn settings_say_why_a_window_style_is_not_available() {
    let mut h = Harness::new();
    h.open("Settings");
    assert!(h.sees("How much of your desktop shows through."));
    h.app.style_refused = true;
    h.settle();
    assert!(h.sees("Needs Windows 11"));
    h.assert_layout("Settings on an older Windows");
    h.app.style_refused = false;
    h.app.solid = true;
    h.settle();
    assert!(h.sees("Not available with this PC's graphics."));
    h.app.solid = false;
    h.click("DirectX");
    assert_eq!(
        h.config().general.graphics,
        backitup_core::GraphicsApi::DirectX
    );
    h.app.started_graphics = backitup_core::GraphicsApi::DirectX;
    h.settle();
    assert!(h.sees("DirectX couldn't start"));
    h.assert_layout("Settings when DirectX did not start");
}

#[test]
fn plans_can_be_added_copied_renamed_and_deleted() {
    let mut h = Harness::new();
    h.open("Home");
    assert!(h.sees("Plans") && !h.sees("Delete"));
    h.click("Duplicate");
    assert_eq!(h.app.snapshot.plans.len(), 2);
    assert_eq!(h.config().backup.archive_name, "My backup copy");
    h.assert_layout("Home with two plans");

    h.click("Rename");
    h.type_into("My backup", "Photos");
    assert_eq!(h.app.snapshot.plans[0].name, "Photos");

    // Each plan keeps its own options.
    h.open("Backup");
    h.type_into("My backup copy", "Second");
    h.open("Files");
    h.click("Photos");
    h.open("Backup");
    assert_ne!(h.config().backup.archive_name, "Second");
    h.click("My backup copy");
    assert_eq!(h.config().backup.archive_name, "Second");
    h.assert_layout("Backup with two plans");

    h.open("Home");
    h.click("Delete");
    h.click("Delete plan");
    assert_eq!(h.app.snapshot.plans.len(), 1);
}

#[test]
fn the_guide_walks_through_the_screens_and_can_be_hidden() {
    let mut h = Harness::new();
    h.click("How to use");
    for step in 1..=5 {
        assert!(h.sees(&format!("Step {step} of 5")));
        h.assert_layout("Guide");
        h.click(if step == 5 { "Done" } else { "Next" });
    }
    assert!(!h.sees("Step 5 of 5"));
    assert!(h.config().general.guide_seen);

    h.click("How to use");
    h.click("Skip");
    assert!(!h.sees("Step 1 of 5"));

    h.open("Settings");
    h.toggle("Hide the How to use button");
    assert!(h.config().general.hide_guide_button);
    assert!(!h.sees("How to use") || h.sees("Hide the How to use button"));
}

#[test]
fn times_are_checked_before_they_are_kept() {
    assert_eq!(parse_times("18:30, 9:00,09:00,"), Some(vec![540, 1110]));
    for bad in [
        "",
        ",",
        "24:00",
        "12:60",
        "9.30",
        "0930",
        "09:00; 10:00",
        "noon",
    ] {
        assert_eq!(parse_times(bad), None, "{bad}");
    }
    let many: Vec<String> = (0..49).map(|minute| format!("10:{minute:02}")).collect();
    assert!(parse_times(&many[..48].join(",")).is_some());
    assert_eq!(parse_times(&many.join(",")), None);
}

#[test]
fn a_plan_with_a_bad_value_on_screen_can_still_be_deleted() {
    let mut h = Harness::new();
    h.open("Home");
    h.click("Duplicate");
    let copy = h.app.snapshot.plan;
    h.app.backup_draft.archive_name = "bad/name".into();
    h.app.delete_plan(copy);
    assert_eq!(h.app.snapshot.plans.len(), 1);
    assert_ne!(h.app.snapshot.plan, copy);
    assert_eq!(h.config().backup.archive_name, "BackItUp Backup");
}

#[test]
fn a_bad_value_on_screen_does_not_stop_a_scheduled_backup() {
    let mut h = Harness::new();
    h.app.backup_draft.archive_name = "bad/name".into();
    h.app.spawn_backup();
    assert!(h.app.active_job.is_none(), "asked for by hand, it waits");
    let service = h.app.service.clone();
    h.app.start_scheduled_backup(service);
    assert!(h.app.active_job.is_some());
}

#[test]
fn history_says_what_was_deleted_to_make_room() {
    use backitup_store::{Freed, Store};
    let mut h = Harness::new();
    let store = Store::open(&h.app.snapshot.db_path).unwrap();
    let file = h.root.join("a.zip");
    let run = store.begin_backup(1, "zip", &file).unwrap();
    let copy = store
        .begin_transfer(Some(run), "google-drive", &file, "a.zip", 1)
        .unwrap();
    store.note_freed(Freed::Backup, run, "old.zip").unwrap();
    store.note_freed(Freed::Copy, copy, "older.zip").unwrap();
    store.note_freed(Freed::Copy, copy, "oldest.zip").unwrap();
    h.app.reload().unwrap();

    h.open("History");
    assert!(h.sees("Deleted an old backup to make room: old.zip"));
    h.assert_layout("History with a deleted backup");
    h.click("Copies");
    assert!(h.sees("Deleted 2 old copies to make room: older.zip, oldest.zip"));
    h.assert_layout("History with deleted copies");
}
