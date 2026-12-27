//! Looking at a path can stall for many seconds (a network share that is away,
//! a sleeping drive), so lists ask a background thread instead of the disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathState {
    Folder,
    File,
    Missing,
}

#[derive(Default)]
pub(crate) struct Probe {
    /// `None` while the answer is on its way.
    known: HashMap<PathBuf, Option<PathState>>,
    worker: Option<(Sender<PathBuf>, Receiver<(PathBuf, PathState)>)>,
}

impl Probe {
    /// What is at `path`, if that is known yet. Never touches the disk here.
    pub(crate) fn state(&mut self, path: &Path) -> Option<PathState> {
        if let Some((_, answers)) = &self.worker {
            for (path, state) in answers.try_iter() {
                self.known.insert(path, Some(state));
            }
        }
        if let Some(state) = self.known.get(path) {
            return *state;
        }
        self.known.insert(path.to_path_buf(), None);
        self.ask(path);
        None
    }

    /// Look again, keeping the old answers until the new ones arrive.
    pub(crate) fn refresh(&mut self) {
        let paths: Vec<PathBuf> = self.known.keys().cloned().collect();
        for path in paths {
            self.ask(&path);
        }
    }

    fn ask(&mut self, path: &Path) {
        let (ask, _) = self.worker.get_or_insert_with(|| {
            let (ask, asked) = mpsc::channel::<PathBuf>();
            let (answer, answers) = mpsc::channel();
            let _ = std::thread::Builder::new()
                .name("backitup-probe".into())
                .spawn(move || {
                    for path in asked {
                        let state = match std::fs::metadata(&path) {
                            Ok(found) if found.is_dir() => PathState::Folder,
                            Ok(_) => PathState::File,
                            Err(_) => PathState::Missing,
                        };
                        if answer.send((path, state)).is_err() {
                            break;
                        }
                    }
                });
            (ask, answers)
        });
        let _ = ask.send(path.to_path_buf());
    }
}
