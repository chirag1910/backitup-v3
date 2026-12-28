//! Telling people what an exclusion means, and what it would leave out of the
//! files they picked, before and after they add it.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use backitup_service::{preview_exclusion, tidy_exclusion, ExclusionPreview};
use eframe::egui::Context;

/// How long one look through the selected files may take.
const PATIENCE: Duration = Duration::from_secs(3);

/// A pattern in plain words.
pub(crate) fn describe(pattern: &str) -> String {
    let normalized = tidy_exclusion(pattern).replace('\\', "/");
    if let Some(rest) = normalized.strip_prefix('!') {
        return format!("Keeps what would match \u{201c}{rest}\u{201d}");
    }
    let folders = normalized.ends_with('/');
    let body = normalized.trim_end_matches('/');
    let wild = body.contains(['*', '?', '[']);
    let kind = if folders { "folder" } else { "file or folder" };
    if body.starts_with("//") || body.as_bytes().get(1) == Some(&b':') {
        return if body.contains(['*', '?']) {
            format!("Any {kind} at a matching path")
        } else if folders {
            "This folder and everything in it".into()
        } else {
            "This item and everything in it".into()
        };
    }
    if let Some(name) = body.strip_prefix("**/").filter(|rest| !rest.contains('/')) {
        return format!("Any {kind} matching \u{201c}{name}\u{201d}");
    }
    if body.contains('/') {
        return "This path, counted from the top of each selected folder".into();
    }
    if wild {
        format!("Any {kind} matching this pattern, at any depth")
    } else {
        format!("Any {kind} named exactly \u{201c}{body}\u{201d}, at any depth")
    }
}

#[derive(Default)]
pub(crate) struct Check {
    /// The pattern and files the running or finished look was for.
    asked: (String, Vec<String>),
    waiting: Option<Receiver<Result<ExclusionPreview, String>>>,
    answer: Option<Result<ExclusionPreview, String>>,
}

impl Check {
    /// The line to show under the field, and whether it is a warning. Looks
    /// again when the pattern or the selection changes, off the window's thread.
    pub(crate) fn line(
        &mut self,
        ctx: &Context,
        draft: &str,
        sources: &[String],
    ) -> Option<(String, bool)> {
        let pattern = tidy_exclusion(draft);
        if pattern.is_empty() {
            return None;
        }
        if let Some(waiting) = &self.waiting {
            if let Ok(answer) = waiting.try_recv() {
                self.waiting = None;
                self.answer = Some(answer);
            }
        }
        let current = self.asked.0 == pattern && self.asked.1 == sources;
        if !current && self.waiting.is_none() {
            self.asked = (pattern.to_string(), sources.to_vec());
            self.answer = None;
            let (tx, rx) = mpsc::channel();
            let paths: Vec<PathBuf> = sources.iter().map(PathBuf::from).collect();
            let pattern = pattern.to_string();
            let ctx = ctx.clone();
            let spawned = std::thread::Builder::new()
                .name("backitup-exclusion".into())
                .spawn(move || {
                    let found = preview_exclusion(&paths, &pattern, PATIENCE)
                        .map_err(|err| err.to_string());
                    let _ = tx.send(found);
                    ctx.request_repaint();
                });
            if spawned.is_ok() {
                self.waiting = Some(rx);
            }
        }
        let meaning = describe(pattern);
        Some(match &self.answer {
            _ if sources.is_empty() => (meaning, false),
            Some(Ok(found)) if current => summary(&meaning, found),
            Some(Err(_)) if current => ("This pattern can't be used.".into(), true),
            _ => (format!("{meaning}. Looking..."), false),
        })
    }
}

fn summary(meaning: &str, found: &ExclusionPreview) -> (String, bool) {
    if found.files + found.folders == 0 {
        return if found.complete {
            (format!("{meaning}. Nothing you picked matches."), true)
        } else {
            (format!("{meaning}. No match found so far."), false)
        };
    }
    let count = |n: u64, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    let mut what = Vec::new();
    if found.folders > 0 {
        what.push(count(found.folders, "folder"));
    }
    if found.files > 0 {
        what.push(count(found.files, "file"));
    }
    let names: Vec<String> = found
        .examples
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    let least = if found.complete { "" } else { "at least " };
    (
        format!(
            "{meaning}. Leaves out {least}{}: {}",
            what.join(" and "),
            names.join(", ")
        ),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::describe;

    #[test]
    fn patterns_are_explained() {
        assert!(describe("temp").contains("named exactly"));
        assert!(describe("*.tmp").contains("matching this pattern"));
        assert!(describe("build/").starts_with("Any folder named"));
        assert!(describe("src/gen").contains("from the top"));
        assert!(describe("D:\\a\\b").starts_with("This item"));
        assert!(describe("D:\\a\\").starts_with("This folder"));
        assert!(describe("!keep.log").starts_with("Keeps"));
    }
}
